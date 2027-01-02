//! Render an [`EvaluateResponse`] to an HTML string.
//!
//! A direct port of the inspector's result rendering (formerly
//! `tonk-ui/src/components/space.rs`, Leptos `view!`) to plain HTML strings the
//! element injects via `set_inner_html`. The result panel is static once a
//! response lands — no reactivity is needed — so string building is both smaller
//! and lower-risk than imperative `web-sys` node construction, and it keeps the
//! crate free of Leptos and the query engine.
//!
//! The markup (classes, `<wa-*>` web components, notation rows) matches the
//! original so the app stylesheet styles it unchanged.

use dialog_notation::Syntax;
use dialog_query::Value;

use crate::response::{EvaluateResponse, QueryMatchBlock, QueryResult, Revision, Said};
use crate::row::{Row, name};

/// Escape text for safe interpolation into HTML element content / attributes.
pub(crate) fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// What a failed request says to a person: the worker's own sentence where it
/// refused what was asked, else the failure as it stands.
pub(crate) fn refusal(failure: &str) -> String {
    let body = failure.find('{').map(|at| &failure[at..]);
    let body = body.and_then(|body| serde_json::from_str::<serde_json::Value>(body).ok());
    let said = body
        .as_ref()
        .and_then(|body| body["error"]["message"].as_str());
    said.unwrap_or(failure).to_string()
}

/// Render the failure callout (when the most recent submit errored) plus the
/// result panel from the most recent successful response. Either may be empty.
pub fn render_result(failure: Option<&str>, response: Option<&EvaluateResponse>) -> String {
    let failure_html = match failure {
        Some(message) => format!(
            "<wa-callout variant=\"danger\">\
               <wa-icon slot=\"icon\" name=\"circle-exclamation\"></wa-icon>{}\
             </wa-callout>",
            esc(&refusal(message))
        ),
        None => String::new(),
    };
    let said_html: String = response
        .iter()
        .flat_map(|response| &response.diagnostics)
        .map(|said| {
            format!(
                "<wa-callout variant=\"warning\" class=\"evaluate-said\">\
                   <wa-icon slot=\"icon\" name=\"triangle-exclamation\"></wa-icon>{}\
                 </wa-callout>",
                esc(&said_text(said))
            )
        })
        .collect();
    let result_html = match response {
        Some(r) => render_evaluate_matches(
            &r.matches_before,
            &r.matches_after,
            r.revision_before.as_ref(),
            r.revision_after.as_ref(),
        ),
        None => String::new(),
    };
    format!(
        "<div class=\"evaluate-result\">\
           <div class=\"evaluate-failure\">{failure_html}</div>\
           {said_html}\
           <div class=\"evaluate-content\">{result_html}</div>\
         </div>"
    )
}

/// What `said` says, after the line it says it of.
pub(crate) fn said_text(said: &Said) -> String {
    match &said.range {
        Some(range) => format!("line {}: {}", range.start.line + 1, said.message),
        None => said.message.clone(),
    }
}

/// `text` as `<tonk-notation>` draws it. Nothing in a `<script>` is decoded,
/// so only a closing tag needs breaking up.
pub(crate) fn notation(text: &str) -> String {
    format!(
        "<tonk-notation><script type=\"text/tonk-notation\">{}</script></tonk-notation>",
        text.replace("</script", "<\\/script")
    )
}

/// Why the form that `block` is of has no answer.
fn render_block_error(error: &str) -> String {
    format!(
        "<wa-callout variant=\"danger\">\
           <wa-icon slot=\"icon\" name=\"circle-exclamation\"></wa-icon>{}\
         </wa-callout>",
        esc(error)
    )
}

/// Render the response's match blocks. When the commit changed the result set, a
/// `<wa-comparison>` slider contrasts pre/post; otherwise the blocks render once.
fn render_evaluate_matches(
    before: &[QueryMatchBlock],
    after: &[QueryMatchBlock],
    revision_before: Option<&Revision>,
    revision_after: Option<&Revision>,
) -> String {
    if after.is_empty() && before.is_empty() {
        let badge = revision_badge(revision_after.or(revision_before));
        return format!("<div class=\"evaluate-revision\">{badge}</div>");
    }
    if before == after {
        let badge = revision_badge(revision_after.or(revision_before));
        return format!(
            "<div class=\"evaluate-results wa-stack wa-gap-2xs\">\
               <div class=\"evaluate-revision\">{badge}</div>{}\
             </div>",
            render_result_tabs(after)
        );
    }
    format!(
        "<wa-comparison position=\"50\" class=\"evaluate-comparison\">\
           <div slot=\"before\" class=\"evaluate-side evaluate-side-before wa-stack wa-gap-2xs\">\
             <div class=\"evaluate-revision\">{}</div>{}\
           </div>\
           <div slot=\"after\" class=\"evaluate-side evaluate-side-after wa-stack wa-gap-2xs\">\
             <div class=\"evaluate-revision\">{}</div>{}\
           </div>\
         </wa-comparison>",
        revision_badge(revision_before),
        render_match_block_notation(before),
        revision_badge(revision_after),
        render_match_block_notation(after),
    )
}

/// The three swappable result views as a `<wa-tab-group>` — listed notation,
/// grouped tree, and per-block tables. The element wires the `wa-tab-show`
/// preference persistence after injecting this markup.
fn render_result_tabs(blocks: &[QueryMatchBlock]) -> String {
    format!(
        "<wa-tab-group id=\"evaluate-tabs\" class=\"evaluate-tabs\" placement=\"end\">\
           <wa-tab panel=\"listed\"><wa-icon name=\"list\" variant=\"solid\"></wa-icon></wa-tab>\
           <wa-tab panel=\"tree\"><wa-icon name=\"folder-tree\" variant=\"solid\"></wa-icon></wa-tab>\
           <wa-tab panel=\"table\"><wa-icon name=\"table\" variant=\"solid\"></wa-icon></wa-tab>\
           <wa-tab-panel name=\"listed\">{}</wa-tab-panel>\
           <wa-tab-panel name=\"tree\">{}</wa-tab-panel>\
           <wa-tab-panel name=\"table\">{}</wa-tab-panel>\
         </wa-tab-group>",
        render_match_block_notation(blocks),
        render_match_block_list(blocks),
        render_match_block_tables(blocks),
    )
}

// ---- Table view -------------------------------------------------------------

fn render_match_block_tables(blocks: &[QueryMatchBlock]) -> String {
    let inner: String = blocks.iter().map(render_match_block_table).collect();
    format!("<div class=\"query-tables wa-stack wa-gap-l\">{inner}</div>")
}

fn render_match_block_table(block: &QueryMatchBlock) -> String {
    let rows: Vec<(&QueryResult, Option<Row>)> = block
        .results
        .iter()
        .map(|result| (result, Row::read(&result.text)))
        .collect();
    // Column order: every member in first-seen order across the block's
    // results. What each row is a fact of leads, as its own column.
    let mut columns: Vec<&str> = Vec::new();
    for (name, _) in rows
        .iter()
        .flat_map(|(_, row)| row)
        .flat_map(|row| &row.fields)
    {
        if !columns.contains(&&**name) {
            columns.push(name);
        }
    }
    let head: String = columns
        .iter()
        .map(|name| format!("<th>{}</th>", esc(name)))
        .collect();
    let rows: String = rows
        .iter()
        .map(|(result, row)| {
            let this = match row {
                Some(row) => row.this.as_deref().unwrap_or_default(),
                None => &result.text,
            };
            let cells: String = columns
                .iter()
                .map(|name| {
                    let fields = row.iter().flat_map(|row| &row.fields);
                    let cell: String = fields
                        .filter(|(field, _)| field == name)
                        .map(|(_, value)| render_value(value))
                        .collect();
                    format!("<td>{cell}</td>")
                })
                .collect();
            format!(
                "<tr>\
                   <td class=\"query-table-this\">\
                     <wa-copy-button value=\"{0}\"><span>{0}</span></wa-copy-button>\
                   </td>{cells}\
                 </tr>",
                esc(this),
            )
        })
        .collect();
    let error = block.error.as_deref().map(render_block_error);
    format!(
        "<div class=\"query-table\">{}<table>\
           <thead><tr><th class=\"query-table-this\"><span>{}</span></th>{head}</tr></thead>\
           <tbody>{rows}</tbody>\
         </table></div>",
        error.unwrap_or_default(),
        esc(&block.label),
    )
}

// ---- Listed (notation) view -------------------------------------------------

fn render_match_block_notation(blocks: &[QueryMatchBlock]) -> String {
    let inner: String = blocks
        .iter()
        .flat_map(|block| {
            let error = block.error.as_deref().map(render_block_error);
            let rows = block.results.iter().map(|result| {
                format!(
                    "<div class=\"notation-record\">{}</div>",
                    notation(&result.text)
                )
            });
            error.into_iter().chain(rows)
        })
        .collect();
    format!("<div class=\"query-notation wa-stack wa-gap-s\">{inner}</div>")
}

// ---- Grouped tree view ------------------------------------------------------

fn render_match_block_list(blocks: &[QueryMatchBlock]) -> String {
    let inner: String = blocks
        .iter()
        .map(|block| {
            let error = block.error.as_deref().map(render_block_error);
            let results: String = block.results.iter().map(render_result_tree_item).collect();
            format!(
                "<wa-tree-item expanded>\
                   <span class=\"tonk-cm-name\">{}</span>{}{results}\
                 </wa-tree-item>",
                esc(&block.label),
                error.unwrap_or_default(),
            )
        })
        .collect();
    format!("<wa-tree class=\"query-tree\">{inner}</wa-tree>")
}

fn render_result_tree_item(result: &QueryResult) -> String {
    let Some(row) = Row::read(&result.text) else {
        return format!("<wa-tree-item>{}</wa-tree-item>", notation(&result.text));
    };
    let fields = row.fields.iter();
    let fields: String = fields
        .map(|(name, value)| render_tree_entry(name, value))
        .collect();
    // A command has no subject: its own name heads what it was sent.
    let (class, head) = match &row.this {
        Some(this) => ("tonk-cm-entity", this.clone()),
        None => ("tonk-cm-effect", format!(":{}", row.relation)),
    };
    format!(
        "<wa-tree-item expanded>\
           <span class=\"{class}\">{}</span>{fields}\
         </wa-tree-item>",
        esc(&head),
    )
}

/// A name, and under it what it holds.
fn render_tree_entry(name: &str, value: &Syntax) -> String {
    format!(
        "<wa-tree-item expanded>\
           <span class=\"tonk-cm-key\">{}</span>{}\
         </wa-tree-item>",
        esc(name),
        render_tree_value(value),
    )
}

/// A record by its members and a list by its items, each a node of its own.
fn render_tree_value(value: &Syntax) -> String {
    match value {
        Syntax::Map(members) if !members.is_empty() => members
            .iter()
            .map(|(key, value)| render_tree_entry(&name(key), value))
            .collect(),
        Syntax::Tuple(items) if !items.is_empty() => items
            .iter()
            .map(|item| match item {
                Syntax::Map(_) | Syntax::Tuple(_) => format!(
                    "<wa-tree-item expanded>\
                       <span class=\"tonk-cm-punctuation\">·</span>{}\
                     </wa-tree-item>",
                    render_tree_value(item)
                ),
                item => format!("<wa-tree-item>{}</wa-tree-item>", render_value(item)),
            })
            .collect(),
        value => format!("<wa-tree-item>{}</wa-tree-item>", render_value(value)),
    }
}

// ---- Values -----------------------------------------------------------------

/// Render a single value as a highlighted `<span>`, applying the `tonk-cm-*`
/// class matching what it is. A text stands without its quotes: its colour
/// tells it from an entity.
fn render_value(value: &Syntax) -> String {
    let (class, text) = match value {
        Syntax::Constant(Value::String(text)) => ("tonk-cm-string", text.clone()),
        Syntax::Constant(Value::Entity(_) | Value::Symbol(_)) => {
            ("tonk-cm-entity", value.to_string())
        }
        Syntax::Constant(_) => ("tonk-cm-number", value.to_string()),
        Syntax::Reference(word) if matches!(&**word, "true" | "false") => {
            ("tonk-cm-number", word.clone())
        }
        Syntax::Variable(_) | Syntax::Blank => ("tonk-cm-variable", value.to_string()),
        value => ("tonk-cm-plain", value.to_string()),
    };
    format!("<span class=\"{class}\">{}</span>", esc(&text))
}

/// The full `#<base58>` form of a revision's `tree`, from the wire value.
///
/// The wire `tree` is a `TreeReference` — a Blake3 hash serialized as a byte
/// SEQUENCE (the typed value's `#<base58>` `Display` never reaches the wire). So
/// base58-encode the byte array to reconstruct the display form. A string value
/// (a hypothetical future shape) is used as-is; anything else yields `None`.
fn tree_display(tree: &serde_json::Value) -> Option<String> {
    match tree {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Array(bytes) => {
            let raw: Vec<u8> = bytes
                .iter()
                .filter_map(|b| b.as_u64().map(|n| n as u8))
                .collect();
            if raw.is_empty() {
                return None;
            }
            Some(format!("#{}", bs58::encode(raw).into_string()))
        }
        _ => None,
    }
}

/// Github-style short form of a tree reference (`#<base58>` → first 8 chars).
fn abbreviate_tree(tree: &str) -> String {
    const SHORT_LEN: usize = 8;
    let body = tree.strip_prefix('#').unwrap_or(tree);
    body.chars().take(SHORT_LEN).collect()
}

/// A revision as a `<wa-badge>` (truncated tree hash, full hash on `title`).
fn revision_badge(revision: Option<&Revision>) -> String {
    match revision.and_then(|rev| tree_display(&rev.tree)) {
        Some(full) => format!(
            "<wa-badge variant=\"neutral\" appearance=\"filled\" title=\"{}\">\
               <wa-icon name=\"code-commit\" slot=\"start\"></wa-icon>{}\
             </wa-badge>",
            esc(&full),
            esc(&abbreviate_tree(&full)),
        ),
        None => {
            "<wa-badge variant=\"neutral\" appearance=\"filled\">no commits</wa-badge>".to_owned()
        }
    }
}
