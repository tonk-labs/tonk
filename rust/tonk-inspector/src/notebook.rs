//! `<tonk-notebook>` — a prose document whose ```dialog fences are live
//! query cells.
//!
//! The element is a thin shell around `<tonk-prose>`: prose already mounts a
//! real `<tonk-code>` as a ProseMirror node view for every fenced code block
//! (`tonk-prose/src-js/editor/code-block.ts`), so the editor pairing needs no
//! construction here. What this adds is the *cell* half — for each fence whose
//! language is `dialog`, evaluate its body against the branch and render the
//! result directly beneath the editor.
//!
//! # Why a slot appended into the node view's DOM
//!
//! Each fence renders as `<div class="md-code-block">` wrapping the editor.
//! That div is a stable per-fence anchor: the node view's `update()` only
//! touches the editor's `language` attribute and `value`, never rebuilding
//! `this.dom`, and `ignoreMutation()` returns true — so a result node appended
//! there survives edits and ProseMirror will not fight it. Nothing about the
//! document model changes: the result is chrome around a fence, never content
//! inside it, so the markdown a notebook serializes to stays plain markdown
//! that renders anywhere.
//!
//! # This stage
//!
//! Query cells only (`plan/notebook.md`, build order step 1). A cell that
//! parses as a pure query auto-evaluates as a dry run and renders its matches,
//! exactly as the inspector's cells do. A cell carrying a mutation is
//! recognized and marked, but never run — the checkpoint machinery that gives
//! mutations somewhere to land is a later step, and running them against the
//! live branch in the meantime is precisely what the design rules out.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use custom_elements::CustomElement;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    CustomEvent, Element, Event, HtmlElement, MutationObserver, MutationObserverInit, window,
};

use crate::blocks::{
    Block, carry_keys, commit_notation, landed_inserts, moves, project, reconcile, respell,
    sort_by_key, split, title_of,
};
use crate::cell_output::{render as render_result, render_errors};
use crate::element::{evaluate, reflect_string, resolve_context};
use crate::notation::{created_blocks, writes};

/// The language of a cell: the id `<tonk-code>` resolves a grammar by
/// (`tonk-code/assets/tonk-code-lang-dialog.js`), and the word after a fence
/// that makes one. A fence of another word, ```clojure, is an example and
/// does not run.
///
/// An UNTAGGED fence (bare ```) is a cell too: in a notebook the common case
/// is a query, so typing three backticks should give you one without having
/// to remember the tag.
const CELL_LANGUAGE: &str = "dialog";

/// Class of the wrapper the prose code-block node view builds per fence.
const FENCE_SELECTOR: &str = ".md-code-block";

/// Styles for a cell's output, injected into the editor's shadow root.
///
/// Deliberately spare: an output sits between two paragraphs of prose, so it
/// reads as an annotation on the cell rather than a panel of its own. Colours
/// come from the Web Awesome tokens the rest of the app uses, with fallbacks
/// so an output is still legible where the tokens are absent.
const OUTPUT_CSS: &str = r#"
/* A cell is part of the prose, not a widget sitting in it — so no frame.
   What marks it instead is a faint wash: enough that the block reads as a
   distinct surface, far too little to draw the eye away from the text.
   `color-mix` against the page's own foreground makes it an inverse of
   whatever background is in play, so it works in either theme without two
   sets of colours; the fallback is a flat translucent white for browsers
   without it.

   Done through `<tonk-code>`'s own variables, so the element is unchanged
   everywhere else it is used. */
.md-code-block tonk-code {
  --tonk-code-border: transparent;
  --tonk-code-radius: 4px;
  --tonk-code-bg: rgba(127, 127, 127, 0.06);
  --tonk-code-bg: color-mix(in srgb, currentColor 6%, transparent);
}
/* The cell you are in reads a shade stronger — enough to locate yourself,
   not enough to announce itself. */
.md-code-block:focus-within tonk-code {
  --tonk-code-bg: rgba(127, 127, 127, 0.11);
  --tonk-code-bg: color-mix(in srgb, currentColor 11%, transparent);
}
/* Callouts in a cell's output.
 *
 * A full callout is right on a page, where landing on a raw default or an
 * empty result is a surprise worth explaining. In cell output it is noise:
 * you ran a query to see data, and it dwarfs the result it labels — a
 * sentence in a padded box above two lines of notation.
 *
 * The "no view for this model" notice goes entirely: seeing the default
 * rendering IS the expected outcome here. The rest shrink to a thin bar.
 */
.notebook-cell-result [data-tonk-display-default-notice] {
  display: none;
}
.notebook-cell-result wa-callout {
  --wa-callout-padding: var(--wa-space-2xs, 0.25rem) var(--wa-space-xs, 0.5rem);
  font-size: var(--wa-font-size-xs, 0.75rem);
  line-height: 1.35;
  margin-block: var(--wa-space-2xs, 0.25rem);
}
.notebook-cell-result wa-callout::part(icon) {
  font-size: var(--wa-font-size-s, 0.875rem);
}

/* `<tonk-notation>`'s palette.
 *
 * The element renders into the light DOM and takes its colours from the
 * app stylesheet — which does not cross into this shadow root, so a cell's
 * notation output arrived correctly tokenized and entirely grey. The
 * classes come from the same table `styles.css` uses; the colours come
 * from `<tonk-code>`'s variables, which ARE in scope here, so editor and
 * output stay in step.
 */
/* The palette itself, ON the element.
 *
 * `styles.css` declares these roles on `.query-notation` — a container the
 * inspector provides and a cell's output does not — so every
 * `var(--tonk-code-*)` here resolved to nothing and fell back to inherited
 * grey. Declaring them on `tonk-notation` makes the element carry its own
 * colours wherever it is mounted, which is what a passive renderer should
 * do.
 *
 * Values track the roles in `styles.css`; change the two together.
 */
tonk-notation {
  --tonk-code-fg: var(--wa-color-text-normal);
  --tonk-code-fg-muted: var(--wa-color-text-quiet);
  --tonk-code-keyword: var(--tonk-bauhaus-yellow, #c89a2b);
  --tonk-code-key: var(--tonk-bauhaus-yellow, #c89a2b);
  --tonk-code-effect: var(--tonk-bauhaus-alarm, #d05a4a);
  --tonk-code-name: var(--tonk-bauhaus-yellow, #c89a2b);
  --tonk-code-entity: var(--wa-color-text-quiet);
  --tonk-code-variable: var(--tonk-bauhaus-blue, #5a7fb8);
  --tonk-code-string: var(--tonk-bauhaus-red, #c0594b);
  --tonk-code-number: var(--tonk-bauhaus-blue, #5a7fb8);
  --tonk-code-comment: var(--tonk-bauhaus-grey, #8a8a8a);
  --tonk-code-punctuation: var(--wa-color-text-normal);
  --tonk-code-font: var(--wa-font-family-code, ui-monospace, monospace);
  --tonk-code-font-size: var(--wa-font-size-s, 0.875rem);
}
/* Long lines WRAP, indentation kept, rather than scrolling inside the
   block: a result is read in place, between paragraphs. */
tonk-notation .tonk-notation-pre {
  margin: 0;
  background: transparent;
  color: var(--tonk-code-fg);
  font-family: var(--tonk-code-font);
  font-size: var(--tonk-code-font-size);
  line-height: 1.5;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
tonk-notation .tonk-cm-key { color: var(--tonk-code-key); }
tonk-notation .tonk-cm-effect {
  color: var(--tonk-code-effect);
  font-weight: bold;
}
tonk-notation .tonk-cm-keyword {
  color: var(--tonk-code-keyword);
  font-weight: 600;
}
tonk-notation :is(.tonk-cm-type, .tonk-cm-number) {
  color: var(--tonk-code-number);
}
tonk-notation .tonk-cm-string { color: var(--tonk-code-string); }
tonk-notation .tonk-cm-comment {
  color: var(--tonk-code-comment);
  font-style: italic;
}
tonk-notation .tonk-cm-punctuation { color: var(--tonk-code-punctuation); }
tonk-notation .tonk-cm-plain { color: var(--tonk-code-fg-muted); }
tonk-notation .tonk-cm-name { color: var(--tonk-code-name); }
tonk-notation .tonk-cm-entity {
  color: var(--tonk-code-entity);
  text-decoration: underline;
  text-decoration-color: var(--tonk-code-entity);
  text-decoration-thickness: 1px;
  text-underline-offset: 2px;
}
tonk-notation .tonk-cm-variable {
  color: var(--tonk-code-variable);
  font-style: italic;
}
.md-code-block {
  margin: 0.5rem 0;
  /* The positioning context the zap anchors to. Without it the button's
     `position: absolute` resolves against some ancestor further up and it
     lands under the cell instead of on it. */
  position: relative;
}
/* The zap floats over the cell's bottom-right corner, half-overlapping its
   edge — the placement the inspector uses. Its own container must not
   reserve space, or the button pushes the output down and stops looking
   like it belongs to the code above it. */
.notebook-cell-held {
  position: static;
  height: 0;
}
.notebook-cell-held .evaluate-play {
  position: absolute;
  bottom: calc(-1 * var(--wa-space-m, 1rem));
  right: var(--wa-space-s, 0.75rem);
  z-index: 1;
}

/* The block the caret is in — the unit a commit writes.
   A block can span several nodes (a heading and the content under it), so
   the mark goes on each of them and they read as one band: the padding
   bleeds into the gutter on both sides, and only the outer edges of the run
   are rounded, so a multi-node block looks like one shape rather than a
   stack of separate ones.

   Quieter than the focused code cell above, deliberately: this says "you
   are here", not "this is selected". */
.nb-block-active {
  background: rgba(127, 127, 127, 0.14);
  background: color-mix(in srgb, currentColor 12%, transparent);
  box-shadow:
    -0.6rem 0 0 0 rgba(127, 127, 127, 0.14),
    0.6rem 0 0 0 rgba(127, 127, 127, 0.14);
  box-shadow:
    -0.6rem 0 0 0 color-mix(in srgb, currentColor 12%, transparent),
    0.6rem 0 0 0 color-mix(in srgb, currentColor 12%, transparent);
}
.nb-block-active:not(.nb-block-active + .nb-block-active) {
  border-start-start-radius: 0.25rem;
  border-start-end-radius: 0.25rem;
}
.nb-block-active:not(:has(+ .nb-block-active)) {
  border-end-start-radius: 0.25rem;
  border-end-end-radius: 0.25rem;
}

.notebook-cell-result { display: block; margin: 0.25rem 0 0.75rem; }
.nb-out {
  font-size: 0.8125rem;
  line-height: 1.45;
  color: var(--wa-color-text-quiet, #9aa0a6);
}
.nb-out__summary {
  display: flex; align-items: baseline; gap: 0.5rem;
  padding: 0.125rem 0;
}
.nb-out__label {
  font-family: var(--wa-font-family-code, ui-monospace, monospace);
  color: var(--wa-color-text-normal, #e8eaed);
}
.nb-out__count { font-variant-numeric: tabular-nums; }
/* Cards are as wide as what they hold, laid left to right and wrapping
   onto the next row, the way Observable lays out outputs. A fixed grid
   column squeezed every result into the same narrow tile: values ended in
   ellipses, and a result drawn by its own view (a notebook) became a
   sliver you had to scroll inside. A card never exceeds the row, so long
   content wraps rather than overflowing. */
.nb-out__gallery {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 0.5rem;
  margin-top: 0.375rem;
}
.nb-card {
  flex: 0 1 auto;
  max-width: 100%;
  min-width: 0;
  box-sizing: border-box;
  border: 1px solid var(--wa-color-neutral-border-quiet, #3c4043);
  border-radius: var(--wa-border-radius-m, 0.375rem);
  padding: 0.375rem 0.5rem;
}
.nb-card__title {
  font-family: var(--wa-font-family-code, ui-monospace, monospace);
  color: var(--wa-color-text-normal, #e8eaed);
  overflow-wrap: anywhere;
  margin-bottom: 0.125rem;
}
/* A result drawn by its own view is a framed card with a header bar
   naming the entity, so among many results each one is plain to find:
   the name in bold, then the id in the entity colour. */
.nb-card--display {
  padding: 0;
  overflow: hidden;
}
.nb-card--display > .nb-card__title {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.5rem;
  margin: 0;
  padding: 0.3rem 0.625rem;
  background: rgba(127, 127, 127, 0.1);
  background: color-mix(in srgb, currentColor 8%, transparent);
  border-bottom: 1px solid var(--wa-color-neutral-border-quiet, #3c4043);
  font-family: var(--wa-font-family-body, inherit);
  font-size: 0.8125rem;
}
.nb-card--display > tonk-display {
  display: block;
  padding: 0.5rem 0.625rem;
}
.nb-card--display tonk-prose {
  --tonk-prose-padding: 0;
}
.nb-card__name {
  font-weight: 600;
  color: var(--wa-color-text-normal, #e8eaed);
}
.nb-card__entity {
  font-family: var(--wa-font-family-code, ui-monospace, monospace);
  color: var(--tonk-bauhaus-blue, #5a7fb8);
  overflow-wrap: anywhere;
  user-select: all;
}

/* A result with no view of its own is a `<tonk-notation>` block: the
   notation that asserts it, highlighted like the editor. */
.nb-card--notation {
  padding: 0.375rem 0.625rem;
}
/* The folded rest of a long result: one line that opens it in place. */
.nb-out__rest > summary {
  cursor: pointer;
  list-style: none;
  margin-top: 0.375rem;
  width: fit-content;
}
.nb-out__rest > summary::-webkit-details-marker { display: none; }
.nb-out__rest > summary::before {
  content: "\25B8\00A0";
  display: inline-block;
}
.nb-out__rest[open] > summary::before { content: "\25BE\00A0"; }
.nb-out__more {
  margin-top: 0.25rem;
  font-style: italic;
}
.nb-out--error {
  display: flex; gap: 0.5rem; align-items: baseline;
  color: var(--wa-color-danger-on-quiet, #f28b82);
}
.nb-out--warning {
  display: flex; gap: 0.5rem; align-items: baseline;
  color: var(--wa-color-warning-on-quiet, #d9a441);
}
.nb-out__text { white-space: pre-wrap; overflow-wrap: anywhere; }
.nb-out__icon { font-weight: 700; }
"#;

/// Gap between projection retries, and how many. The observer is the real
/// mechanism; these are the safety net for a pane that is replaced wholesale
/// (which detaches the watched node) rather than filled in place. Measured
/// against a cold load, where the nested displays settle around a second in.
const RETRY_MS: i32 = 120;
const RETRIES: u32 = 25;

/// How long a write this element made shadows the store's value for the
/// same block. The store normally catches up within a frame or two; the
/// bound is for a write that never lands, after which the store wins again
/// rather than the editor holding a value nothing persisted.
const PENDING_MS: f64 = 8000.0;

/// How long to wait before committing again after a commit failed.
const RETRY_COMMIT_MS: i32 = 2000;

/// Cell ids, unique across every notebook in this document. Each id names
/// an LSP buffer, and two editors on one buffer share a document: what one
/// cell typed showed up in the other.
static NEXT_CELL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Class of the result node this element appends into each fence wrapper.
const RESULT_CLASS: &str = "notebook-cell-result";

/// A bag of retained listener closures, dropped on disconnect.
type Closures = Rc<RefCell<Vec<Closure<dyn FnMut(Event)>>>>;

/// A MutationObserver and its callback.
type Watch = (MutationObserver, Closure<dyn FnMut()>);

/// A single retained event closure, kept alive for as long as the listener
/// it backs stays registered.
type ListenerCell = RefCell<Option<Closure<dyn FnMut(Event)>>>;

/// The custom element.
#[derive(Default)]
pub struct TonkNotebookElement {
    /// Set the instant a mount is claimed, so the two lifecycle callbacks
    /// that can both fire cannot each spawn one.
    mounting: Rc<std::cell::Cell<bool>>,
    /// The mounted notebook, with everything it registered. A draft's is
    /// taken from here when it goes on as the notebook it created.
    notebook: NotebookSlot,
}

/// The mounted notebook, shared with the deferred lifecycle tasks.
type NotebookSlot = Rc<RefCell<Option<Rc<Notebook>>>>;

impl CustomElement for TonkNotebookElement {
    fn shadow() -> bool {
        // Light DOM: the app stylesheet styles the prose document and the
        // result slots, the same way it styles the inspector's cells.
        false
    }

    fn observed_attributes() -> &'static [&'static str] {
        // `<tonk-display>` forwards its routing context by stamping `with`
        // AFTER mounting the view, so the first `connectedCallback` often has
        // no context to resolve. Observe it, and mount when it lands.
        &["with"]
    }

    fn inject_children(&mut self, _this: &HtmlElement) {}

    fn connected_callback(&mut self, this: &HtmlElement) {
        // DEFERRED one microtask, and guarded on `is_connected`.
        //
        // The custom-element reaction queue delivers this callback after the
        // enclosing reaction ends — and when a `<tonk-display>` render pass is
        // that enclosing reaction, its diff may have already detached this
        // element again by then. Mounting anyway builds an editor inside an
        // orphan: the store's rows render into the element that IS in the
        // document, while this instance polls a detached subtree forever.
        // (Diagnostic signature: `connected=false` with rows present in the
        // document but none under the host.)
        // Claim the mount SYNCHRONOUSLY, before deferring. Both this callback
        // and `attribute_changed_callback` spawn a task, and a DOM check
        // inside those tasks is too late: each runs its guard before either
        // has appended anything, so both pass and two editors mount. The
        // second one wins the screen while this element's state points at the
        // first — which is the orphaned-prose symptom, not a separate bug.
        if self.mounting.replace(true) {
            return;
        }
        let host = this.clone();
        let mounting = self.mounting.clone();
        let slot = self.notebook.clone();
        spawn_local(async move {
            if !host.is_connected() {
                // Not in the document: release the claim so the re-attach
                // that follows can mount for real.
                mounting.set(false);
                return;
            }
            mount(&host, slot);
        });
    }

    fn attribute_changed_callback(
        &mut self,
        this: &HtmlElement,
        _name: String,
        old: Option<String>,
        new: Option<String>,
    ) {
        if old == new {
            return;
        }
        // The context arriving is the cue to mount: `mount` bails when it
        // cannot resolve one, so without this a notebook whose `with` is
        // stamped post-mount would stay on its error message forever.
        self.connected_callback(this);
    }

    fn disconnected_callback(&mut self, this: &HtmlElement) {
        // DEFERRED, and only if the element is still out of the document.
        //
        // A render pass that moves this element detaches and re-attaches
        // it in one task. Tearing down on the detach dropped every listener
        // closure while the listeners stayed registered on the editor that
        // moved with it, and the re-attach found the editor still there and
        // did not mount again: from then on each keystroke threw "closure
        // invoked recursively or after being dropped", nothing committed,
        // and nothing another replica wrote was projected.
        let host = this.clone();
        let mounting = self.mounting.clone();
        let slot = self.notebook.clone();
        let teardown = Closure::once_into_js(move || {
            if host.is_connected() {
                return;
            }
            let notebook = slot.borrow_mut().take();
            if let Some(notebook) = notebook {
                notebook.release();
            }
            mounting.set(false);
        });
        if let Some(window) = window() {
            let _ = window
                .set_timeout_with_callback_and_timeout_and_arguments_0(teardown.unchecked_ref(), 0);
        }
    }
}

thread_local! {
    /// The draft on this page: the notebook index opens on one.
    static DRAFT: RefCell<Weak<RefCell<Option<Rc<Notebook>>>>> = const { RefCell::new(Weak::new()) };
    /// A draft between its page and that of the notebook it created.
    static PARKED: RefCell<Option<Parked>> = const { RefCell::new(None) };
}

/// How long a draft waits for the page of its notebook before it says so.
const OVERDUE_MS: i32 = 30_000;

/// What is said then.
const OVERDUE: &str = "This notebook hasn't opened yet. What you typed after naming it \
                       isn't saved, and stays here until it opens.";

/// The draft a notebook is being created from.
///
/// Its editor goes on as the notebook's. The notebook takes a while to be
/// written and its page to be drawn, and the author types on meanwhile: with
/// an editor of its own, the page would open without those letters.
pub(crate) struct Draft {
    slot: NotebookSlot,
    entity: String,
    title: String,
    /// The draft's text as the notebook was created with it.
    document: String,
}

impl Draft {
    /// The page's draft, once its author named it: the notebook `entity`,
    /// called `title`, is created with `document`. Its heading is a title
    /// from here on, and switches no more.
    pub(crate) fn becoming(entity: &str, title: &str, document: &str) -> Option<Draft> {
        let slot = DRAFT.with(|draft| draft.borrow().upgrade())?;
        let notebook = slot.borrow().clone()?;
        let _ = notebook.prose.remove_attribute("switcher");
        Some(Draft {
            slot,
            entity: entity.to_owned(),
            title: title.to_owned(),
            document: document.to_owned(),
        })
    }

    /// The notebook wasn't created: the draft stays one.
    pub(crate) fn stay(self) {
        if let Some(notebook) = &*self.slot.borrow() {
            let _ = notebook.prose.set_attribute("switcher", "");
        }
    }

    /// The notebook is there, and its page is asked for next. The editor
    /// leaves the draft's page, which is taken away before the other one is
    /// drawn, and waits in the same place for [`mount`] to take it in.
    pub(crate) fn leave(self) {
        let Some(notebook) = self.slot.borrow_mut().take() else {
            return;
        };
        let page = window().and_then(|window| window.document());
        let holder = page.as_ref().and_then(|page| {
            let holder = page.create_element("div").ok()?;
            Some((page.body()?, holder.dyn_into::<HtmlElement>().ok()?))
        });
        let Some((body, holder)) = holder else {
            return notebook.release();
        };
        let draft = notebook.host();
        let place = draft.get_bounding_client_rect();
        let style = format!(
            "position: fixed; left: {}px; top: {}px; width: {}px; height: {}px;",
            place.left(),
            place.top(),
            place.width(),
            place.height(),
        );
        holder.set_class_name("tonk-notebook");
        let _ = holder.set_attribute("style", &style);
        // Still a draft: there are no rows here to write against.
        let _ = holder.set_attribute("draft", "");
        let with = format!("{}@{}", notebook.branch, notebook.repo);
        let _ = holder.set_attribute("with", &with);
        let _ = body.append_child(&holder);
        notebook.move_to(&holder);
        let entity = self.entity.clone();
        let parked = Parked {
            notebook,
            _left: Left::watch(&draft, &self.entity),
            entity: self.entity,
            title: self.title,
            document: self.document,
            holder,
        };
        let before = PARKED.with(|held| held.borrow_mut().replace(parked));
        if let Some(before) = before {
            before.release();
        }
        let overdue = Closure::once_into_js(move || Parked::overdue(&entity));
        if let Some(window) = window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                overdue.unchecked_ref(),
                OVERDUE_MS,
            );
        }
    }
}

/// See [`Draft::leave`].
struct Parked {
    notebook: Rc<Notebook>,
    entity: String,
    title: String,
    document: String,
    /// What holds the editor meanwhile.
    holder: HtmlElement,
    /// Lets the editor go once the author does.
    _left: Option<Left>,
}

/// Watches for the author going elsewhere while a draft is parked.
///
/// The display around the draft shows whatever page its site is at, and names
/// it in `model`. Its first change is to the notebook's page, and the next
/// one is away from it.
struct Left {
    observer: MutationObserver,
    _callback: Closure<dyn FnMut()>,
}

impl Left {
    fn watch(draft: &HtmlElement, entity: &str) -> Option<Left> {
        let page = draft.closest("tonk-display").ok()??;
        let site = page.get_attribute("entity")?;
        let shown = move || {
            let document = window()?.document()?;
            let displays = document.query_selector_all("tonk-display").ok()?;
            let displays = (0..displays.length()).filter_map(|at| displays.item(at));
            displays
                .filter_map(|display| display.dyn_into::<Element>().ok())
                .rfind(|display| display.get_attribute("entity").as_ref() == Some(&site))?
                .get_attribute("model")
        };
        let index = page.get_attribute("model");
        let notebook = RefCell::new(None);
        let entity = entity.to_owned();
        let callback = Closure::<dyn FnMut()>::new(move || {
            let shown = shown();
            // Nothing is shown while the site's page is drawn anew.
            if shown.is_none() {
                return;
            }
            let mut notebook = notebook.borrow_mut();
            if notebook.is_none() {
                if shown != index {
                    *notebook = shown;
                }
                return;
            }
            if *notebook == shown {
                return;
            }
            // On a task of its own: this callback goes with the draft.
            let entity = entity.clone();
            let release = Closure::once_into_js(move || {
                if let Some(parked) = Parked::take(&entity) {
                    parked.release();
                }
            });
            if let Some(window) = window() {
                let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                    release.unchecked_ref(),
                    0,
                );
            }
        });
        let observer = MutationObserver::new(callback.as_ref().unchecked_ref()).ok()?;
        let init = MutationObserverInit::new();
        init.set_child_list(true);
        init.set_subtree(true);
        init.set_attribute_filter(&js_sys::Array::of1(&"model".into()));
        let body = window()?.document()?.body()?;
        observer.observe_with_options(&body, &init).ok()?;
        Some(Left {
            observer,
            _callback: callback,
        })
    }
}

impl Drop for Left {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

impl Parked {
    /// The draft that waits for the page of `entity`, if it does still.
    fn take(entity: &str) -> Option<Parked> {
        PARKED.with(|held| held.borrow_mut().take_if(|parked| parked.entity == entity))
    }

    /// The page of `entity` takes long. The editor is the only place that has
    /// what was typed since, so it stays, and says how things are.
    fn overdue(entity: &str) {
        let holder = PARKED.with(|held| {
            let held = held.borrow();
            let parked = held.as_ref().filter(|parked| parked.entity == entity);
            parked.map(|parked| parked.holder.clone())
        });
        let notice = window()
            .and_then(|window| window.document())
            .and_then(|document| document.create_element("wa-callout").ok());
        let (Some(holder), Some(notice)) = (holder, notice) else {
            return;
        };
        let _ = notice.set_attribute("variant", "warning");
        let _ = notice.set_attribute("role", "status");
        notice.set_text_content(Some(OVERDUE));
        // Whoever writes on for long gets to all of it.
        let top = holder.get_bounding_client_rect().top().max(0.0);
        let style = holder.style();
        let _ = style.set_property("top", &format!("{top}px"));
        let _ = style.set_property("height", "auto");
        let _ = style.set_property("bottom", "0");
        let _ = style.set_property("overflow", "auto");
        let _ = holder.prepend_with_node_1(&notice);
    }

    /// Go on as the notebook that `host` shows.
    fn go_on(self, host: &HtmlElement) {
        let notebook = self.notebook;
        host.set_class_name("tonk-notebook");
        let _ = notebook.prose.set_attribute("placeholder", PLACEHOLDER);
        // The blocks it was created with are its own inserts, on their way:
        // once their rows show, what the editor holds beyond them is
        // committed like any other typing.
        *notebook.pending.borrow_mut() = Pending {
            inserts: created_blocks(&self.document),
            inserts_until: js_sys::Date::now() + PENDING_MS,
            ..Pending::default()
        };
        *notebook.projected.borrow_mut() = self.document;
        *notebook.title.borrow_mut() = Some(self.title);
        notebook.goes_on.set(true);
        notebook.move_to(host);
        self.holder.remove();
        if let Some((observer, _)) = notebook.watch.borrow_mut().take() {
            observer.disconnect();
        }
        notebook.observe();
        notebook.expire_inserts();
    }

    fn release(self) {
        self.notebook.release();
        self.holder.remove();
    }
}

/// What an empty notebook says.
const PLACEHOLDER: &str = "Write, and add a ```dialog block…";

/// Build the editor and start watching for rows. Split out of
/// `connected_callback` so the deferred, connectedness-guarded path is the
/// only way in.
fn mount(this: &HtmlElement, notebook_slot: NotebookSlot) {
    {
        // Mount ONCE. `connectedCallback` fires on every re-attach, and
        // `<tonk-display>` stamps `with` after mounting the view — so a second
        // pass would build a second provider and a second editor, and the
        // fresh empty one would win the projection.
        //
        // Keyed on the PROVIDER, which is attached synchronously below. The
        // editor is not: it waits for `<tonk-code>` to be defined, so a guard
        // on `tonk-prose` is still false when the next callback arrives and
        // every pass mounts again.
        if this
            .query_selector("tonk-diagnostics-provider")
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
        // The draft this notebook was created from goes on here, with its
        // editor. Any other notebook that opens says the author went
        // elsewhere, and a draft still on its way is let go.
        if let Some(parked) = PARKED.with(|parked| parked.borrow_mut().take()) {
            if this.dataset().get("notebook").as_ref() == Some(&parked.entity) {
                *notebook_slot.borrow_mut() = Some(parked.notebook.clone());
                parked.go_on(this);
                return;
            }
            parked.release();
        }
        let Some(context) = resolve_context(this) else {
            this.set_inner_html(
                "<div class=\"tonk-notebook\">\
                   <section class=\"error\">no repository in context \
                   (nest under a with=&quot;branch@repo&quot; element)</section>\
                 </div>",
            );
            return;
        };

        // A prior pass may have left the no-context message; clear it now
        // that the context resolved, or it sits above the editor forever.
        if let Ok(Some(message)) = this.query_selector(".tonk-notebook > .error") {
            message.remove();
        }

        let Some(document) = window().and_then(|w| w.document()) else {
            return;
        };

        // The blocks arrive as hidden `.notebook-block-row` nodes rendered by a
        // nested `<tonk-display>` (the wiki's data-pane pattern), so they stay
        // reactive. They are not there yet at connect — the display resolves
        // asynchronously — so the projection is (re)built whenever they change.
        this.set_class_name("tonk-notebook");

        // A diagnostics provider hosts the LSP client for every embedded
        // editor. The sealed guest has no app-wide one, so the notebook
        // supplies its own — the same reason the inspector does.
        let Some(provider) = document
            .create_element("tonk-diagnostics-provider")
            .ok()
            .and_then(|e| e.dyn_into::<HtmlElement>().ok())
        else {
            return;
        };

        let Some(prose) = document.create_element("tonk-prose").ok() else {
            return;
        };
        // No frame and no focus ring. Prose draws a border that turns into
        // a bright accent ring while focused, which around a whole page (or
        // a notebook shown in a cell) is a neon outline, not a cue: the
        // active-block band already shows where the caret is. Inline, so
        // it beats prose's `:host(:focus-within)` rule.
        let _ = prose.set_attribute(
            "style",
            "border: none; box-shadow: none; border-radius: 0; background: transparent;",
        );
        // A DRAFT notebook's heading is a switcher: type a title and it
        // suggests the notebooks that match, opens the one you pick, or
        // creates the name you typed. A saved notebook's heading only
        // renames - were the switcher live there, renaming onto an
        // existing title would navigate the author out of the document
        // they were editing.
        let draft = this.has_attribute("draft");
        if draft {
            let _ = prose.set_attribute("switcher", "");
            let _ = prose.set_attribute("auto-focus", "");
            let _ = prose.set_attribute("value", "# ");
            let _ = prose.set_attribute("placeholder", "Name a notebook to open or create it...");
        } else {
            let _ = prose.set_attribute("placeholder", PLACEHOLDER);
            // A notebook page is somewhere you came to WRITE, so it opens
            // ready to: focused, caret at the end of the document. Arriving
            // from the switcher, naming a notebook and carrying on typing
            // is then one motion rather than two.
            let _ = prose.set_attribute("auto-focus", "");
            let _ = prose.set_attribute("caret", "end");
        }

        // Attach the provider now, but hold the EDITOR back until
        // `<tonk-code>` is defined.
        //
        // Prose decides per code block, at draw time, whether to mount a real
        // `<tonk-code>` node view or fall back to a plain CodeMirror
        // (`code-block.ts:320`), and it never re-decides. Its bundle is
        // imported asynchronously by the guest, so a prose editor mounted
        // first draws every fence as the fallback: no `<tonk-code>`, hence no
        // LSP client, no diagnostics, no autocomplete, and nothing for this
        // element to hang a result on — a glorified markdown viewer.
        let _ = this.append_child(&provider);

        let notebook = Rc::new(Notebook {
            host: RefCell::new(this.clone()),
            provider: provider.clone(),
            prose,
            repo: context.repo,
            branch: context.branch,
            closures: Closures::default(),
            watch: RefCell::new(None),
            cells: RefCell::new(HashMap::new()),
            blocks: RefCell::new(Vec::new()),
            pending: RefCell::new(Pending::default()),
            projected: RefCell::new(String::new()),
            seen: RefCell::new(HashMap::new()),
            // The title the notebook already has, so the first commit does
            // not rename it to itself.
            title: RefCell::new(this.get_attribute("title").filter(|t| !t.is_empty())),
            projected_once: std::cell::Cell::new(false),
            goes_on: std::cell::Cell::new(false),
            marked: std::cell::Cell::new(-1),
            selection_listener: RefCell::new(None),
            selection_bound: std::cell::Cell::new(false),
            settling: std::cell::Cell::new(false),
        });
        *notebook_slot.borrow_mut() = Some(notebook.clone());
        if draft {
            DRAFT.with(|held| *held.borrow_mut() = Rc::downgrade(&notebook_slot));
        }

        notebook.install_editor_listeners();

        // Fences appear asynchronously: the prose core is lazy-loaded, so the
        // node views (and their `<tonk-code>` elements) do not exist at
        // connect. Watch the subtree and bind whatever fences appear —
        // covering both the initial render and every fence added later by
        // typing. `ready` alone would miss the latter.
        notebook.observe();

        // Now mount the editor, once its embedded-editor dependency exists.
        let registry = window().map(|w| w.custom_elements());
        match registry.and_then(|r| r.when_defined("tonk-code").ok()) {
            Some(defined) => {
                let provider = provider.clone();
                let prose = notebook.prose.clone();
                spawn_local(async move {
                    let _ = JsFuture::from(defined).await;
                    let _ = provider.append_child(&prose);
                });
            }
            // No registry (not a browser) — mount anyway rather than never.
            None => {
                let _ = provider.append_child(&notebook.prose);
            }
        }
    }
}

/// Writes a commit made that the rows may not show yet, each with the
/// time (`Date.now()` milliseconds) after which the store wins again.
#[derive(Default)]
struct Pending {
    /// Block sources written, by entity.
    edits: HashMap<String, PendingEdit>,
    /// Blocks re-keyed: entity to key.
    keys: HashMap<String, (String, f64)>,
    /// Blocks removed.
    removed: HashMap<String, f64>,
    /// Sources of blocks inserted whose entities have not appeared yet.
    /// While any are outstanding, commits and projections wait.
    inserts: Vec<String>,
    inserts_until: f64,
}

/// One block source a commit wrote.
struct PendingEdit {
    /// What we wrote.
    source: String,
    until: f64,
}

/// Shared notebook state: the prose document, where to evaluate, and the
/// per-fence cells bound so far.
struct Notebook {
    /// The `<tonk-notebook>` element itself — where the block rows live and
    /// where the edit commands are dispatched from. Another one once a draft
    /// goes on as the notebook it created.
    host: RefCell<HtmlElement>,
    /// What holds the editor, and moves with it.
    provider: HtmlElement,
    prose: Element,
    repo: String,
    branch: String,
    closures: Closures,
    /// What watches the editor and the rows, with its callback, which has to
    /// live as long.
    watch: RefCell<Option<Watch>>,
    /// Fence wrappers already wired, keyed by the cell id stamped on them.
    /// Keeps a re-scan from binding the same fence twice.
    cells: RefCell<HashMap<String, Rc<Cell>>>,
    /// The BASE: the blocks the editor's text was last brought in line
    /// with, by a projection or by a commit, in document order. An edit is
    /// the editor's text diffed against these.
    ///
    /// Deliberately not the store's latest rows. Diffing against rows that
    /// already carry another replica's edit reads the editor's older text
    /// for that block as a local change, and the commit writes it back over
    /// the remote edit.
    blocks: RefCell<Vec<Block>>,
    /// Writes this element made that the rows may not show yet.
    pending: RefCell<Pending>,
    /// The editor's text as of the base: what it read back after the last
    /// projection, or what the last commit wrote. Differing from the
    /// editor's live text means the author has typed since.
    projected: RefCell<String>,
    /// Each block's row source as of the last projection, by entity. A row
    /// that still says the same keeps the editor's spelling of the block
    /// (see [`respell`]).
    seen: RefCell<HashMap<String, String>>,
    /// The title last written, so a commit that leaves the heading alone
    /// does not rewrite the notebook's name.
    title: RefCell<Option<String>>,
    /// Whether the store's blocks have been projected into the editor yet.
    /// Until they have, an edit has nothing truthful to diff against.
    projected_once: std::cell::Cell<bool>,
    /// Whether this was the draft of its notebook, and waits for the blocks
    /// it was created with.
    goes_on: std::cell::Cell<bool>,
    /// The block index the highlight currently marks, so marking is a no-op
    /// when the caret has not left its block. Writing `class` is a DOM
    /// mutation that re-fires `selectionchange`; without this the marker
    /// re-enters itself and spins.
    marked: std::cell::Cell<i32>,
    /// The `selectionchange` closure, kept alive and re-registered on the
    /// prose shadow root once the lazy-loaded editor creates one.
    selection_listener: ListenerCell,
    /// Whether that root listener has been added, so it is added once.
    selection_bound: std::cell::Cell<bool>,
    /// True while this element is mutating its own DOM. The observer watches
    /// the editor subtree, and binding a fence writes into it (a result slot,
    /// a `source` attribute), so without this each bind re-enters the
    /// observer callback that triggered it.
    settling: std::cell::Cell<bool>,
}

impl Notebook {
    fn host(&self) -> HtmlElement {
        self.host.borrow().clone()
    }

    /// Watch the prose subtree and bind fences as they appear.
    fn observe(self: &Rc<Self>) {
        // Project and bind whatever is already present (the observer only
        // reports future mutations, and the rows may have landed already).
        self.project_blocks();
        self.bind_fences();

        let notebook = self.clone();
        let callback = Closure::wrap(Box::new(move || {
            if notebook.settling.get() {
                return;
            }
            // Project on a fresh task, never inline.
            //
            // A MutationObserver callback runs SYNCHRONOUSLY inside the DOM
            // write that triggered it — and ProseMirror writes the editor's
            // DOM from `dispatchTransaction`. Projecting inline therefore
            // called `setMarkdown` in the middle of a ProseMirror
            // transaction, replacing the document under the transaction that
            // was still applying: "TextSelection endpoint not pointing into
            // a node with inline content", then "no position after the
            // top-level node" on the next keypress, with the caret landing
            // past the end of a document that had been swapped beneath it.
            //
            // `settling` guards re-entry from our OWN writes; it cannot
            // guard this, because the re-entry comes from ProseMirror's
            // update rather than ours. Deferring lets the transaction finish
            // and applies the projection to a settled editor.
            let deferred_notebook = notebook.clone();
            let deferred = Closure::once_into_js(move || {
                if deferred_notebook.settling.get() {
                    return;
                }
                deferred_notebook.settling.set(true);
                deferred_notebook.project_blocks();
                deferred_notebook.bind_fences();
                deferred_notebook.settling.set(false);
            });
            if let Some(window) = window() {
                let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                    deferred.unchecked_ref(),
                    0,
                );
            }
            // Re-register the shadow watch every tick: the root only exists
            // once the editor has mounted, which is after this observer was
            // created. Observing an already-observed target with the same
            // options is a no-op.
            if let (Some((observer, _)), Some(root)) = (
                notebook.watch.borrow().as_ref(),
                notebook.prose.shadow_root(),
            ) {
                let init = MutationObserverInit::new();
                init.set_child_list(true);
                init.set_subtree(true);
                let node: web_sys::Node = root.into();
                let _ = observer.observe_with_options(node.unchecked_ref::<Element>(), &init);
            }
            // Re-register the pane watch every tick: the pane may have only
            // just arrived, and observing an already-observed target with the
            // same options is a no-op.
            if let (Some((observer, _)), Ok(Some(pane))) = (
                notebook.watch.borrow().as_ref(),
                notebook.host().query_selector(".notebook-data"),
            ) {
                let init = MutationObserverInit::new();
                init.set_child_list(true);
                init.set_subtree(true);
                init.set_character_data(true);
                init.set_attributes(true);
                let _ = observer.observe_with_options(&pane, &init);
            }
        }) as Box<dyn FnMut()>);

        let Ok(observer) = MutationObserver::new(callback.as_ref().unchecked_ref()) else {
            return;
        };
        let init = MutationObserverInit::new();
        init.set_child_list(true);
        init.set_subtree(true);
        // Rows carry their data in `data-*` attributes, so a store update that
        // rewrites an existing row is an ATTRIBUTE change, not a child list
        // one. Without this a block edit never reaches the projection.
        init.set_attributes(true);
        init.set_character_data(true);
        let _ = observer.observe_with_options(&self.prose, &init);
        // And the shadow root, where the document actually renders. A
        // MutationObserver does not cross a shadow boundary, so watching only
        // the host misses every fence.
        if let Some(root) = self.prose.shadow_root() {
            let node: web_sys::Node = root.into();
            let _ = observer.observe_with_options(node.unchecked_ref::<Element>(), &init);
        }
        // The hidden block rows are siblings of the editor, under the host.
        // Watch the ROW CONTAINER, not the host: the editor also lives under
        // the host, so a subtree observer there would see `project_blocks`'s
        // own write into the editor and re-fire itself forever.
        //
        // The container is rendered by a nested `<tonk-display>` that resolves
        // asynchronously, so it is usually absent at connect. Watch the host's
        // direct children (childList WITHOUT subtree, which the editor's own
        // mutations never reach) until it appears, then watch it properly.
        // Watch the ROW PANE's whole subtree. The rows render deep inside it,
        // from nested `<tonk-display>`s that resolve on their own schedule —
        // often hundreds of milliseconds after connect, and always after any
        // bounded retry would have given up.
        //
        // The pane is a static child of the view template, so it is normally
        // here already. When it is not, watch the host's DIRECT children so
        // its arrival is noticed and the pane can then be watched properly.
        // Deliberately not a host SUBTREE watch: that would see the editor's
        // own mutations and re-enter the projection that caused them.
        if let Ok(Some(pane)) = self.host().query_selector(".notebook-data") {
            let _ = observer.observe_with_options(&pane, &init);
        }
        let shallow = MutationObserverInit::new();
        shallow.set_child_list(true);
        let _ = observer.observe_with_options(&self.host(), &shallow);

        *self.watch.borrow_mut() = Some((observer, callback));

        // The rows can also land BEFORE the observer registers — the nested
        // displays resolve on their own schedule, and a MutationObserver only
        // reports future mutations. Re-check on a few animation frames so a
        // race that lost is still caught; each pass is idempotent (an
        // unchanged projection is a no-op) and they stop as soon as one
        // projects.
        self.clone().retry_projection(RETRIES);
    }

    /// Re-attempt the projection for a few frames, in case the rows landed
    /// before the observer was watching.
    fn retry_projection(self: Rc<Self>, remaining: u32) {
        if remaining == 0 || self.projected_once.get() {
            return;
        }
        let notebook = self.clone();
        let callback = Closure::once_into_js(move || {
            if !notebook.settling.get() {
                notebook.settling.set(true);
                notebook.project_blocks();
                notebook.bind_fences();
                notebook.settling.set(false);
            }
            notebook.retry_projection(remaining - 1);
        });
        if let Some(window) = window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                callback.unchecked_ref(),
                RETRY_MS,
            );
        }
    }

    /// The blocks the rows currently carry, in document order, or `None`
    /// when there is nothing to project yet.
    fn read_rows(&self) -> Option<Vec<Block>> {
        let host = self.host();
        let rows = host.query_selector_all(".notebook-block-row").ok()?;
        // Sources come from the block rows, one per block entity, in
        // whatever order they landed. Order comes from the notebook's own
        // `block` sequence, rendered as `.notebook-order__item` rows in
        // position order with the entry's key on each.
        //
        // The rows come from a DIRECTORY display — every block in the
        // space, not just this notebook's — because a block row is
        // rendered per block entity rather than per notebook. Each row
        // carries the notebook it belongs to, so the filter is here:
        // without it a notebook shows every other notebook's blocks,
        // and editing one rewrites blocks it does not own.
        let notebook = host.dataset().get("notebook");
        let mut sources: HashMap<String, String> = HashMap::new();
        let mut arrival: Vec<String> = Vec::new();
        for index in 0..rows.length() {
            let Some(row) = rows
                .item(index)
                .and_then(|n| n.dyn_into::<HtmlElement>().ok())
            else {
                continue;
            };
            let dataset = row.dataset();
            let (Some(entity), Some(source)) = (dataset.get("block"), dataset.get("source")) else {
                continue;
            };
            if let Some(notebook) = &notebook
                && dataset.get("notebook").as_deref() != Some(notebook.as_str())
            {
                continue;
            }
            if sources.insert(entity.clone(), source).is_none() {
                arrival.push(entity);
            }
        }
        // No rows before the first projection is "not loaded yet". After
        // it, it is a notebook whose every block was deleted, which is
        // still something to project.
        if sources.is_empty() && !self.projected_once.get() {
            return None;
        }

        let mut ordered: Vec<Block> = Vec::new();
        let mut placed: HashSet<String> = HashSet::new();
        if let Ok(entries) = host.query_selector_all(".notebook-order__item") {
            for index in 0..entries.length() {
                let Some(entry) = entries
                    .item(index)
                    .and_then(|n| n.dyn_into::<HtmlElement>().ok())
                else {
                    continue;
                };
                let dataset = entry.dataset();
                let (Some(entity), Some(key)) = (dataset.get("block"), dataset.get("key")) else {
                    continue;
                };
                // An entry whose block has no source row yet is skipped, not
                // rendered blank: its row may simply not have landed.
                let Some(source) = sources.get(&entity) else {
                    continue;
                };
                if placed.insert(entity.clone()) {
                    ordered.push(Block {
                        entity,
                        source: source.clone(),
                        key: Some(key),
                    });
                }
            }
        }
        // A block with a source but no entry (its placement never landed)
        // still shows, at the end, and gets a key on the next commit.
        for entity in arrival {
            if !placed.contains(&entity) {
                let source = sources[&entity].clone();
                ordered.push(Block {
                    entity,
                    source,
                    key: None,
                });
            }
        }
        Some(ordered)
    }

    /// The editor's live markdown.
    fn live(&self) -> Option<String> {
        reflect_string(self.prose.as_ref(), "value")
    }

    /// Bring the editor in line with the rows.
    ///
    /// Called whenever the rows change, which covers the first render, a
    /// commit of ours landing, and every other replica's edit. The rows
    /// are read through this element's own writes that have not landed
    /// yet, so a projection never undoes what the author just typed.
    ///
    /// When the author has typed since the last sync, that typing is
    /// committed FIRST, against the base the editor's text came from, and
    /// the rows are projected on top: their text stays, another replica's
    /// edit still lands, and nothing waits for the author to leave the
    /// block they are in.
    fn project_blocks(self: &Rc<Self>) {
        let Some(mut rows) = self.read_rows() else {
            return;
        };
        // A block whose entry did not render this time keeps the key it
        // had, rather than dropping to the end and being placed there.
        carry_keys(&mut rows, &self.blocks.borrow());
        sort_by_key(&mut rows);
        // A commit's inserted blocks have not reached the rows. Projecting
        // now would show the document without them, and diffing against a
        // base without them would insert them a second time.
        if !self.adopt_inserts(&rows) {
            return;
        }
        // The blocks a draft was created with are here: from now on what
        // its editor holds beyond them is typing to commit.
        if self.goes_on.replace(false) {
            *self.blocks.borrow_mut() = rows.clone();
            self.projected_once.set(true);
        }

        let live = self.live().unwrap_or_default();
        let typed = self.projected_once.get()
            && !self.is_draft()
            && self.editor_mounted()
            && live != *self.projected.borrow();
        if typed {
            self.commit();
            if !self.pending.borrow().inserts.is_empty() {
                return;
            }
        }

        let mut stored = rows;
        self.overlay(&mut stored);
        let rows_now: HashMap<String, String> = stored
            .iter()
            .map(|block| (block.entity.clone(), block.source.clone()))
            .collect();
        respell(&mut stored, &self.seen.borrow(), &self.blocks.borrow());
        *self.seen.borrow_mut() = rows_now;

        let sources: Vec<String> = stored.iter().map(|b| b.source.clone()).collect();
        let document = project(&sources);
        *self.blocks.borrow_mut() = stored;
        self.projected_once.set(true);
        if document != self.live().unwrap_or_default() {
            // `.value`, not text content: the light-DOM text is read once at
            // mount, while the property routes through `setMarkdown`, which
            // replaces only the characters that differ and leaves the caret
            // alone. Writing text content on a live editor would reset it.
            let _ =
                js_sys::Reflect::set(&self.prose, &"value".into(), &JsValue::from_str(&document));
        }
        self.settle_base();
    }

    /// Take the blocks our pending inserts produced into the base, once
    /// they have all shown up in `rows`. Returns false while still waiting.
    ///
    /// Matched by source: the entity derives on the other side, and commits
    /// wait while inserts are out, so nothing has changed these sources
    /// since they were sent.
    fn adopt_inserts(&self, rows: &[Block]) -> bool {
        let mut pending = self.pending.borrow_mut();
        if pending.inserts.is_empty() {
            return true;
        }
        let mut base = self.blocks.borrow_mut();
        // Until the wait is over, an insert has landed only once its
        // entry shows too; after it, a row alone will do.
        let expired = pending.inserts_until <= js_sys::Date::now();
        let landed = landed_inserts(rows, &base, &pending.inserts, expired);
        if landed.len() < pending.inserts.len() && !expired {
            return false;
        }
        pending.inserts.clear();
        // Each landed block goes into the base after the nearest block that
        // precedes it in the rows, so the base keeps the editor's order.
        for (index, block) in rows.iter().enumerate() {
            if !landed.iter().any(|b| b.entity == block.entity) {
                continue;
            }
            let after = rows[..index]
                .iter()
                .rev()
                .find_map(|prev| base.iter().position(|b| b.entity == prev.entity));
            base.insert(after.map_or(0, |at| at + 1), block.clone());
        }
        true
    }

    /// Record the editor's text as the base, as the editor itself spells it.
    ///
    /// The editor normalizes what it is given (an empty fence gains a line,
    /// trailing spaces go, `~~~` becomes backticks), so its text can differ
    /// from the projection that produced it. Taking the projection as the
    /// base instead made every such block look edited: the next commit
    /// rewrote it, and until then every remote change was held back as if
    /// the author were mid-edit.
    fn settle_base(&self) {
        let Some(value) = self.live() else {
            return;
        };
        let parts = split(&value);
        let mut base = self.blocks.borrow_mut();
        if parts.len() == base.len() {
            for (block, part) in base.iter_mut().zip(parts) {
                block.source = part;
            }
        }
        *self.projected.borrow_mut() = value;
    }

    /// Whether the editor core has mounted. Until it has, `value` is the
    /// buffered projection rather than anything the author typed.
    fn editor_mounted(&self) -> bool {
        js_sys::Reflect::get(&self.prose, &"editor".into()).is_ok_and(|editor| editor.is_truthy())
    }

    /// Read the rows through this element's writes that have not landed.
    ///
    /// Each pending write shadows the row it targets until the row shows
    /// it, or until it expires.
    ///
    /// Another replica's write to a block we have a write in flight for
    /// is shadowed too: ours lands after it and wins the block, as the
    /// later write. Projecting theirs meanwhile would replace the text
    /// under the author's caret, and the commit of whatever they typed
    /// next would put ours back. Two replicas typing in the same block at
    /// once therefore keep the later writer's text, not both: a merge
    /// would need the version each started from, which block rows do not
    /// carry.
    fn overlay(&self, stored: &mut Vec<Block>) {
        let now = js_sys::Date::now();
        let mut pending = self.pending.borrow_mut();
        pending.edits.retain(|entity, edit| {
            let Some(block) = stored.iter_mut().find(|b| &b.entity == entity) else {
                return edit.until > now;
            };
            if block.source == edit.source || edit.until <= now {
                // Landed, or never will: the row is the truth again.
                return false;
            }
            block.source = edit.source.clone();
            true
        });
        pending.keys.retain(|entity, (key, until)| {
            match stored.iter_mut().find(|b| &b.entity == entity) {
                Some(block) if block.key.as_deref() == Some(key.as_str()) => false,
                Some(block) if *until > now => {
                    block.key = Some(key.clone());
                    true
                }
                Some(_) => false,
                None => *until > now,
            }
        });
        pending
            .removed
            .retain(|entity, until| *until > now && stored.iter().any(|b| &b.entity == entity));
        stored.retain(|block| !pending.removed.contains_key(&block.entity));
        // A pending re-key moves its block.
        sort_by_key(stored);
    }

    /// Commit the editor's current document: split it into blocks, diff
    /// against the base, and write every change in ONE transaction.
    ///
    /// Runs on each of `<tonk-prose>`'s debounced `change` events, on
    /// blur, and before any projection that finds the author has typed.
    /// The block diff keeps each commit small however often it runs: a
    /// keystroke writes the one block it changed.
    fn commit(self: &Rc<Self>) {
        // Never commit before the store's blocks have been projected. Until
        // then the base is empty, so every block reads as newly created.
        //
        // An explicit flag, not `blocks.is_empty()`: a genuinely empty
        // notebook has no blocks either, and must still accept its first.
        if !self.projected_once.get() || !self.editor_mounted() {
            return;
        }
        // A DRAFT has no notebook to write to yet.
        //
        // Its blocks would be created against no owner, so they would
        // render nowhere and be re-minted on the next keystroke. The
        // author's body text is not lost: naming the notebook creates it,
        // the page navigates there, and what was typed is projected into
        // the real one.
        if self.is_draft() {
            return;
        }
        let Some(document) = self.live() else {
            return;
        };
        if document == *self.projected.borrow() {
            return;
        }
        // An earlier commit's inserts are still on their way. Diffing now
        // would insert them again; the projection that sees them land
        // commits whatever was typed meanwhile.
        if !self.pending.borrow().inserts.is_empty() {
            return;
        }

        let next = split(&document);
        let base = self.blocks.borrow().clone();
        let edit = reconcile(&base, &next);
        let moves = moves(&base, &edit);
        // The document's heading IS the notebook's title, so an edit that
        // changes the heading renames the notebook.
        let title = title_of(&document).filter(|t| self.title.borrow().as_deref() != Some(t));
        let notebook = self.notebook_entity();
        let text = commit_notation(&notebook, &base, &edit, title.as_deref());

        let until = js_sys::Date::now() + PENDING_MS;
        {
            let mut pending = self.pending.borrow_mut();
            for (entity, source) in &edit.changed {
                pending.edits.insert(
                    entity.clone(),
                    PendingEdit {
                        source: source.clone(),
                        until,
                    },
                );
            }
            for (entity, key) in &moves {
                pending.keys.insert(entity.clone(), (key.clone(), until));
            }
            for entity in &edit.removed {
                pending.removed.insert(entity.clone(), until);
            }
            if !edit.created.is_empty() {
                pending.inserts = edit.created.clone();
                pending.inserts_until = until;
            }
        }
        // The new base is the document as written, minus the blocks whose
        // entities the insert has yet to produce.
        let rebased: Vec<Block> = edit
            .order
            .iter()
            .zip(&next)
            .filter_map(|(slot, source)| {
                let entity = slot.as_ref()?;
                let key = moves
                    .iter()
                    .find(|(moved, _)| moved == entity)
                    .map(|(_, key)| key.clone())
                    .or_else(|| {
                        base.iter()
                            .find(|b| &b.entity == entity)
                            .and_then(|b| b.key.clone())
                    });
                Some(Block {
                    entity: entity.clone(),
                    source: source.clone(),
                    key,
                })
            })
            .collect();
        *self.blocks.borrow_mut() = rebased;
        *self.projected.borrow_mut() = document;
        if title.is_some() {
            *self.title.borrow_mut() = title;
        }

        let Some(text) = text else {
            return;
        };
        let inserting = !edit.created.is_empty();
        self.write(&text);
        if inserting {
            self.expire_inserts();
        }
    }

    /// Should the inserts never show up, stop waiting for them once they
    /// expire.
    fn expire_inserts(self: &Rc<Self>) {
        let notebook = self.clone();
        let expire = Closure::once_into_js(move || notebook.project_blocks());
        if let Some(window) = window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                expire.unchecked_ref(),
                PENDING_MS as i32 + 50,
            );
        }
    }

    /// Whether there is no notebook yet to write to.
    fn is_draft(&self) -> bool {
        self.host().has_attribute("draft")
    }

    /// Put the editor under `host`, with the caret where it was. An element
    /// that is moved loses the focus.
    fn move_to(self: &Rc<Self>, host: &HtmlElement) {
        let focused = self.prose.matches(":focus-within").unwrap_or(false);
        // A cell's own editor, where the caret is in one.
        let within = self
            .prose
            .shadow_root()
            .and_then(|root| root.active_element());
        *self.host.borrow_mut() = host.clone();
        let _ = host.append_child(&self.provider);
        // The provider knows its cells by what they announced to it, and
        // forgets them as it is moved.
        for cell in self.cells.borrow().values() {
            cell.announce();
        }
        if !focused {
            return;
        }
        let cell = within.filter(|within| within.local_name() == "tonk-code");
        let target = cell.unwrap_or_else(|| self.prose.clone());
        if let Some(target) = target.dyn_ref::<HtmlElement>() {
            let _ = target.focus();
        }
    }

    /// Transact `text`, a document of this notebook's commands.
    fn write(self: &Rc<Self>, text: &str) {
        let notebook = self.clone();
        let text = text.to_owned();
        spawn_local(async move {
            if let Err(message) = evaluate(&notebook.host(), &text, true).await {
                web_sys::console::error_1(&format!("notebook: commit failed: {message}").into());
                // Nothing of this write landed. Stop waiting for its
                // inserts, and let the next projection compare against
                // the rows: the author's text is still in the editor, so
                // it reads as typed and is committed again. After a pause,
                // so a write that keeps failing does not spin.
                notebook.pending.borrow_mut().inserts.clear();
                *notebook.projected.borrow_mut() = String::new();
                let retry = Closure::once_into_js(move || notebook.project_blocks());
                if let Some(window) = window() {
                    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                        retry.unchecked_ref(),
                        RETRY_COMMIT_MS,
                    );
                }
            }
        });
    }

    /// The notebook these blocks belong to.
    fn notebook_entity(&self) -> String {
        let dataset = self.host().dataset();
        if let Some(entity) = dataset.get("notebook") {
            return entity;
        }
        dataset
            .get("subject")
            .unwrap_or_else(|| "id:notebook/scratch".to_owned())
    }

    /// Take the editor out WITH its listeners, so nothing is left to call a
    /// dropped closure, and a later re-attach mounts a fresh one instead of
    /// finding this one and stopping.
    fn release(&self) {
        if let Some((observer, _)) = self.watch.borrow_mut().take() {
            observer.disconnect();
        }
        if let (Some(listener), Some(document)) = (
            self.selection_listener.borrow_mut().take(),
            window().and_then(|w| w.document()),
        ) {
            let _ = document.remove_event_listener_with_callback(
                "selectionchange",
                listener.as_ref().unchecked_ref(),
            );
        }
        self.provider.remove();
        self.closures.borrow_mut().clear();
    }

    /// Commit as the author types, and flush on blur so leaving the editor
    /// does not wait for the next change.
    fn install_editor_listeners(self: &Rc<Self>) {
        // Commit on every debounced `change`, not only when the caret
        // leaves a block. Holding edits until then left the author's text
        // in the editor alone for as long as they stayed in one block: a
        // reload lost it, and every other replica's edit was held back
        // behind it. The debounce already coalesces a burst of typing, and
        // the block diff writes only the block that changed.
        let notebook = self.clone();
        let on_change = Closure::wrap(Box::new(move |event: Event| {
            // The inner editor's `change` is ITS event, and it bubbles and is
            // composed. Left alone it reaches the host, where the view may
            // have wired command handlers. Stop it here.
            event.stop_propagation();
            notebook.mark_active_block();
            // A cell's `<tonk-code>` fires `change` per keystroke, composed,
            // so it arrives here retargeted to the prose host. Only prose's
            // own debounced `change` carries a `content` envelope; the
            // cell's keystroke reaches prose's document, and so its next
            // debounced `change`, anyway.
            let detail = event
                .dyn_ref::<CustomEvent>()
                .map(|c| c.detail())
                .unwrap_or(JsValue::NULL);
            if js_sys::Reflect::has(&detail, &"content".into()).unwrap_or(false) {
                notebook.commit();
            }
        }) as Box<dyn FnMut(Event)>);
        let _ = self
            .prose
            .add_event_listener_with_callback("change", on_change.as_ref().unchecked_ref());
        self.closures.borrow_mut().push(on_change);

        // The editor normalizes the text it was handed when its core
        // mounts. Take that as the base, or the first projection reads the
        // normalization as typing and commits it.
        //
        // Prose's own `ready` only. Every cell's `<tonk-code>` fires one
        // too, composed, so it arrives here retargeted to the prose host;
        // taking the editor's text as the base then swallowed whatever the
        // author had typed since the last commit, and the next projection
        // wrote the rows back over it. A fence typed as "```lang" + Enter
        // turned back into a paragraph and the caret fell out of the editor.
        let notebook = self.clone();
        let on_ready = Closure::wrap(Box::new(move |event: Event| {
            let origin = event.composed_path().get(0);
            let prose: &JsValue = notebook.prose.as_ref();
            if origin == *prose && notebook.projected_once.get() {
                notebook.settle_base();
            }
        }) as Box<dyn FnMut(Event)>);
        let _ = self
            .prose
            .add_event_listener_with_callback("ready", on_ready.as_ref().unchecked_ref());
        self.closures.borrow_mut().push(on_ready);

        // Moving the caret without typing still moves the block, so the
        // highlight tracks `selectionchange` too.
        //
        // On the SHADOW ROOT, not on `document`: the editor's content lives
        // inside `<tonk-prose>`'s shadow tree, and a selection there fires
        // `selectionchange` on the root that contains it. A listener on the
        // document sees the initial focus and nothing after — every caret
        // move within the editor is invisible to it.
        let notebook = self.clone();
        let on_selection = Closure::wrap(Box::new(move |_event: Event| {
            notebook.mark_active_block();
        }) as Box<dyn FnMut(Event)>);
        // On the DOCUMENT, and on the shadow root once it exists.
        //
        // A selection inside a shadow tree fires `selectionchange` on that
        // root, not on the document — but the prose core is lazy-loaded, so
        // at construction there is no root to attach to yet. Registering on
        // the document covers the pre-upgrade window; `retarget_selection`
        // adds the root listener the first time one is seen.
        if let Some(document) = web_sys::window().and_then(|w| w.document()) {
            let _ = document.add_event_listener_with_callback(
                "selectionchange",
                on_selection.as_ref().unchecked_ref(),
            );
        }
        self.selection_listener.borrow_mut().replace(on_selection);

        // Leaving the editor commits at once. `focusout` (not `blur`)
        // because blur does not bubble out of the editor's inner
        // contenteditable to the host element.
        //
        // `<tonk-prose>`'s value is its live document, so there is nothing
        // to wait for: a cell's keystrokes reach it synchronously.
        let notebook = self.clone();
        let on_blur = Closure::wrap(Box::new(move |_event: Event| {
            notebook.commit();
        }) as Box<dyn FnMut(Event)>);
        let _ = self
            .prose
            .add_event_listener_with_callback("focusout", on_blur.as_ref().unchecked_ref());
        self.closures.borrow_mut().push(on_blur);
    }

    /// The top-level block index the caret sits in, read off the raw
    /// ProseMirror view the editor handle exposes.
    fn caret_block_index(&self) -> Option<i32> {
        let editor = js_sys::Reflect::get(&self.prose, &"editor".into()).ok()?;
        if editor.is_falsy() {
            return None;
        }
        let view = js_sys::Reflect::get(&editor, &"view".into()).ok()?;
        let state = js_sys::Reflect::get(&view, &"state".into()).ok()?;
        let selection = js_sys::Reflect::get(&state, &"selection".into()).ok()?;
        let head = js_sys::Reflect::get(&selection, &"$head".into()).ok()?;
        // `index(0)` is the caret's position among the doc's top-level
        // children — exactly the block it sits in.
        let index = js_sys::Reflect::get(&head, &"index".into()).ok()?;
        let index: js_sys::Function = index.dyn_into().ok()?;
        index
            .call1(&head, &JsValue::from_f64(0.0))
            .ok()?
            .as_f64()
            .map(|n| n as i32)
    }

    /// Style the cell outputs inside the editor's shadow root.
    ///
    /// Results render INSIDE prose's shadow root, which document styles do
    /// not reach — so without this an output is unstyled text at full width,
    /// which is what made a query look like a wall of YAML.
    ///
    /// A small dedicated sheet rather than adopting the page's: the page's
    /// rules are written for a full-height inspector panel, and pulling all
    /// of them across would drag unrelated layout into an editor they were
    /// never written for. These are the notebook's own output styles, and
    /// they are the only thing this element renders.
    ///
    /// Idempotent — keyed on a flag stamped on the root.
    fn adopt_page_styles(&self) {
        let Some(root) = self.prose.shadow_root() else {
            return;
        };
        if js_sys::Reflect::get(&root, &"__tonkNotebookStyled".into())
            .map(|flag| flag.is_truthy())
            .unwrap_or(false)
        {
            return;
        }
        let Some(document) = window().and_then(|w| w.document()) else {
            return;
        };
        let Ok(style) = document.create_element("style") else {
            return;
        };
        style.set_text_content(Some(OUTPUT_CSS));
        let node: web_sys::Node = root.clone().into();
        if node.append_child(&style).is_ok() {
            let _ = js_sys::Reflect::set(&root, &"__tonkNotebookStyled".into(), &true.into());
        }
    }

    /// Where the editor's document actually lives.
    ///
    /// `<tonk-prose>` renders into a SHADOW ROOT, so the element itself has no
    /// children and a light-DOM query finds nothing — which is why every fence
    /// scan came back empty and the cells looked like plain markdown. Falls
    /// back to the element for a build that ever renders light.
    fn editor_root(&self) -> Element {
        self.prose
            .shadow_root()
            .map(|root| {
                let node: web_sys::Node = root.into();
                node.unchecked_into::<Element>()
            })
            .unwrap_or_else(|| self.prose.clone())
    }

    /// Mark the top-level nodes of the block the caret sits in.
    ///
    /// A notebook block is the commit unit, and it can span several nodes —
    /// a heading rides with the content under it. ProseMirror's own
    /// selection classes are per node, so on their own they show a heading
    /// lit while the paragraph it introduces stays dark, even though the
    /// two save together. This marks the whole run instead, so what is
    /// highlighted is what a commit will write.
    fn mark_active_block(&self) {
        // Only mark when the caret is actually in THIS notebook.
        //
        // The listener is document-wide, and a notebook nests: every result
        // card renders a `<tonk-display>` whose view is itself a notebook, so
        // one document can hold dozens, each with its own listener. Without
        // this check every one of them runs on every caret move and clears
        // `.md-doc > *` — including the marks the notebook the caret is
        // actually in just set. The band appeared and was wiped in the same
        // tick, so nothing ever rendered.
        if !self.holds_selection() {
            return;
        }
        // Writing `class` on a node is itself a DOM mutation, and mutating
        // inside the editor re-fires `selectionchange` — so marking
        // unconditionally re-enters this immediately and spins. Only touch
        // the DOM when the span actually moved.
        let caret = self.caret_block_index().unwrap_or(-1);
        if self.marked.get() == caret {
            return;
        }
        self.marked.set(caret);

        // THIS editor's document, and its children only.
        //
        // `query_selector_all(".md-doc > *")` on the shadow root matches every
        // `.md-doc` under it — and a notebook nests, so the six notebooks a
        // result gallery renders each contribute their own. The node list then
        // runs past this document's blocks and its indices no longer line up
        // with `projected`, so the span marked the wrong nodes and the clear
        // reached into other notebooks' documents.
        let Ok(Some(md_doc)) = self.editor_root().query_selector(".md-doc") else {
            return;
        };
        let nodes = md_doc.children();
        // Clear first: the caret leaving a block has to unmark it even when
        // the new position resolves to nothing.
        for index in 0..nodes.length() {
            if let Some(node) = nodes.item(index) {
                let _ = node.class_list().remove_1("nb-block-active");
            }
        }
        if caret < 0 {
            return;
        }
        let document = self.projected.borrow().clone();
        let Some((start, len)) = crate::blocks::span_at(&document, caret as usize) else {
            return;
        };
        for index in start..start + len {
            if let Some(node) = nodes.item(index as u32) {
                let _ = node.class_list().add_1("nb-block-active");
            }
        }
    }

    /// Whether the selection sits inside this notebook's editor.
    ///
    /// Tested against the EDITOR ROOT, not the `<tonk-prose>` host:
    /// `Node.contains` does not cross a shadow boundary, and the anchor the
    /// selection reports is the text node inside prose's shadow tree — so a
    /// containment test on the host is false even when the caret is right
    /// there. The shadow root does contain it.
    fn holds_selection(&self) -> bool {
        let Some(selection) = window().and_then(|w| w.get_selection().ok().flatten()) else {
            return false;
        };
        let Some(anchor) = selection.anchor_node() else {
            return false;
        };
        let root: web_sys::Node = self.editor_root().into();
        root.contains(Some(&anchor))
    }

    /// Attach the `selectionchange` listener to the prose shadow root, once
    /// it exists. The editor is lazy-loaded, so the root is absent when the
    /// element is constructed and a document listener alone never sees a
    /// caret move inside it.
    fn retarget_selection(&self) {
        if self.selection_bound.get() {
            return;
        }
        let Some(root) = self.prose.shadow_root() else {
            return;
        };
        let listener = self.selection_listener.borrow();
        let Some(listener) = listener.as_ref() else {
            return;
        };
        let target: web_sys::EventTarget = root.into();
        let _ = target
            .add_event_listener_with_callback("selectionchange", listener.as_ref().unchecked_ref());
        self.selection_bound.set(true);
    }

    /// Find every `dialog` fence in the document and bind the ones not yet
    /// bound. Idempotent — the stamped id is what makes a re-scan cheap.
    fn bind_fences(self: &Rc<Self>) {
        let Ok(wrappers) = self.editor_root().query_selector_all(FENCE_SELECTOR) else {
            return;
        };
        self.adopt_page_styles();
        self.retarget_selection();
        for index in 0..wrappers.length() {
            let Some(wrapper) = wrappers
                .item(index)
                .and_then(|n| n.dyn_into::<HtmlElement>().ok())
            else {
                continue;
            };
            // Only `dialog` fences are cells. The editor carries the language
            // the node view read off the fence info string.
            let Some(editor) = wrapper.query_selector("tonk-code").ok().flatten() else {
                continue;
            };
            let language = editor.get_attribute("language").unwrap_or_default();
            // A bare fence has no language at all; treat it as a cell.
            if !language.is_empty() && language != CELL_LANGUAGE {
                continue;
            }
            // Neither `dialog` nor the empty string names a pack; point the
            // editor at the real grammar so it highlights instead of erroring.
            if language != CELL_LANGUAGE {
                let _ = editor.set_attribute("language", CELL_LANGUAGE);
            }
            let id = match wrapper.dataset().get("notebookCell") {
                Some(id) => id,
                None => {
                    // A MONOTONIC counter, not the loop index. Two fences with
                    // the same index at different times are different cells:
                    // an unbound fence appearing at index 0 would reuse the id
                    // of a cell already bound there, collide in `cells`, and be
                    // skipped — left with no LSP source, so no diagnostics and
                    // no evaluation. Which is exactly what a second code block
                    // looked like.
                    //
                    // Global across notebooks, because the id names the LSP
                    // buffer. Only keys the buffer and the cell map; nothing
                    // persists it (see `plan/notebook.md`, open question 4).
                    let id = NEXT_CELL
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        .to_string();
                    let _ = wrapper.dataset().set("notebookCell", &id);
                    id
                }
            };
            if self.cells.borrow().contains_key(&id) {
                continue;
            }
            let cell = Rc::new(Cell::bind(self, &wrapper, &editor, &id));
            self.cells.borrow_mut().insert(id, cell);
        }
    }
}

/// One bound fence: its editor, the result node beneath it, and the state the
/// auto-evaluate needs.
struct Cell {
    editor: Element,
    /// The buffer the provider knows the editor by.
    source: String,
    result: Element,
}

impl Cell {
    /// Wire one fence: stamp the editor's LSP buffer URI, append a result
    /// node, and evaluate whenever the editor reports a clean frame.
    fn bind(notebook: &Rc<Notebook>, wrapper: &HtmlElement, editor: &Element, id: &str) -> Cell {
        // The LSP buffer URI scopes completion and diagnostics to this branch,
        // the same shape the inspector's cells use. The provider keys its
        // client by this string, so it must be unique per editor.
        let source = format!(
            "tonk-buffer:///{}/{}/notebook-{id}",
            notebook.repo, notebook.branch
        );
        let _ = editor.set_attribute("source", &source);

        let result = window()
            .and_then(|w| w.document())
            .and_then(|d| d.create_element("div").ok())
            .expect("document creates an element");
        result.set_class_name(RESULT_CLASS);
        let _ = wrapper.append_child(&result);

        // Tab inside a cell belongs to the editor (accept a completion, else
        // indent), but the embedded editor sits in a ProseMirror node view
        // whose host is focusable, so an unhandled Tab moves focus out of the
        // document instead. Swallow it here: CodeMirror's own keymap has
        // already run by the time this fires on the host, so preventing the
        // default only stops the focus move.
        let closure = Closure::wrap(Box::new(move |event: Event| {
            let Some(keyboard) = event.dyn_ref::<web_sys::KeyboardEvent>() else {
                return;
            };
            if keyboard.key() == "Tab" {
                event.prevent_default();
            }
        }) as Box<dyn FnMut(Event)>);
        let _ =
            editor.add_event_listener_with_callback("keydown", closure.as_ref().unchecked_ref());
        notebook.closures.borrow_mut().push(closure);

        // Leaving a cell needs no listener of its own: `focusout` is
        // composed, so the cell's reaches the prose host, whose listener
        // commits.

        let cell = Cell {
            editor: editor.clone(),
            source,
            result,
        };
        cell.announce();

        cell.install(notebook);
        cell
    }

    /// Announce the editor to the provider ourselves.
    ///
    /// `<tonk-code>` fires `tonk-code-connect` from its own
    /// `connectedCallback`, but these editors are created by prose's node
    /// view INSIDE its shadow root, on prose's schedule — which can be
    /// before this element appended the editor into the provider at all.
    /// A bubbling announcement made while the tree is still detached
    /// reaches nothing, and the provider then has no LSP client for the
    /// buffer: no diagnostics, no completion, and so no auto-evaluate.
    ///
    /// Re-announcing is safe: the provider keys its documents by `source`,
    /// so a repeat under the same URI is idempotent.
    fn announce(&self) {
        let detail = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&detail, &"source".into(), &self.source.as_str().into());
        let _ = js_sys::Reflect::set(&detail, &"language".into(), &CELL_LANGUAGE.into());
        let init = web_sys::CustomEventInit::new();
        init.set_detail(&detail);
        init.set_bubbles(true);
        init.set_composed(true);
        if let Ok(event) = CustomEvent::new_with_event_init_dict("tonk-code-connect", &init) {
            let _ = self.editor.dispatch_event(&event);
        }
    }

    /// Listen for the editor's `diagnostics` frame and evaluate on a clean
    /// one. Mirrors the inspector's auto-evaluate: the LSP has just validated
    /// the buffer, so this is the moment the document is worth running.
    fn install(&self, notebook: &Rc<Notebook>) {
        let editor = self.editor.clone();
        // In-flight guard: a diagnostics burst must not stack evaluates, and
        // a late reply from a superseded run must not overwrite a newer one.
        let running = Rc::new(std::cell::Cell::new(false));

        let cell_result = self.result.clone();
        let cell_editor = editor.clone();
        let held_closures = notebook.closures.clone();
        // The notebook's own routing context, handed to every card this cell
        // renders. Results live in prose's shadow root, and context
        // resolution reads an element's own `with` rather than walking
        // ancestors — so a `<tonk-display>` that is not stamped here resolves
        // no repository, and whatever its view mounts renders "no repository
        // in context" in place of the entity.
        let cell_context = format!("{}@{}", notebook.branch, notebook.repo);
        let closure = Closure::wrap(Box::new(move |event: Event| {
            let detail = event
                .dyn_ref::<CustomEvent>()
                .map(|c| c.detail())
                .unwrap_or(JsValue::NULL);
            let error_count = js_sys::Reflect::get(&detail, &"errorCount".into())
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u32;
            // A cell half typed is kept as it stands, and says what is wrong
            // with it beneath.
            if error_count > 0 {
                cell_result.set_inner_html(&render_errors(&editor_errors(&detail)));
                return;
            }
            let body = js_sys::Reflect::get(&detail, &"value".into())
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            if body.trim().is_empty() {
                cell_result.set_inner_html("");
                return;
            }
            // A mutation cell is recognized but never auto-run: there is
            // nowhere for its writes to land yet (checkpoints are a later
            // step), and running it against the live branch is exactly what
            // the design forbids.
            if writes(&body) {
                // A mutation is never run on a diagnostics frame. Offer it
                // instead: the same bolt the inspector uses to commit, so a
                // cell that writes is run deliberately rather than by typing.
                if cell_result
                    .query_selector(".evaluate-play")
                    .ok()
                    .flatten()
                    .is_none()
                {
                    // The same control the inspector uses: a filled pill
                    // that half-overlaps the cell's bottom-right corner. A
                    // bare `<button>` here read as a stray glyph rather
                    // than as the deliberate act it is.
                    cell_result.set_inner_html(
                        "<div class=\"notebook-cell-held\">\
                           <wa-button type=\"button\" class=\"evaluate-play is-visible\" \
                             variant=\"neutral\" appearance=\"filled\" size=\"small\" pill \
                             title=\"Run this cell — it writes (Cmd/Ctrl+Enter)\">\
                             <wa-icon name=\"bolt\" variant=\"solid\"></wa-icon>\
                           </wa-button>\
                         </div>",
                    );
                    if let Some(play) = cell_result.query_selector(".evaluate-play").ok().flatten()
                    {
                        let consumer = cell_editor.clone();
                        let slot = cell_result.clone();
                        let with = cell_context.clone();
                        let run = Closure::wrap(Box::new(move |event: Event| {
                            event.prevent_default();
                            event.stop_propagation();
                            let Some(body) = reflect_string(consumer.as_ref(), "value") else {
                                return;
                            };
                            let slot = slot.clone();
                            let consumer = consumer.clone();
                            let with = with.clone();
                            spawn_local(async move {
                                // `transact: true` — the deliberate act.
                                match evaluate(&consumer, &body, true).await {
                                    Ok(response) => slot.set_inner_html(&render_result(
                                        None,
                                        Some(&response),
                                        &with,
                                    )),
                                    Err(message) => slot.set_inner_html(&render_result(
                                        Some(&message),
                                        None,
                                        &with,
                                    )),
                                }
                            });
                        })
                            as Box<dyn FnMut(Event)>);
                        let _ = play.add_event_listener_with_callback(
                            "click",
                            run.as_ref().unchecked_ref(),
                        );
                        held_closures.borrow_mut().push(run);
                    }
                }
                return;
            }
            if running.get() {
                return;
            }
            running.set(true);
            let slot = cell_result.clone();
            let consumer = cell_editor.clone();
            let in_flight = running.clone();
            let with = cell_context.clone();
            spawn_local(async move {
                match evaluate(&consumer, &body, false).await {
                    Ok(response) => {
                        slot.set_inner_html(&render_result(None, Some(&response), &with))
                    }
                    Err(message) => {
                        slot.set_inner_html(&render_result(Some(&message), None, &with))
                    }
                }
                in_flight.set(false);
            });
        }) as Box<dyn FnMut(Event)>);

        let _ = editor
            .add_event_listener_with_callback("diagnostics", closure.as_ref().unchecked_ref());
        notebook.closures.borrow_mut().push(closure);

        // Cmd/Ctrl+Enter (and Shift+Enter) commit the cell, without
        // reaching for the zap.
        //
        // `<tonk-code>` already binds both and fires `run`; the inspector
        // listens for it and the notebook did not, so the keystroke did
        // nothing here. This is the zap's exact effect — a committing
        // evaluate — so a cell that writes runs deliberately either way.
        let run_editor = editor.clone();
        let run_slot = self.result.clone();
        let run_with = format!("{}@{}", notebook.branch, notebook.repo);
        let on_run = Closure::wrap(Box::new(move |event: Event| {
            event.prevent_default();
            event.stop_propagation();
            let Some(body) = reflect_string(run_editor.as_ref(), "value") else {
                return;
            };
            let slot = run_slot.clone();
            let consumer = run_editor.clone();
            let with = run_with.clone();
            spawn_local(async move {
                match evaluate(&consumer, &body, true).await {
                    Ok(response) => {
                        slot.set_inner_html(&render_result(None, Some(&response), &with))
                    }
                    Err(message) => {
                        slot.set_inner_html(&render_result(Some(&message), None, &with))
                    }
                }
            });
        }) as Box<dyn FnMut(Event)>);
        let _ = editor.add_event_listener_with_callback("run", on_run.as_ref().unchecked_ref());
        notebook.closures.borrow_mut().push(on_run);
    }
}

/// What the editor's `diagnostics` frame says is wrong: each error with its
/// line, from 1.
fn editor_errors(detail: &JsValue) -> Vec<(u32, String)> {
    let errors = js_sys::Reflect::get(detail, &"errors".into()).ok();
    let errors = errors.and_then(|errors| errors.dyn_into::<js_sys::Array>().ok());
    let each = errors.iter().flat_map(|errors| errors.iter());
    each.filter_map(|error| {
        let line = js_sys::Reflect::get(&error, &"line".into())
            .ok()?
            .as_f64()?;
        Some((line as u32, reflect_string(&error, "message")?))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonk_host::events::EVALUATE;
    use wasm_bindgen_test::wasm_bindgen_test_configure;

    wasm_bindgen_test_configure!(run_in_browser);

    /// The parts of `<tonk-prose>` and `<tonk-code>` a notebook relies on.
    const EDITORS: &str = r#"
        if (customElements.get("tonk-prose")) return;
        customElements.define("tonk-code", class extends HTMLElement {});
        customElements.define("tonk-prose", class extends HTMLElement {
            #value = null;
            editor = {};
            constructor() { super(); this.attachShadow({ mode: "open" }); }
            get value() { return this.#value ?? this.getAttribute("value") ?? ""; }
            set value(next) { this.#value = next; }
        });
    "#;

    const CREATED: &str = "notebook:n1";

    fn element(tag: &str, attributes: &[(&str, &str)]) -> HtmlElement {
        let document = window().unwrap().document().unwrap();
        let element = document.create_element(tag).unwrap();
        for (name, value) in attributes {
            element.set_attribute(name, value).unwrap();
        }
        element.unchecked_into()
    }

    fn body() -> HtmlElement {
        window().unwrap().document().unwrap().body().unwrap()
    }

    async fn pass(ms: i32) {
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            window()
                .unwrap()
                .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms)
                .unwrap();
        });
        JsFuture::from(promise).await.unwrap();
    }

    fn write(prose: &Element, text: &str) {
        js_sys::Reflect::set(prose, &"value".into(), &text.into()).unwrap();
    }

    fn text(prose: &Element) -> String {
        reflect_string(prose, "value").unwrap()
    }

    fn prose(host: &Element) -> Option<Element> {
        host.query_selector("tonk-prose").unwrap()
    }

    /// The index's draft, mounted, holding `text`.
    async fn draft(text: &str) -> (HtmlElement, Element) {
        js_sys::Function::new_no_args(EDITORS)
            .call0(&JsValue::UNDEFINED)
            .unwrap();
        crate::register_notebook();
        let draft = element(
            "tonk-notebook",
            &[("draft", ""), ("with", "main@did:key:z1")],
        );
        body().append_child(&draft).unwrap();
        pass(20).await;
        let editor = prose(&draft).unwrap();
        write(&editor, text);
        (draft, editor)
    }

    /// The page of the notebook `entity`, holding `blocks` in order.
    fn page(entity: &str, blocks: &[(&str, &str, &str)]) -> HtmlElement {
        let page = element(
            "tonk-notebook",
            &[
                ("data-notebook", entity),
                ("title", "T"),
                ("with", "main@did:key:z1"),
            ],
        );
        let rows = element("div", &[("class", "notebook-data"), ("hidden", "")]);
        for (block, key, source) in blocks {
            let entry = [
                ("class", "notebook-order__item"),
                ("data-block", *block),
                ("data-key", *key),
            ];
            rows.append_child(&element("i", &entry)).unwrap();
            let row = [
                ("class", "notebook-block-row"),
                ("data-block", *block),
                ("data-notebook", entity),
                ("data-source", *source),
            ];
            rows.append_child(&element("i", &row)).unwrap();
        }
        page.append_child(&rows).unwrap();
        page
    }

    /// Every document evaluated on the page while `during` runs.
    async fn evaluated(during: impl Future<Output = ()>) -> Vec<String> {
        let said = Rc::new(RefCell::new(Vec::new()));
        let heard = said.clone();
        let listener = Closure::<dyn FnMut(CustomEvent)>::new(move |event: CustomEvent| {
            let document = reflect_string(event.detail().unchecked_ref(), "document");
            heard.borrow_mut().extend(document);
        });
        let document = window().unwrap().document().unwrap();
        let callback = listener.as_ref().unchecked_ref();
        document
            .add_event_listener_with_callback(EVALUATE, callback)
            .unwrap();
        during.await;
        document
            .remove_event_listener_with_callback(EVALUATE, callback)
            .unwrap();
        said.take()
    }

    #[dialog_common::test]
    async fn it_goes_on_with_the_drafts_editor_and_saves_what_was_typed_meanwhile() {
        let (index, editor) = draft("# T").await;
        let draft = Draft::becoming(CREATED, "T", "# T").unwrap();
        assert!(
            !editor.has_attribute("switcher"),
            "the heading of what is a notebook now renames"
        );
        write(&editor, "# T\n\nwhile it is written");
        draft.leave();
        index.remove();
        pass(20).await;
        assert!(editor.is_connected(), "typed in between the two pages");
        write(&editor, "# T\n\nwhile it is written and drawn");

        let page = page(CREATED, &[("id:b1", "N1", "# T")]);
        let written = evaluated(async {
            body().append_child(&page).unwrap();
            pass(100).await;
        })
        .await;
        assert_eq!(prose(&page), Some(editor.clone()), "the same editor");
        assert_eq!(text(&editor), "# T\n\nwhile it is written and drawn");
        assert_eq!(written.len(), 1, "{written:?}");
        assert!(written[0].contains("while it is written and drawn"));
        assert!(written[0].contains("id:b1"), "the block that is there");
        assert!(
            !written[0].contains("insert!"),
            "no second one: {written:?}"
        );
        page.remove();
        pass(20).await;
    }

    #[dialog_common::test]
    async fn it_writes_nothing_where_nothing_was_typed_meanwhile() {
        let (index, editor) = draft("# T\n\nbody").await;
        let draft = Draft::becoming(CREATED, "T", "# T\n\nbody").unwrap();
        draft.leave();
        index.remove();
        let blocks = [("id:b1", "N1", "# T"), ("id:b2", "N5", "body")];
        let page = page(CREATED, &blocks);
        let written = evaluated(async {
            body().append_child(&page).unwrap();
            pass(100).await;
        })
        .await;
        assert_eq!(prose(&page), Some(editor));
        assert_eq!(written, Vec::<String>::new());
        page.remove();
        pass(20).await;
    }

    #[dialog_common::test]
    async fn it_stays_a_draft_where_no_notebook_was_created() {
        let (index, editor) = draft("# T").await;
        let draft = Draft::becoming(CREATED, "T", "# T").unwrap();
        write(&editor, "# T\n\ntyped on");
        draft.stay();
        assert!(editor.has_attribute("switcher"), "it can be named again");
        assert_eq!(prose(&index), Some(editor.clone()));
        assert_eq!(text(&editor), "# T\n\ntyped on");
        index.remove();
        pass(20).await;
    }

    #[dialog_common::test]
    async fn it_keeps_what_was_typed_until_the_notebook_opens_however_late() {
        let (index, editor) = draft("# T").await;
        let draft = Draft::becoming(CREATED, "T", "# T").unwrap();
        draft.leave();
        index.remove();
        write(&editor, "# T\n\ntyped");
        Parked::overdue(CREATED);
        let holder = editor.closest("[draft]").unwrap().unwrap();
        assert!(holder.text_content().unwrap().contains(OVERDUE));
        assert_eq!(text(&editor), "# T\n\ntyped");

        let page = page(CREATED, &[("id:b1", "N1", "# T")]);
        body().append_child(&page).unwrap();
        pass(100).await;
        assert_eq!(prose(&page), Some(editor.clone()));
        assert_eq!(text(&editor), "# T\n\ntyped");
        assert!(!holder.is_connected(), "and nothing is said any more");
        page.remove();
        pass(20).await;
    }

    #[dialog_common::test]
    async fn it_lets_the_draft_go_once_the_author_does() {
        let site = [("entity", "site:1"), ("model", "index")];
        let display = element("tonk-display", &site);
        body().append_child(&display).unwrap();
        let (index, editor) = draft("# T").await;
        display.append_child(&index).unwrap();
        Draft::becoming(CREATED, "T", "# T").unwrap().leave();
        index.remove();
        display.set_attribute("model", "notebook").unwrap();
        pass(20).await;
        assert!(editor.is_connected(), "the notebook's page is on its way");
        display.set_attribute("model", "elsewhere").unwrap();
        pass(20).await;
        assert!(!editor.is_connected(), "nothing is left over that page");
        display.remove();
    }

    #[dialog_common::test]
    async fn it_lets_the_draft_go_where_another_notebook_is_opened() {
        let (index, editor) = draft("# T").await;
        Draft::becoming(CREATED, "T", "# T").unwrap().leave();
        index.remove();
        let other = page("notebook:other", &[("id:b9", "N1", "# Other")]);
        body().append_child(&other).unwrap();
        pass(100).await;
        assert!(!editor.is_connected(), "nothing is left over the page");
        let shown = prose(&other).unwrap();
        assert_eq!(text(&shown), "# Other");
        other.remove();
        pass(20).await;
    }
}
