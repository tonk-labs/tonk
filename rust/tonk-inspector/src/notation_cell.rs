//! Demo (notation tour): a ```notation fence in a `<tonk-notebook>` as a
//! cell the worker evaluates with the Dialog notation's own pipeline.
//!
//! A YAML cell (`dialog-yaml`) runs on every clean frame of its language
//! server. The notation has no language server in tonk, so a notation cell
//! runs when asked: its Run button, or Cmd/Ctrl+Enter (`<tonk-code>`'s
//! `run`). The cells above it in the notebook are its context: their
//! definitions are in scope, the way a later paragraph reads an earlier one.
//!
//! The worker answers with JSON of its own (`notation_tour.rs` in the
//! worker): what each top-level form did, and each stage of the pipeline
//! (read, expanded, analysis, compiled), which this module draws as a
//! result and a row of collapsible sections.
//!
//! Everything here is demo scaffolding for the notation tour; delete this
//! file, its `mod` line and the two hooks in `notebook.rs` to remove it.

use std::cell::{Cell as Flag, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde::Deserialize;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, Event, HtmlElement, window};

use crate::element::reflect_string;

/// Fence info words that make a notation cell.
pub(crate) const LANGUAGES: [&str; 2] = ["notation", "dialog-notation"];

/// The `<tonk-code>` language a notation cell is highlighted as: the
/// notation is written in s-expressions, and the editor ships Clojure's.
pub(crate) const HIGHLIGHT: &str = "clojure";

/// The LSP `languageId` a notation cell reports (`<tonk-code>`'s
/// `lsp-language`), so it registers with the notebook's language server
/// as what it is, not as the `clojure` it is highlighted as. The server
/// answers no diagnostics and no completions for it yet: those wait for
/// a dialog query that checks the notation.
pub(crate) const LSP_LANGUAGE: &str = "dialog-notation";

/// The next notation cell's LSP buffer number, global like the YAML
/// cells' (`NEXT_CELL` in `notebook.rs`): it names the buffer and nothing
/// else.
static NEXT_BUFFER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What a notation cell posts to `/evaluate`.
pub(crate) const CONTENT_TYPE: &str = "application/x-dialog-notation+json";

/// The marker a bound notation fence carries.
const MARKER: &str = "notationCell";

/// Whether a fence's language makes it a notation cell.
pub(crate) fn is_notation(language: &str) -> bool {
    LANGUAGES.contains(&language)
}

/// The worker's answer to one cell.
#[derive(Deserialize, Default)]
struct Answer {
    /// Each top-level form of the cell, and what it did.
    #[serde(default)]
    forms: Vec<FormOutcome>,
    /// The pipeline's stages over the cell.
    #[serde(default)]
    stages: Vec<Stage>,
    /// Why nothing ran, when the cell was refused whole.
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize, Default)]
struct FormOutcome {
    /// The form as written.
    #[serde(default)]
    form: String,
    /// What kind of form: `select`, `assert`, `rule`, `concept`, ...
    #[serde(default)]
    kind: String,
    /// One line on what it did.
    #[serde(default)]
    summary: String,
    /// The columns of the rows it answered, if it asked.
    #[serde(default)]
    columns: Vec<String>,
    /// The rows it answered, each a value per column.
    #[serde(default)]
    rows: Vec<Vec<String>>,
    /// The rows as the notation prints them, when they are not a table.
    #[serde(default)]
    printed: Vec<String>,
    /// Markup it rendered, for a view.
    #[serde(default)]
    html: Option<String>,
    /// Why the notation refused it.
    #[serde(default)]
    refused: Option<Refusal>,
    /// What the analyzer warns about it.
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Deserialize, Default)]
struct Refusal {
    message: String,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    column: Option<u32>,
    #[serde(default)]
    excerpt: Option<String>,
}

#[derive(Deserialize, Default)]
struct Stage {
    /// `read`, `expanded`, `analysis`, `compiled`.
    name: String,
    /// One line on what the stage is.
    #[serde(default)]
    note: String,
    /// What it gave, as text.
    #[serde(default)]
    text: String,
}

/// Bind one ```notation fence: a Run button, a result node, and the
/// `run` keystroke.
pub(crate) fn bind(
    root: &Element,
    wrapper: &HtmlElement,
    editor: &Element,
    with: &str,
    closures: &Rc<std::cell::RefCell<Vec<Closure<dyn FnMut(Event)>>>>,
) {
    if editor.get_attribute("language").as_deref() != Some(HIGHLIGHT) {
        let _ = editor.set_attribute("language", HIGHLIGHT);
    }
    if wrapper.dataset().get(MARKER).is_some() {
        return;
    }
    let _ = wrapper.dataset().set(MARKER, "");
    let _ = wrapper.set_attribute("data-cell-language", "notation");
    register(editor, with);
    let Some(document) = window().and_then(|w| w.document()) else {
        return;
    };
    let Ok(bar) = document.create_element("div") else {
        return;
    };
    bar.set_class_name("notation-cell-bar");
    bar.set_inner_html(
        "<wa-button type=\"button\" class=\"notation-cell-run\" size=\"small\" \
           variant=\"brand\" appearance=\"outlined\" \
           title=\"Run this notation cell (Cmd/Ctrl+Enter)\">\
           <wa-icon slot=\"start\" name=\"play\" variant=\"solid\"></wa-icon>Run\
         </wa-button>\
         <span class=\"notation-cell-state\"></span>",
    );
    let Ok(result) = document.create_element("div") else {
        return;
    };
    result.set_class_name("notation-cell-result");
    let _ = wrapper.append_child(&bar);
    let _ = wrapper.append_child(&result);

    let running = Rc::new(Flag::new(false));
    let run = {
        let root = root.clone();
        let wrapper = wrapper.clone();
        let editor = editor.clone();
        let result = result.clone();
        let bar = bar.clone();
        let with = with.to_owned();
        let running = running.clone();
        let held = closures.clone();
        move || {
            if running.get() {
                return;
            }
            let Some(source) = reflect_string(editor.as_ref(), "value") else {
                return;
            };
            let context = context_before(&root, &wrapper);
            let body = serde_json::json!({ "source": source, "context": context }).to_string();
            running.set(true);
            let _ = wrapper.set_attribute("data-cell-state", "running");
            set_state(&bar, "running…");
            let result = result.clone();
            let wrapper = wrapper.clone();
            let editor = editor.clone();
            let bar = bar.clone();
            let with = with.clone();
            let running = running.clone();
            let held = held.clone();
            spawn_local(async move {
                let started = js_sys::Date::now();
                let answered =
                    tonk_host::consumer::evaluate_as(&editor, &body, CONTENT_TYPE, true).await;
                let took = js_sys::Date::now() - started;
                match answered {
                    Ok(value) => {
                        let text = js_sys::JSON::stringify(&value)
                            .ok()
                            .and_then(|s| s.as_string())
                            .unwrap_or_default();
                        let answer: Answer =
                            serde_json::from_str(&text).unwrap_or_else(|e| Answer {
                                error: Some(format!("the worker's answer did not decode: {e}")),
                                ..Answer::default()
                            });
                        let refused = answer.error.is_some()
                            || answer.forms.iter().any(|form| form.refused.is_some());
                        result.set_inner_html(&render(&answer, &with));
                        wire_watch(&result, &editor, &body, &with, &held);
                        let state = if refused { "refused" } else { "ran" };
                        let _ = wrapper.set_attribute("data-cell-state", state);
                        set_state(&bar, &format!("{state} in {took:.0} ms"));
                    }
                    Err(error) => {
                        result.set_inner_html(&format!(
                            "<div class=\"notation-error\">{}</div>",
                            escape(&error.message)
                        ));
                        let _ = wrapper.set_attribute("data-cell-state", "failed");
                        set_state(&bar, "failed");
                    }
                }
                running.set(false);
            });
        }
    };
    let run = Rc::new(run);

    if let Ok(Some(button)) = bar.query_selector(".notation-cell-run") {
        let run = run.clone();
        let click = Closure::wrap(Box::new(move |event: Event| {
            event.prevent_default();
            event.stop_propagation();
            run();
        }) as Box<dyn FnMut(Event)>);
        let _ = button.add_event_listener_with_callback("click", click.as_ref().unchecked_ref());
        closures.borrow_mut().push(click);
    }
    let keyed = {
        let run = run.clone();
        Closure::wrap(Box::new(move |event: Event| {
            event.prevent_default();
            event.stop_propagation();
            run();
        }) as Box<dyn FnMut(Event)>)
    };
    let _ = editor.add_event_listener_with_callback("run", keyed.as_ref().unchecked_ref());
    closures.borrow_mut().push(keyed);
}

fn set_state(bar: &Element, text: &str) {
    if let Ok(Some(state)) = bar.query_selector(".notation-cell-state") {
        state.set_text_content(Some(text));
    }
}

/// The sources of the notation cells above `wrapper`, in document order.
fn context_before(root: &Element, wrapper: &HtmlElement) -> Vec<String> {
    let mut context = Vec::new();
    let Ok(cells) = root.query_selector_all("[data-cell-language=notation]") else {
        return context;
    };
    for index in 0..cells.length() {
        let Some(cell) = cells
            .item(index)
            .and_then(|node| node.dyn_into::<HtmlElement>().ok())
        else {
            continue;
        };
        if cell.is_same_node(Some(wrapper)) {
            break;
        }
        if let Ok(Some(editor)) = cell.query_selector("tonk-code")
            && let Some(value) = reflect_string(editor.as_ref(), "value")
        {
            context.push(value);
        }
    }
    context
}

/// The answer as markup: each form's outcome, then the stages.
fn render(answer: &Answer, _with: &str) -> String {
    let mut out = String::new();
    if let Some(error) = &answer.error {
        out.push_str(&format!(
            "<div class=\"notation-error\" data-outcome=\"error\">{}</div>",
            escape(error)
        ));
    }
    for form in &answer.forms {
        out.push_str(&format!(
            "<div class=\"notation-form\" data-kind=\"{}\" data-outcome=\"{}\">",
            escape(&form.kind),
            if form.refused.is_some() {
                "refused"
            } else {
                "ok"
            }
        ));
        out.push_str(&format!(
            "<div class=\"notation-form-head\"><code class=\"notation-kind\">{}</code> {}</div>",
            escape(&form.kind),
            escape(&form.summary)
        ));
        for warning in &form.warnings {
            out.push_str(&format!(
                "<div class=\"notation-warning\"><strong>warning</strong> {}</div>",
                escape(warning)
            ));
        }
        if let Some(refused) = &form.refused {
            let place = match (refused.line, refused.column) {
                (Some(line), Some(column)) => format!(" at line {line}, column {column}"),
                (Some(line), None) => format!(" at line {line}"),
                _ => String::new(),
            };
            out.push_str(&format!(
                "<div class=\"notation-refusal\"><strong>refused{}</strong>: {}",
                escape(&place),
                escape(&refused.message)
            ));
            if let Some(excerpt) = &refused.excerpt {
                out.push_str(&format!("<pre>{}</pre>", escape(excerpt)));
            }
            out.push_str("</div>");
        }
        if !form.columns.is_empty() {
            out.push_str("<table class=\"notation-rows\"><thead><tr>");
            for column in &form.columns {
                out.push_str(&format!("<th>{}</th>", escape(column)));
            }
            out.push_str("</tr></thead><tbody>");
            for row in &form.rows {
                out.push_str("<tr>");
                for value in row {
                    out.push_str(&format!("<td>{}</td>", escape(value)));
                }
                out.push_str("</tr>");
            }
            out.push_str("</tbody></table>");
        } else if !form.printed.is_empty() {
            out.push_str("<pre class=\"notation-printed\">");
            for line in &form.printed {
                out.push_str(&escape(line));
                out.push('\n');
            }
            out.push_str("</pre>");
        }
        if let Some(html) = &form.html {
            out.push_str(&format!(
                "<div class=\"notation-html\"><div class=\"notation-html-rendered\">{html}</div>\
                 <pre class=\"notation-html-source\">{}</pre>\
                 <wa-button type=\"button\" class=\"notation-watch\" size=\"small\" \
                   appearance=\"outlined\" title=\"Keep this view current: the worker \
                   streams the driver's patches as the space changes\">Watch live</wa-button></div>",
                escape(html)
            ));
        }
        out.push_str("</div>");
    }
    if !answer.stages.is_empty() {
        out.push_str("<div class=\"notation-stages\">");
        for stage in &answer.stages {
            out.push_str(&format!(
                "<details class=\"notation-stage\" data-stage=\"{}\"><summary>{} \
                 <span class=\"notation-stage-note\">{}</span></summary><pre>{}</pre></details>",
                escape(&stage.name),
                escape(&stage.name),
                escape(&stage.note),
                escape(&stage.text)
            ));
        }
        out.push_str("</div>");
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Styles for notation cells, injected beside the notebook's own.
pub(crate) const CSS: &str = r#"
.notation-cell-bar { display: flex; align-items: center; gap: .5rem; margin: .25rem 0; }
.notation-cell-state { font-size: .75rem; opacity: .7; }
.notation-cell-result { font-size: .85rem; }
.notation-form { margin: .35rem 0; }
.notation-form-head { opacity: .85; }
.notation-kind { font-weight: 600; }
.notation-rows { border-collapse: collapse; margin: .25rem 0; }
.notation-rows th, .notation-rows td { border: 1px solid rgba(127,127,127,.35); padding: .15rem .5rem; text-align: left; }
.notation-refusal { color: var(--wa-color-danger-on-quiet, #b42318); }
.notation-refusal pre, .notation-stage pre, .notation-printed, .notation-html-source { white-space: pre-wrap; font-size: .75rem; margin: .25rem 0; }
.notation-warning { color: var(--wa-color-warning-on-quiet, #93370d); }
.notation-error { color: var(--wa-color-danger-on-quiet, #b42318); }
.notation-stages { display: flex; flex-direction: column; gap: .1rem; margin-top: .25rem; }
.notation-stage summary { cursor: pointer; font-size: .75rem; }
.notation-stage-note { opacity: .6; }
.notation-html-rendered [class="done"], .notation-live [class="done"] { text-decoration: line-through; opacity: .6; }
.notation-live { border: 1px solid var(--wa-color-brand-border-normal, #6a8); padding: .5rem; margin: .25rem 0; }
.notation-html-rendered { border: 1px dashed rgba(127,127,127,.5); padding: .5rem; margin: .25rem 0; }
"#;

thread_local! {
    /// The live views' subscriptions, held for the page's life.
    static LIVE: RefCell<Vec<tonk_host::consumer::Subscription>> = const { RefCell::new(Vec::new()) };
}

/// Wire the "Watch live" button of a view the cell rendered: it opens a
/// subscription on the branch's query route whose frames are the
/// driver's, and keeps a copy of the view current by its patches.
fn wire_watch(
    result: &Element,
    editor: &Element,
    body: &str,
    with: &str,
    closures: &Rc<std::cell::RefCell<Vec<Closure<dyn FnMut(Event)>>>>,
) {
    let Ok(Some(button)) = result.query_selector(".notation-watch") else {
        return;
    };
    let Ok(cell) = serde_json::from_str::<serde_json::Value>(body) else {
        return;
    };
    let live_body = serde_json::json!({ "notation_live": cell }).to_string();
    let with = with.to_owned();
    let editor = editor.clone();
    let host = button.parent_element();
    let click = Closure::wrap(Box::new(move |event: Event| {
        event.prevent_default();
        event.stop_propagation();
        let Some(host) = host.clone() else {
            return;
        };
        if host
            .query_selector(".notation-live")
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
        let Some(document) = window().and_then(|w| w.document()) else {
            return;
        };
        let Ok(live) = document.create_element("div") else {
            return;
        };
        live.set_class_name("notation-live");
        let _ = live.set_attribute("with", &with);
        let _ = live.set_attribute("data-frames", "0");
        let _ = live.set_attribute("data-patches", "0");
        let _ = live.set_inner_html("<em>watching…</em>");
        let _ = host.append_child(&live);
        install_frames(&live);
        let Ok(query) = js_sys::JSON::parse(&live_body) else {
            return;
        };
        let _ = &editor;
        spawn_local(async move {
            let tag = JsValue::from_str("notation-live");
            match tonk_host::consumer::subscribe_claimed(&live, &query, Some(&tag)).await {
                Ok(subscription) => LIVE.with(|held| held.borrow_mut().push(subscription)),
                Err(error) => live.set_inner_html(&format!(
                    "<div class=\"notation-error\">{}</div>",
                    escape(&error.message)
                )),
            }
        });
    }) as Box<dyn FnMut(Event)>);
    let _ = button.add_event_listener_with_callback("click", click.as_ref().unchecked_ref());
    closures.borrow_mut().push(click);
}

/// The version of the ops this page applies, dialog-html's
/// `wire::VERSION`. A stream that begins in another is refused whole.
const WIRE_VERSION: u64 = 3;

/// The property an element's bindings are kept on, as JSON text: never
/// an attribute, so the view's own attributes and CSS do not see them.
const BINDINGS: &str = "__notationBindings";

/// What a live view's page holds: each node the worker made, by its id,
/// and the event kinds the view's root listens for.
#[derive(Default)]
struct Drawn {
    nodes: HashMap<u64, web_sys::Node>,
    listening: HashSet<String>,
    /// Set when a stream began in a version this page does not know: no
    /// op is applied until the next `Begin`.
    refused: bool,
    /// The id the worker keeps the view under, from its frames: what a
    /// fired event is posted to.
    live: Option<u64>,
}

/// What a live view needs to apply its frames and post its events.
#[derive(Clone)]
struct LiveView {
    root: Element,
    drawn: Rc<RefCell<Drawn>>,
}

/// The host delivers each frame to the consumer's `reset` (a frame with
/// a kind it does not know is delivered whole), and errors to `error`.
fn install_frames(live: &Element) {
    let view = LiveView {
        root: live.clone(),
        drawn: Rc::new(RefCell::new(Drawn::default())),
    };
    let reset = Closure::wrap(Box::new(move |frame: JsValue, _opts: JsValue| {
        let text = js_sys::JSON::stringify(&frame)
            .ok()
            .and_then(|s| s.as_string())
            .unwrap_or_default();
        let Ok(frame) = serde_json::from_str::<serde_json::Value>(&text) else {
            return;
        };
        apply_frame(&view, &frame);
    }) as Box<dyn FnMut(JsValue, JsValue)>);
    let target = live.clone();
    let error = Closure::wrap(Box::new(move |detail: JsValue, _opts: JsValue| {
        let message = js_sys::Reflect::get(&detail, &"message".into())
            .ok()
            .and_then(|m| m.as_string())
            .unwrap_or_else(|| "the live view failed".into());
        let _ = target.set_attribute("data-error", &message);
    }) as Box<dyn FnMut(JsValue, JsValue)>);
    let _ = js_sys::Reflect::set(live, &"reset".into(), reset.as_ref());
    let _ = js_sys::Reflect::set(live, &"update".into(), reset.as_ref());
    let _ = js_sys::Reflect::set(live, &"error".into(), error.as_ref());
    reset.forget();
    error.forget();
}

fn bump(live: &Element, name: &str, by: u64) {
    let now = live
        .get_attribute(name)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let _ = live.set_attribute(name, &(now + by).to_string());
}

/// Apply one frame of the worker's ops, in order.
fn apply_frame(view: &LiveView, frame: &serde_json::Value) {
    let live = &view.root;
    if let Some(error) = frame.get("error").and_then(|e| e.as_str()) {
        let _ = live.set_attribute("data-error", error);
        return;
    }
    if let Some(took) = frame.get("took_ms").and_then(|t| t.as_f64()) {
        let _ = live.set_attribute("data-last-ms", &format!("{took:.2}"));
    }
    if let Some(id) = frame.get("live").and_then(|id| id.as_u64()) {
        view.drawn.borrow_mut().live = Some(id);
    }
    let Some(ops) = frame.get("ops").and_then(|ops| ops.as_array()) else {
        return;
    };
    let mut applied = 0;
    for op in ops {
        if apply_op(view, op).is_some() {
            applied += 1;
        } else {
            let _ = live.set_attribute("data-missed", &op.to_string());
        }
    }
    bump(live, "data-frames", 1);
    bump(live, "data-patches", applied);
}

/// One op of dialog-html's wire contract, as dialog-html serializes it:
/// `Begin` forgets every node and empties the root; `Create` makes a
/// detached node; `Set` gives a node new content, not its children;
/// `Place` puts a node under its parent (the root where none) before a
/// sibling (last where none); `Remove` takes a node out and forgets what
/// it dropped.
fn apply_op(view: &LiveView, op: &serde_json::Value) -> Option<()> {
    let live = &view.root;
    if let Some(begin) = op.get("Begin") {
        let version = begin.get("version")?.as_u64()?;
        let mut drawn = view.drawn.borrow_mut();
        drawn.nodes.clear();
        live.set_inner_html("");
        drawn.refused = version != WIRE_VERSION;
        if drawn.refused {
            let _ = live.set_attribute(
                "data-error",
                &format!(
                    "the view's ops are in version {version}, and this page applies {WIRE_VERSION}"
                ),
            );
            return None;
        }
        return Some(());
    }
    if view.drawn.borrow().refused {
        return None;
    }
    if let Some(create) = op.get("Create") {
        let id = create.get("id")?.as_u64()?;
        let node = create.get("node")?;
        let document = window()?.document()?;
        let made: web_sys::Node = match (node.get("Text"), node.get("Element")) {
            (Some(text), _) => document.create_text_node(text.as_str()?).into(),
            (None, Some(element)) => {
                let made = document
                    .create_element(element.get("tag")?.as_str()?)
                    .ok()?;
                set_attributes(&made, element, false)?;
                bind_events(view, &made, element);
                made.into()
            }
            (None, None) => return None,
        };
        view.drawn.borrow_mut().nodes.insert(id, made);
    } else if let Some(set) = op.get("Set") {
        let id = set.get("id")?.as_u64()?;
        let node = set.get("node")?;
        let held = view.drawn.borrow().nodes.get(&id)?.clone();
        match (node.get("Text"), node.get("Element")) {
            (Some(text), _) => held.set_text_content(Some(text.as_str()?)),
            (None, Some(element)) => {
                let made: Element = held.dyn_into().ok()?;
                set_attributes(&made, element, true)?;
                bind_events(view, &made, element);
            }
            (None, None) => return None,
        }
    } else if let Some(place) = op.get("Place") {
        let drawn = view.drawn.borrow();
        let node = drawn.nodes.get(&place.get("id")?.as_u64()?)?;
        let parent: web_sys::Node = match place.get("parent")?.as_u64() {
            Some(parent) => drawn.nodes.get(&parent)?.clone(),
            None => live.clone().into(),
        };
        let before = match place.get("before")?.as_u64() {
            Some(before) => Some(drawn.nodes.get(&before)?.clone()),
            None => None,
        };
        parent.insert_before(node, before.as_ref()).ok()?;
    } else if let Some(remove) = op.get("Remove") {
        let mut drawn = view.drawn.borrow_mut();
        if let Some(node) = drawn.nodes.get(&remove.get("id")?.as_u64()?)
            && let Some(parent) = node.parent_node()
        {
            parent.remove_child(node).ok()?;
        }
        for dropped in remove.get("dropped")?.as_array()? {
            drawn.nodes.remove(&dropped.as_u64()?);
        }
    } else {
        return None;
    }
    Some(())
}

/// An element's attributes as the op lists them: each with a value set
/// with `setAttribute`, each with none removed, and no other touched. On
/// a `Set`, a form control nobody is in also has its live property set,
/// since once someone has typed, ticked or chosen, the attribute no
/// longer drives what they see.
fn set_attributes(element: &Element, node: &serde_json::Value, set: bool) -> Option<()> {
    let attributes = node.get("attributes")?.as_array()?;
    for attribute in attributes {
        let name = attribute.get(0)?.as_str()?;
        match attribute.get(1)?.as_str() {
            Some(value) => element.set_attribute(name, value).ok()?,
            None => element.remove_attribute(name).ok()?,
        }
    }
    let focused = window()?
        .document()?
        .active_element()
        .is_some_and(|active| active.contains(Some(element)));
    if !set || focused {
        return Some(());
    }
    for attribute in attributes {
        let name = attribute.get(0)?.as_str()?;
        let value = attribute.get(1)?.as_str();
        if let Some(input) = element.dyn_ref::<web_sys::HtmlInputElement>() {
            match name {
                "value" => input.set_value(value.unwrap_or_default()),
                "checked" => input.set_checked(value.is_some()),
                _ => {}
            }
        } else if let Some(area) = element.dyn_ref::<web_sys::HtmlTextAreaElement>() {
            if name == "value" {
                area.set_value(value.unwrap_or_default());
            }
        } else if let Some(option) = element.dyn_ref::<web_sys::HtmlOptionElement>()
            && name == "selected"
        {
            option.set_selected(value.is_some());
        }
    }
    Some(())
}

/// Keep an element's bindings on it, the ones it had replaced, and have
/// the view's root listen for each kind of them.
fn bind_events(view: &LiveView, element: &Element, node: &serde_json::Value) {
    let bindings = node
        .get("events")
        .and_then(|events| events.as_array())
        .cloned()
        .unwrap_or_default();
    let _ = js_sys::Reflect::set(
        element,
        &BINDINGS.into(),
        &JsValue::from_str(&serde_json::Value::Array(bindings.clone()).to_string()),
    );
    for binding in &bindings {
        let Some(kind) = binding.get("kind").and_then(|kind| kind.as_str()) else {
            continue;
        };
        if view.drawn.borrow_mut().listening.insert(kind.to_owned()) {
            listen(view, kind);
        }
    }
}

/// The view's root listens for `kind`: when it fires on or in an element
/// the view bound an event of that kind on, the page reads off the event
/// what the binding asks, and nothing else, and posts the binding's id
/// with what it read to the worker that keeps the view, which builds the
/// command. The page is given no command and no row value. What the
/// command writes comes back as the worker's ops.
fn listen(view: &LiveView, kind: &str) {
    let root = view.root.clone();
    let drawn = view.drawn.clone();
    let kind_owned = kind.to_owned();
    let listener = Closure::wrap(Box::new(move |event: Event| {
        let kind = kind_owned.as_str();
        let Some(mut target) = event
            .target()
            .and_then(|target| target.dyn_into::<Element>().ok())
        else {
            return;
        };
        let bound = loop {
            if let Some(binding) = binding_of(&target, kind) {
                break Some((target.clone(), binding));
            }
            if target.is_same_node(Some(&root)) {
                break None;
            }
            match target.parent_element() {
                Some(parent) => target = parent,
                None => break None,
            }
        };
        let Some((element, binding)) = bound else {
            return;
        };
        if binding["prevent_default"].as_bool() == Some(true) {
            event.prevent_default();
        }
        if binding["stop_propagation"].as_bool() == Some(true) {
            event.stop_propagation();
        }
        let Some(live) = drawn.borrow().live else {
            return;
        };
        let data: Vec<serde_json::Value> = binding["reads"]
            .as_array()
            .map(|reads| {
                reads
                    .iter()
                    .map(|read| read_off(read, &event, &element))
                    .collect()
            })
            .unwrap_or_default();
        let request = serde_json::json!({
            "notation_fired": {
                "live": live,
                "fired": { "binding": binding["binding"], "data": data },
            }
        })
        .to_string();
        let _ = root.set_attribute("data-posted", &request);
        let root = root.clone();
        spawn_local(async move {
            if let Err(error) =
                tonk_host::consumer::evaluate_as(&root, &request, CONTENT_TYPE, true).await
            {
                let _ = root.set_attribute("data-error", &error.message);
            }
        });
    }) as Box<dyn FnMut(Event)>);
    let _ = view.root.add_event_listener_with_callback_and_bool(
        kind,
        listener.as_ref().unchecked_ref(),
        true,
    );
    listener.forget();
}

/// The binding of `kind` the view gave `element`, if it gave one.
fn binding_of(element: &Element, kind: &str) -> Option<serde_json::Value> {
    let text = js_sys::Reflect::get(element, &BINDINGS.into())
        .ok()?
        .as_string()?;
    let bindings: Vec<serde_json::Value> = serde_json::from_str(&text).ok()?;
    bindings
        .into_iter()
        .find(|binding| binding.get("kind").and_then(|k| k.as_str()) == Some(kind))
}

/// One read of a binding, off the event that fired, as dialog-html's
/// `Datum`: a text, a number or a boolean as it is, `undefined` or
/// `null` as `Absent`, anything else as `Unreadable`. The reads are a
/// closed set; one this page does not know reads as `Unreadable`.
fn read_off(read: &serde_json::Value, event: &Event, element: &Element) -> serde_json::Value {
    let get = |of: &JsValue, name: &str| -> JsValue {
        js_sys::Reflect::get(of, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    };
    let event_value: JsValue = event.clone().into();
    let property = |of: JsValue, which: &serde_json::Value| -> JsValue {
        match which.as_str() {
            Some("Value") => get(&of, "value"),
            Some("Checked") => get(&of, "checked"),
            _ => JsValue::UNDEFINED,
        }
    };
    let value = match read {
        serde_json::Value::String(name) => match name.as_str() {
            "Key" => get(&event_value, "key"),
            "Time" => get(&event_value, "timeStamp"),
            "Submitter" => get(&get(&event_value, "submitter"), "value"),
            _ => return serde_json::json!("Unreadable"),
        },
        serde_json::Value::Object(map) => {
            if let Some(which) = map.get("Target") {
                property(get(&event_value, "target"), which)
            } else if let Some(which) = map.get("Current") {
                property(element.clone().into(), which)
            } else if let Some(name) = map.get("Control").and_then(|name| name.as_str()) {
                let control = get(&get(&element.clone().into(), "elements"), name);
                get(&control, "value")
            } else if let Some(steps) = map.get("Detail").and_then(|steps| steps.as_array()) {
                let mut current = get(&event_value, "detail");
                for step in steps {
                    let Some(step) = step.as_str() else {
                        return serde_json::json!("Unreadable");
                    };
                    if current.is_undefined() || current.is_null() {
                        break;
                    }
                    current = get(&current, step);
                }
                current
            } else {
                return serde_json::json!("Unreadable");
            }
        }
        _ => return serde_json::json!("Unreadable"),
    };
    if value.is_undefined() || value.is_null() {
        serde_json::json!("Absent")
    } else if let Some(flag) = value.as_bool() {
        serde_json::json!({ "Boolean": flag })
    } else if let Some(number) = value.as_f64() {
        serde_json::json!({ "Number": number })
    } else if let Some(text) = value.as_string() {
        serde_json::json!({ "Text": text })
    } else {
        serde_json::json!("Unreadable")
    }
}

/// Register a notation cell's editor with the notebook's language server:
/// a buffer of its own under `with` (`branch@repo`), reported as
/// [`LSP_LANGUAGE`], and announced to the provider the way the YAML cells
/// are, since the editor can be mounted before it is inside the provider.
fn register(editor: &Element, with: &str) {
    let (branch, repo) = with.split_once('@').unwrap_or((with, ""));
    let id = NEXT_BUFFER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let source = format!("tonk-buffer:///{repo}/{branch}/notation-{id}");
    // The language first: setting `source` is what announces the editor.
    let _ = editor.set_attribute("lsp-language", LSP_LANGUAGE);
    let _ = editor.set_attribute("source", &source);
    let detail = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&detail, &"source".into(), &source.as_str().into());
    let _ = js_sys::Reflect::set(&detail, &"language".into(), &LSP_LANGUAGE.into());
    let init = web_sys::CustomEventInit::new();
    init.set_detail(&detail);
    init.set_bubbles(true);
    init.set_composed(true);
    if let Ok(event) = web_sys::CustomEvent::new_with_event_init_dict("tonk-code-connect", &init) {
        let _ = editor.dispatch_event(&event);
    }
}
