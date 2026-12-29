//! Render-port behaviour: the HTML the inspector builds from an evaluate
//! response. The render/response modules are wasm-gated (their only non-test
//! consumer is the wasm `element`), so this test compiles on wasm only.

#![cfg(all(target_arch = "wasm32", target_os = "unknown"))]

use tonk_inspector::render::render_result;
use tonk_inspector::response::EvaluateResponse;
use wasm_bindgen_test::wasm_bindgen_test_configure;

wasm_bindgen_test_configure!(run_in_browser);

fn response(json: serde_json::Value) -> EvaluateResponse {
    serde_json::from_value(json).expect("response")
}

#[dialog_common::test]
async fn it_renders_a_failure_callout() {
    let html = render_result(Some("boom <bad>"), None);
    assert!(html.contains("wa-callout"), "failure renders a callout");
    assert!(html.contains("variant=\"danger\""));
    // The message is HTML-escaped.
    assert!(html.contains("boom &lt;bad&gt;"), "message escaped: {html}");
}

#[dialog_common::test]
async fn it_renders_an_empty_result_as_a_revision_badge() {
    let resp = response(serde_json::json!({
        "revision_after": { "tree": "#abcdefgh12345" },
        "matches_before": [],
        "matches_after": [],
    }));
    let html = render_result(None, Some(&resp));
    assert!(
        html.contains("wa-badge"),
        "empty result shows a revision badge"
    );
    // Tree hash is truncated to 8 chars (the `#` stripped).
    assert!(html.contains(">abcdefgh<"), "short tree hash: {html}");
}

#[dialog_common::test]
async fn it_renders_a_byte_array_tree_as_a_base58_badge() {
    // The real wire `tree` is a TreeReference — a Blake3 hash serialized as a
    // byte SEQUENCE, not a string. The renderer base58-encodes it for the badge.
    // (Regression: a String-typed mirror made the whole response fail to decode
    // with "invalid type: sequence, expected a string".)
    let resp = response(serde_json::json!({
        "revision_after": { "tree": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9] },
        "matches_before": [],
        "matches_after": [],
    }));
    let html = render_result(None, Some(&resp));
    assert!(
        html.contains("wa-badge"),
        "byte-array tree still renders a badge"
    );
    // base58 of [0,1,2,3,4,5,6,7,8,9] starts with leading-zero '1's then chars.
    assert!(
        html.contains("title=\"#"),
        "badge title is the #base58 form: {html}",
    );
}

/// A block of `label` holding `rows`.
fn block(label: &str, rows: &[&str]) -> serde_json::Value {
    let rows: Vec<_> = rows
        .iter()
        .map(|text| serde_json::json!({ "text": text }))
        .collect();
    serde_json::json!({ "label": label, "results": rows })
}

#[dialog_common::test]
async fn it_shows_a_row_as_notation_as_a_tree_and_in_a_table() {
    let card = block(
        "person/card",
        &[r#"(id:alice :person/card {:name "Alice" :email "a@b" :knows [id:bob 3]})"#],
    );
    let resp = response(serde_json::json!({
        "matches_before": [card.clone()],
        "matches_after": [card],
    }));
    let html = render_result(None, Some(&resp));
    // The tabbed result panel is present (before == after, single view).
    assert!(html.contains("evaluate-tabs"), "{html}");
    let (listed, rest) = html.split_once("name=\"tree\"").expect("a tree");
    let (tree, table) = rest.split_once("name=\"table\"").expect("a table");
    assert!(
        listed.contains(r#"(id:alice :person/card {:name "Alice" :email "a@b""#),
        "the row as it came: {listed}"
    );
    // An entity is told from a text, whatever the text holds.
    assert!(tree.contains("tonk-cm-entity\">id:alice<"), "{tree}");
    assert!(tree.contains("tonk-cm-string\">a@b<"), "{tree}");
    assert!(tree.contains("tonk-cm-entity\">id:bob<"), "{tree}");
    assert!(tree.contains("tonk-cm-number\">3<"), "{tree}");
    for column in ["<th>name</th>", "<th>email</th>", "<th>knows</th>"] {
        assert!(table.contains(column), "{column}: {table}");
    }
}

#[dialog_common::test]
async fn it_renders_a_comparison_when_the_commit_changed_results() {
    let resp = response(serde_json::json!({
        "revision_before": { "tree": "#before00" },
        "revision_after": { "tree": "#after000" },
        "matches_before": [],
        "matches_after": [block("person/name", &["(id:bob :person/name \"Bob\")"])],
    }));
    let html = render_result(None, Some(&resp));
    assert!(
        html.contains("wa-comparison"),
        "changed results → comparison: {html}"
    );
    assert!(html.contains("evaluate-side-before"));
    assert!(html.contains("evaluate-side-after"));
}

/// A view saved that another keeps out of force is said beside the result:
/// nothing else on the page would tell why it does not change.
#[dialog_common::test]
async fn it_says_a_warning_beside_the_result() {
    let resp = response(serde_json::json!({
        "revision_after": { "tree": "#after000" },
        "diagnostics": [{
            "message": "not in force; write (uninstall rule:x)",
            "range": { "start": { "line": 4, "character": 0 }, "end": { "line": 4, "character": 9 } },
        }],
    }));
    let html = render_result(None, Some(&resp));
    assert!(html.contains("variant=\"warning\""), "{html}");
    assert!(
        html.contains("line 5: not in force; write (uninstall rule:x)"),
        "{html}"
    );
}

#[dialog_common::test]
async fn it_shows_the_other_answers_when_one_form_has_none() {
    let failed = serde_json::json!({ "label": "a/b", "error": "unreachable" });
    let both = [
        block("person/name", &["(id:bob :person/name \"Bob\")"]),
        failed,
    ];
    let resp = response(serde_json::json!({ "matches_before": both, "matches_after": both }));
    let html = render_result(None, Some(&resp));
    assert!(
        html.contains("Bob") && html.contains("unreachable"),
        "{html}"
    );
}
