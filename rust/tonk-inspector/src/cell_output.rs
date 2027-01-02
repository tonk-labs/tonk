//! Rendering a cell's result the way a notebook wants it.
//!
//! The inspector's [`crate::render`] targets a full-height panel: it dumps
//! every match as notation text, unbounded. In a notebook that is wrong twice
//! over — the output sits between two paragraphs of prose, so it must be
//! compact and it must not push the next block off the screen. A query
//! returning 116 rows should not produce 116 screens of notation.
//!
//! So this renders an Observable-style output instead:
//!
//! - **A summary line** naming what came back, always. That alone is often
//!   the whole answer ("42 results") and it is one line tall.
//! - **A gallery of cards**, one per result, capped. Each card names its
//!   entity and its fields, and a card is small enough that a dozen fit in
//!   the space the notation dump gave to one.
//! - **`<tonk-display>` per card**, so a result is drawn by its concept's
//!   own view when the space defines one, and by the display's notation
//!   fallback when it does not. The model comes from the query's label, so
//!   this is the ordinary case rather than a special one — and a concept
//!   that gains a view later starts using it without a change here.
//! - **Nothing at all for an empty result** beyond the summary, so a cell
//!   that matches nothing stays one line.
//!
//! The cap matters more than it looks: an uncapped gallery is the same
//! failure as the notation dump, just prettier. What is dropped is stated in
//! the summary rather than silently truncated.

use crate::render::{esc, notation, said_text};
use crate::response::{EvaluateResponse, QueryMatchBlock, QueryResult};
use crate::row::Row;

/// How many result cards to render before summarising the rest.
///
/// Enough to see the shape of a result set, few enough that the cell stays
/// shorter than the prose around it.
const CARD_CAP: usize = 12;

/// Render a cell's output: a failure, or a response, or nothing.
///
/// `with` is the notebook's own routing context (`branch@repo`), stamped
/// onto every `<tonk-display>` a card mounts. It has to be passed down
/// rather than inherited: results render INSIDE prose's shadow root, and
/// context resolution reads an element's own `with` rather than walking
/// ancestors — so a card that is not stamped resolves no repository, and
/// whatever its view mounts renders "no repository in context".
pub fn render(failure: Option<&str>, response: Option<&EvaluateResponse>, with: &str) -> String {
    if let Some(message) = failure {
        return notice("error", &crate::render::refusal(message));
    }
    let Some(response) = response else {
        return String::new();
    };

    // The blocks a commit produced, else the ones it read.
    let blocks = if response.matches_after.is_empty() {
        &response.matches_before
    } else {
        &response.matches_after
    };
    let said = response.diagnostics.iter();
    said.map(|said| notice("warning", &said_text(said)))
        .chain(blocks.iter().map(|block| render_block(block, with)))
        .collect()
}

/// What is wrong with a cell that cannot run yet: each error, after its line.
pub fn render_errors(errors: &[(u32, String)]) -> String {
    let each = errors.iter();
    each.map(|(line, message)| notice("error", &format!("line {line}: {message}")))
        .collect()
}

/// One line that says something of the cell: `kind` is `error` or `warning`.
fn notice(kind: &str, message: &str) -> String {
    format!(
        "<div class=\"nb-out nb-out--{kind}\"><span class=\"nb-out__icon\">!</span>\
           <span class=\"nb-out__text\">{}</span></div>",
        esc(message)
    )
}

/// One query's results: a summary line plus a capped gallery.
fn render_block(block: &QueryMatchBlock, with: &str) -> String {
    if let Some(error) = &block.error {
        return notice("error", error);
    }
    let count = block.results.len();
    let summary = format!(
        "<div class=\"nb-out__summary\">\
           <span class=\"nb-out__label\">{}</span>\
           <span class=\"nb-out__count\">{}</span>\
         </div>",
        esc(&block.label),
        match count {
            0 => "no results".to_owned(),
            1 => "1 result".to_owned(),
            n => format!("{n} results"),
        }
    );
    if count == 0 {
        return format!("<div class=\"nb-out\">{summary}</div>");
    }

    let cards: Vec<String> = block
        .results
        .iter()
        .map(|result| render_card(result, with))
        .collect();
    let (shown, rest) = cards.split_at(count.min(CARD_CAP));
    // The rest folds away, Observable-style: one line saying how many,
    // and a click opens them in place. Native `<details>`, so it needs no
    // script and keeps its state while the cell is not re-run.
    let more = if rest.is_empty() {
        String::new()
    } else {
        format!(
            "<details class=\"nb-out__rest\">\
               <summary class=\"nb-out__more\">{} more</summary>\
               <div class=\"nb-out__gallery\">{}</div>\
             </details>",
            rest.len(),
            rest.concat()
        )
    };
    format!(
        "<div class=\"nb-out\">{summary}<div class=\"nb-out__gallery\">{}</div>{more}</div>",
        shown.concat()
    )
}

/// One result as a card.
///
/// A concept with members goes to a `<tonk-display>`, which draws it with
/// that concept's view where the space has one. Everything else is shown as
/// the notation it came as, text you can read, copy and evaluate: a fact of a
/// plain relation, which no view is of; a definition; and a command, which is
/// in the response but was never written to the branch, so a display
/// re-reading it would find nothing.
fn render_card(result: &QueryResult, with: &str) -> String {
    let row = Row::read(&result.text).filter(|row| row.record && !result.transient);
    let card = row.and_then(|row| Some((row.this.clone()?, row)));
    let Some(((this, row), relation)) = card.zip(result.relation.as_deref()) else {
        return format!(
            "<div class=\"nb-card nb-card--notation\">{}</div>",
            notation(&result.text)
        );
    };
    // A header names the row: its `name` when it has one, and always the
    // entity itself, so among many results each says which it is (and the id
    // can be copied into the next query).
    let named = row.text("name").map(str::trim);
    let named = named
        .filter(|name| !name.is_empty())
        .map(|name| format!("<span class=\"nb-card__name\">{}</span>", esc(name)));
    format!(
        "<div class=\"nb-card nb-card--display\">\
           <div class=\"nb-card__title\">{named}<span class=\"nb-card__entity\">{this}</span></div>\
           <tonk-display entity=\"{this}\" model=\"{}\" with=\"{}\"></tonk-display>\
         </div>",
        esc(relation),
        esc(with),
        named = named.unwrap_or_default(),
        this = esc(&this),
    )
}

#[cfg(test)]
mod tests {
    // These tests run in the browser: the wasm test runner
    // otherwise looks for Node.js, which CI's web leg has not
    // got. The directive is crate-global, but declaring it per
    // module keeps it from vanishing when one module goes.
    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    use super::*;
    use crate::response::{Position, Range, Said};

    const WITH: &str = "main@id:repo";

    fn result(text: &str) -> QueryResult {
        QueryResult {
            text: text.to_owned(),
            relation: None,
            transient: false,
        }
    }

    fn block(results: Vec<QueryResult>) -> QueryMatchBlock {
        QueryMatchBlock {
            label: "person/card".to_owned(),
            results,
            error: None,
        }
    }

    fn response(block: QueryMatchBlock) -> EvaluateResponse {
        EvaluateResponse {
            revision_before: None,
            revision_after: None,
            matches_before: vec![block.clone()],
            matches_after: vec![block],
            diagnostics: Vec::new(),
        }
    }

    /// A command is returned but never stored, so mounting a
    /// `<tonk-display>` for it re-reads nothing. It is drawn from the
    /// response instead, with what it was sent.
    #[dialog_common::test]
    fn it_draws_a_command_from_the_response_not_the_store() {
        let sent = "(:counter/add! {:subject did:key:z6MkCounter})";
        let mut stored = result("(id:x :counter/add {:subject did:key:z6MkCounter})");
        stored.transient = true;
        for command in [result(sent), stored] {
            let html = render_card(&command, WITH);
            assert!(!html.contains("<tonk-display"), "{html}");
            assert!(html.contains(":subject did:key:z6MkCounter"), "{html}");
        }
    }

    #[dialog_common::test]
    fn it_renders_nothing_without_a_response() {
        assert_eq!(render(None, None, WITH), "");
    }

    #[dialog_common::test]
    fn it_summarises_an_empty_result_in_one_line() {
        let html = render_block(&block(Vec::new()), WITH);
        assert!(html.contains("no results"));
        assert!(!html.contains("nb-out__gallery"), "no gallery for nothing");
    }

    /// A large result set shows its first cards and folds the rest behind
    /// one line that opens them in place, rather than dropping them.
    #[dialog_common::test]
    fn it_folds_the_results_past_the_cap() {
        let results = (0..40).map(|n| result(&format!("(id:thing/{n} :thing/name \"x\")")));
        let html = render_block(&block(results.collect()), WITH);
        let (shown, folded) = html.split_once("<details").expect("a fold");
        assert_eq!(shown.matches("class=\"nb-card ").count(), CARD_CAP);
        assert_eq!(folded.matches("class=\"nb-card ").count(), 28);
        assert!(folded.contains("28 more</summary>"), "{folded}");
        assert!(html.contains("40 results"));
    }

    /// No fold when everything fits.
    #[dialog_common::test]
    fn it_does_not_fold_a_short_result() {
        let short = block(vec![result("(id:thing/1 :thing/name \"x\")")]);
        assert!(!render_block(&short, WITH).contains("<details"));
    }

    /// A concept is its own model, so the result goes to a `<tonk-display>`,
    /// which draws the concept's view when one is defined and falls back to
    /// its own listing when none is. The display carries the notebook's
    /// routing context: results render inside prose's shadow root, and
    /// context resolution reads an element's own `with`.
    #[dialog_common::test]
    fn it_hands_a_concept_to_a_display() {
        let mut alice = result(r#"(id:alice :person/card* {:name "Alice"})"#);
        alice.relation = Some("app.crm.person/card".into());
        let html = render_card(&alice, WITH);
        assert!(html.contains("<tonk-display"), "{html}");
        assert!(html.contains("entity=\"id:alice\""), "{html}");
        assert!(html.contains("model=\"app.crm.person/card\""), "{html}");
        assert!(html.contains("with=\"main@id:repo\""), "{html}");
        // Among many results each says which it is, with its name.
        assert!(html.contains("nb-card__name\">Alice<"), "{html}");
        assert!(html.contains("nb-card__entity\">id:alice<"), "{html}");
    }

    /// No view is of a plain relation, and a definition is no fact: both are
    /// the notation they came as, so a copy of it evaluates.
    #[dialog_common::test]
    fn it_shows_what_no_view_draws_as_notation() {
        for text in [
            "(id:alice :person/name \"A & B </script>\")",
            "(concept :person/name :the app.person/name :as text)",
            // No relation came with it, and its name is none.
            "(id:alice :person/card {:name \"</script>\"})",
        ] {
            let html = render_card(&result(text), WITH);
            assert!(!html.contains("<tonk-display"), "{html}");
            assert_eq!(html.matches("</script>").count(), 1, "{html}");
            assert!(html.contains(&text[..20]), "{html}");
        }
    }

    #[dialog_common::test]
    fn it_reports_a_failure_without_a_gallery() {
        let html = render(Some("boom"), None, WITH);
        assert!(html.contains("nb-out--error"));
        assert!(html.contains("boom"));
    }

    /// One form without an answer hides no other's.
    #[dialog_common::test]
    fn it_reports_the_form_that_has_no_answer() {
        let mut failed = block(Vec::new());
        failed.error = Some("unreachable".into());
        let mut response = response(block(vec![result("(id:a :b/c 1)")]));
        response.matches_after.push(failed);
        let html = render(None, Some(&response), WITH);
        assert!(
            html.contains("1 result") && html.contains("unreachable"),
            "{html}"
        );
    }

    /// What was saved and is not in force is said above the results, at its
    /// line.
    #[dialog_common::test]
    fn it_says_what_was_accepted_with_a_warning() {
        let mut response = response(block(Vec::new()));
        response.diagnostics.push(Said {
            message: "not in force: (uninstall rule:x)".into(),
            range: Some(Range {
                start: Position { line: 2 },
            }),
        });
        let html = render(None, Some(&response), WITH);
        assert!(html.contains("nb-out--warning"), "{html}");
        assert!(
            html.contains("line 3: not in force: (uninstall rule:x)"),
            "{html}"
        );
    }

    #[dialog_common::test]
    fn it_says_a_refusal_in_the_workers_own_words() {
        let refused = r#"HTTP 400: {"error":{"kind":"analyze","message":"line 1: no such thing"}}"#;
        let html = render(Some(refused), None, "main@did:key:z");
        assert!(html.contains("line 1: no such thing"), "{html}");
        assert!(!html.contains("HTTP"), "{html}");
        let html = render(Some("fetch: offline {"), None, "main@did:key:z");
        assert!(html.contains("fetch: offline {"), "{html}");
    }
}
