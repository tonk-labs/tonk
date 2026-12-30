//! Answers as text, and rows put together by entity.

use dialog_notation::phase::Claim;
use dialog_notation::{Syntax, parse};
use serde_json::json;

use super::*;
use crate::output::{Commits, EvaluateResponse, render};
use crate::shape::{NewField, Shape, declare, find};
use tonk_worker_api::Row;

fn block(label: &str, rows: &[&str]) -> Match {
    let row = |row: &&str| Row {
        text: row.to_string(),
        relation: None,
        transient: false,
        sends: Vec::new(),
    };
    Match {
        form: 0,
        label: label.into(),
        results: rows.iter().map(row).collect(),
        error: None,
    }
}

fn answer(blocks: Vec<Match>) -> EvaluateResponse {
    EvaluateResponse {
        revision_before: None,
        revision_after: None,
        matches_before: Vec::new(),
        matches_after: blocks,
        commits: Commits {
            claims: 1,
            entities: ["todo:1".to_string()].into(),
        },
        diagnostics: Vec::new(),
    }
}

/// Of a title, a count and any number of tags.
fn todo() -> Shape {
    let field = |name: &str, kind: &str, many| NewField {
        name: name.into(),
        kind: kind.into(),
        many,
    };
    let fields = [
        field("title", "text", false),
        field("count", "integer", false),
        field("tag", "text", true),
    ];
    let text = declare("todo", None, &fields).unwrap();
    let forms: Vec<Syntax> = parse(&text).unwrap();
    let claims: Vec<Claim> = forms
        .iter()
        .filter_map(|form| match form {
            Syntax::Said(form, _) => Claim::read(form).ok(),
            form => Claim::read(form).ok(),
        })
        .collect();
    find(&claims, &[], "todo").unwrap().unwrap()
}

/// All that isn't a row is a comment, so a reader of notation takes the
/// whole, whatever an error says.
#[dialog_common::test]
fn it_prints_an_answer_as_notation() {
    let mut failed = block("todo/tag", &[]);
    failed.error = Some("no block\n(retract (todo:1 :todo/title _))".into());
    let answer = answer(vec![
        block("todo/title", &["(todo:1 :todo/title \"Milk\")"]),
        failed,
    ]);
    let text = render(&answer, Format::Notation, false).unwrap();
    assert_eq!(
        text,
        "; revision-before none
; revision-after none
; claims 1
; entity todo:1
(todo:1 :todo/title \"Milk\")
; not answered, todo/tag: no block
; (retract (todo:1 :todo/title _))
"
    );
    assert_eq!(parse(&text).unwrap().len(), 1);
    let quiet = render(&answer, Format::Notation, true).unwrap();
    assert_eq!(parse(&quiet).unwrap().len(), 0);
}

#[dialog_common::test]
fn it_prints_an_answer_as_the_worker_does() {
    let answer = answer(vec![block(
        "todo/title",
        &["(todo:1 :todo/title \"Milk\")"],
    )]);
    let text = render(&answer, Format::Json, false).unwrap();
    let read: EvaluateResponse = serde_json::from_str(&text).unwrap();
    assert_eq!(read, answer);
    let quiet = render(&answer, Format::Json, true).unwrap();
    let quiet: serde_json::Value = serde_json::from_str(&quiet).unwrap();
    assert_eq!(quiet["commits"]["claims"], 1);
    assert_eq!(quiet.get("matches_after"), None);
}

#[dialog_common::test]
fn it_puts_the_rows_of_an_entity_together() {
    let shape = todo();
    let blocks = [
        block(
            "todo",
            &[
                "(todo:1 :tonk/todo {:count 2 :title \"Milk\"})",
                "(todo:2 :tonk/todo {:count -9007199254740993 :title \"a\\\"b\"})",
            ],
        ),
        block(
            "todo/tag",
            &[
                "(todo:1 :todo/tag \"shop\")",
                "(todo:1 :todo/tag \"soon\")",
                "(todo:3 :todo/tag \"late\")",
            ],
        ),
    ];
    let found = instances(&shape, &blocks).unwrap();
    let text = render_instances(&found, Format::Json, "todo").unwrap();
    let text: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        text,
        json!([
            { "this": "todo:1", "title": "Milk", "count": 2, "tag": ["shop", "soon"] },
            { "this": "todo:2", "title": "a\"b", "count": -9007199254740993i64, "tag": [] },
        ])
    );
    let text = render_instances(&found, Format::Notation, "todo").unwrap();
    assert!(text.ends_with("; 2 todo instances\n"), "{text}");
    assert_eq!(parse(&text).unwrap().len(), 4);
}

/// A question that failed has no answer; it isn't an answer of nothing.
#[dialog_common::test]
fn it_says_a_question_failed() {
    let mut failed = block("todo/tag", &[]);
    failed.error = Some("no block".into());
    let blocks = [block("todo", &[]), failed];
    let error = instances(&todo(), &blocks).unwrap_err();
    assert_eq!(error.to_string(), "no block");
}

#[dialog_common::test]
fn it_writes_each_kind_of_value_as_json() {
    let row = "(a:1 :x/y {:who person:1 :state :done :at 1.5 :big 340282366920938463463374607431768211455 \
               :list [1 true] :of {\"k\" \"v\"}})";
    let mut shape = todo();
    shape.fields.clear();
    let found = instances(&shape, &[block("x/y", &[row])]).unwrap();
    assert_eq!(
        serde_json::Value::Object(found[0].fields.clone()),
        json!({
            "who": "person:1", "state": ":done", "at": 1.5,
            "big": "340282366920938463463374607431768211455",
            "list": [1, true], "of": { "k": "v" },
        })
    );
}
