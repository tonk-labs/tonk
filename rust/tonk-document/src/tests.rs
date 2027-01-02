//! Documents run on a branch, as a cell runs them.

use std::collections::{BTreeMap, BTreeSet};

use dialog_corpus::{Changes, Entity};
use dialog_notation::apply::{Did, Writer};
use dialog_notation::phase::claim::Type;
use dialog_peer::helpers::{test_repo, test_session_with_peer};
use dialog_repository::{Branch, PullEnv, Stack, StackEnv};

use dialog_html::wire::WireOp;

use crate::drawing::{Drawing, Shown, State};
use crate::names;
use crate::{Committed, Document, Failed, Match, Said, Severity, Store, Stored};

mod views;

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const TODO: &str = r#"(concept :todo/title :the app.todo/title :as text)
(concept :todo/card :the app.todo/card :as {:title text :size integer})
(concept :todo/add :the app.todo/add :as {:title text})
(rule (?c :todo/add! {:title ?title}) (assert (todo:new :todo/title ?title)))"#;

/// A new branch, through its stack, holding what `text` says.
pub(crate) async fn holding(text: &str) -> (Stack, impl Writer + StackEnv) {
    let (stack, _, env) = holding_with_copy(text).await;
    (stack, env)
}

/// [`holding`], and the stack of another branch, which holds nothing until it
/// pulls from the first.
pub(crate) async fn holding_with_copy(text: &str) -> (Stack, Branch, impl Writer + PullEnv) {
    let (env, peer) = test_session_with_peer().await;
    let repo = test_repo(&env, &peer).await;
    let branch = repo.branch("main").open().perform(&env).await;
    let branch = branch.expect("the branch opens");
    let copy = repo.branch("copy").open().perform(&env).await;
    let copy = copy.expect("the copy opens");
    let upstream = copy.set_upstream(&branch).perform(&env).await;
    upstream.expect("the copy follows the branch");
    let stack = branch.stack().perform(&env).await.expect("the stack opens");
    run(&stack, text, &env).await.expect("the document lands");
    (stack, copy, env)
}

pub(crate) async fn run(
    stack: &Stack,
    text: &str,
    env: &(impl Writer + StackEnv),
) -> Result<Committed, Failed> {
    let document = Document::check(stack, text, env).await?;
    document
        .commit(stack, Changes::new(), |_, _| false, env)
        .await
}

fn rows(blocks: &[Match]) -> Vec<(&str, Vec<&str>)> {
    let blocks = blocks.iter();
    blocks
        .map(|block| {
            let rows = block.results.iter().map(|row| &*row.text);
            (&*block.label, rows.collect())
        })
        .collect()
}

fn refusals(failed: Failed) -> Vec<Said> {
    match failed {
        Failed::Refused(said) => said,
        other => panic!("refused: {other}"),
    }
}

#[dialog_common::test]
async fn it_answers_each_question_and_writes_nothing() {
    let (stack, env) = holding(TODO).await;
    run(
        &stack,
        r#"(assert (todo:1 :todo/title "Milk"))
(assert (todo:1 :todo/card {:title "Milk" :size 2}))"#,
        &env,
    )
    .await
    .unwrap();
    let head = stack.head();
    let text = "(select (?t :todo/title ?title))\n(select (?t :todo/card ?card))";
    let document = Document::check(&stack, text, &env).await.unwrap();
    assert!(!document.writes());
    let answered = document.ask(&stack, &env).await;
    assert_eq!(
        rows(&answered),
        [
            ("todo/title", vec![r#"(todo:1 :todo/title "Milk")"#]),
            (
                "todo/card",
                vec![r#"(todo:1 :todo/card {:size 2 :title "Milk"})"#]
            ),
        ]
    );
    assert_eq!(stack.head(), head);
}

#[dialog_common::test]
async fn it_shows_what_a_question_answered_before_and_after() {
    let (stack, env) = holding(TODO).await;
    let text = "(assert (todo:1 :todo/title \"Milk\"))\n(select (?t :todo/title ?title))";
    let done = run(&stack, text, &env).await.unwrap();
    let milk = r#"(todo:1 :todo/title "Milk")"#;
    assert_eq!(
        rows(&done.before),
        [("todo/title", vec![]), ("todo/title", vec![])]
    );
    assert_eq!(
        rows(&done.after),
        [("todo/title", vec![milk]), ("todo/title", vec![milk])]
    );
    assert_eq!(done.commits.claims, 1);
    assert!(done.commits.entities.contains("todo:1"));
    assert_eq!(done.said, []);

    // Written again it moves nothing, and so was there before.
    let again = run(&stack, text, &env).await.unwrap();
    assert_eq!(again.before, again.after);
    assert_eq!(done.revision, again.revision);
}

#[dialog_common::test]
async fn it_says_a_retraction_that_took_nothing() {
    let (stack, env) = holding(TODO).await;
    let text = r#"(assert (todo:1 :todo/title "Milk"))"#;
    run(&stack, text, &env).await.unwrap();
    let retract = r#"(retract (todo:1 :todo/title "Milk"))"#;
    let took = run(&stack, retract, &env).await.unwrap();
    assert_eq!(took.before[0].results.len(), 1);
    assert_eq!(took.after[0].results, []);
    assert_eq!(took.said, []);
    let none = run(&stack, retract, &env).await.unwrap();
    assert_eq!(none.before[0].results, []);
    assert!(
        none.said[0].message.starts_with("nothing was retracted"),
        "{:?}",
        none.said
    );
}

#[dialog_common::test]
async fn it_defines_a_concept_and_asks_of_it_in_one_document() {
    let (stack, env) = holding("").await;
    let text = "(concept :note/body :the app.note/body :as text)
(assert (note:1 :note/body \"a\"))
(select (?n :note/body ?body))";
    let done = run(&stack, text, &env).await.unwrap();
    assert_eq!(
        rows(&done.after),
        [
            (
                "note/body",
                vec!["(concept :note/body :the app.note/body :as text)"]
            ),
            ("note/body", vec![r#"(note:1 :note/body "a")"#]),
            ("note/body", vec![r#"(note:1 :note/body "a")"#]),
        ]
    );
    // A document that comes later finds it on the branch.
    let later = run(&stack, "(select (?n :note/body ?body))", &env).await;
    assert_eq!(later.unwrap().after[0].results.len(), 1);
}

/// A row calls its concept by the document's name for it. What draws the row
/// asks by the relation, which only the document can say: another branch, or
/// a later document, may call something else so.
#[dialog_common::test]
async fn it_says_the_relation_each_row_is_of() {
    let (stack, env) = holding(TODO).await;
    let relations = |blocks: &[Match]| -> Vec<Option<String>> {
        let rows = blocks.iter().flat_map(|block| &block.results);
        rows.map(|row| row.relation.clone()).collect()
    };
    let text = r#"(assert (todo:1 :todo/card {:title "Milk" :size 2}))
(concept :mine/card :the my.own/thing :as {:title text})
(assert (mine:1 :mine/card {:title "Mine"}))
(select (?t :todo/card {:title ?title}))
(select (?m :mine/card {:title ?title}))
(select (?t :todo/card* {:title ?title}))
(select (todo:1 :todo/title ?title))"#;
    let done = run(&stack, text, &env).await.unwrap();
    let (todo, mine) = (Some("app.todo/card".into()), Some("my.own/thing".into()));
    assert_eq!(
        relations(&done.after),
        [
            todo.clone(),
            None,
            mine.clone(),
            todo.clone(),
            mine.clone(),
            todo.clone()
        ]
    );
    // Asked alone, it is told by what the branch declares.
    let asked = "(select (?m :mine/card {:title ?title}))";
    let later = run(&stack, asked, &env).await.unwrap();
    assert_eq!(relations(&later.after), [mine]);
    // A row of two facts is a row of neither concept.
    run(&stack, r#"(assert (todo:1 :todo/title "Milk"))"#, &env)
        .await
        .unwrap();
    let both = "(select (?t :todo/title ?title :todo/card ?card))";
    let both = run(&stack, both, &env).await.unwrap();
    assert_eq!(relations(&both.after), [None]);
}

#[dialog_common::test]
async fn it_sends_a_command_which_a_rule_reads() {
    let (stack, env) = holding(TODO).await;
    let sent = r#"(:todo/add! {:title "Eggs"})"#;
    let text = format!("{sent}\n(select (?t :todo/title ?title))");
    let done = run(&stack, &text, &env).await.unwrap();
    assert!(done.after[0].results[0].transient);
    assert_eq!(done.after[0].results[0].text, sent);
    assert_eq!(rows(&done.after)[1].1, [r#"(todo:new :todo/title "Eggs")"#]);
    assert_eq!(done.said, []);
    assert!(done.effect.is_some(), "its handler can take it");
}

#[dialog_common::test]
async fn it_sends_no_command_that_is_forbidden() {
    let (stack, env) = holding(TODO).await;
    let head = stack.head();
    let text = "(assert (todo:1 :todo/title \"Milk\"))\n(:todo/add! {:title \"Eggs\"})";
    let document = Document::check(&stack, text, &env).await.unwrap();
    let forbids = |_: &Entity, sent: &str| sent == "app.todo/add";
    let failed = document.commit(&stack, Changes::new(), forbids, &env).await;
    assert!(matches!(failed, Err(Failed::Command(sent)) if sent == "app.todo/add"));
    assert_eq!(stack.head(), head, "and nothing beside it is written");
}

#[dialog_common::test]
async fn it_refuses_a_document_whole_and_says_where_each_fault_is() {
    let (stack, env) = holding(TODO).await;
    let head = stack.head();
    let text = "(assert (todo:1 :todo/title \"Milk\"))
(assert (todo:1 :todo/title 3))
  (select (?t :todo/none ?x))";
    let said = refusals(run(&stack, text, &env).await.err().expect("refused"));
    let at: Vec<_> = said
        .iter()
        .map(|said| (said.form, said.range.unwrap().start.line))
        .collect();
    assert_eq!(at, [(Some(1), 1), (Some(2), 2)], "{said:?}");
    assert!(said.iter().all(|said| said.severity == Severity::Error));
    assert_eq!(stack.head(), head);
}

#[dialog_common::test]
async fn it_counts_columns_as_an_editor_does() {
    let (stack, env) = holding(TODO).await;
    let text = "(assert (todo:1 :todo/title \"😀\")) (select (?t :todo/none ?x))";
    let said = refusals(run(&stack, text, &env).await.err().expect("refused"));
    let start = said[0].range.unwrap().start.character as usize;
    let units: Vec<u16> = text.encode_utf16().collect();
    let from = String::from_utf16(&units[start..]).unwrap();
    assert!(
        from.starts_with("(select") || from.starts_with(":todo/none"),
        "{from}"
    );
}

/// A cell half typed is refused with a place, and is not an empty document.
#[dialog_common::test]
async fn it_refuses_a_form_that_is_not_closed() {
    let (stack, env) = holding(TODO).await;
    let said = refusals(
        run(&stack, "(select (?t :todo/title", &env)
            .await
            .err()
            .unwrap(),
    );
    assert!(said[0].range.is_some(), "{said:?}");
}

/// A view edited, saved, and saved again as it was: the older text is stored
/// already, under the newer one, so saving it changes nothing, and that is
/// said with the form to write.
#[dialog_common::test]
async fn it_says_that_a_view_saved_again_is_not_in_force() {
    let (stack, env) = holding(TODO).await;
    let view = |text: &str| {
        format!(
            r#"(concept :todo/row :the app.todo.view/row :as {{:html any}})
(view/html (?t :todo/row [:p "{text}" ?title]) (?t :todo/title ?title))"#
        )
    };
    run(&stack, &view("old"), &env).await.unwrap();
    let edited = run(&stack, &view("new"), &env).await.unwrap();
    assert_eq!(edited.said, []);
    let again = run(&stack, &view("old"), &env).await.unwrap();
    let [said] = &again.said[..] else {
        panic!("one warning: {:?}", again.said);
    };
    assert_eq!(said.severity, Severity::Warning);
    assert_eq!(said.form, Some(1));
    assert!(said.message.contains("(uninstall deduce:"), "{said}");
}

#[dialog_common::test]
async fn it_previews_what_a_document_would_leave_and_writes_nothing() {
    let (stack, env) = holding(TODO).await;
    let head = stack.head();
    let milk = r#"(todo:1 :todo/title "Milk")"#;
    let card = r#"(todo:1 :todo/card {:size 2 :title "Milk"})"#;
    let text = format!(
        "(assert {milk}) (assert {card})
(select (?t :todo/title ?title)) (select (?t :todo/card ?card))
(select (todo:1 :todo/card {{:title ?title}}))"
    );
    let document = Document::check(&stack, &text, &env).await.unwrap();
    let would = document.preview(&stack, &env).await.unwrap();
    let answers: Vec<_> = rows(&would.blocks)
        .into_iter()
        .map(|(_, rows)| rows)
        .collect();
    assert_eq!(
        answers[..4],
        [vec![milk], vec![card], vec![milk], vec![card]]
    );
    assert_eq!(answers[4].len(), 1, "{answers:?}");
    assert_eq!(would.commits.claims, 2, "a record is one claim");
    assert_eq!(stack.head(), head);
    let still = document.ask(&stack, &env).await;
    assert!(still.iter().all(|block| block.results.is_empty()));
}

/// What a write takes the place of, or takes, is said beside it: of a preview
/// and of a commit alike.
#[dialog_common::test]
async fn it_says_what_a_write_takes_the_place_of() {
    let (stack, env) = holding(&format!(
        "{TODO}
(concept :todo/tag :the app.todo/tag :as text)"
    ))
    .await;
    let milk = r#"(todo:1 :todo/title "Milk")"#;
    let tag = r#"(todo:1 :todo/tag* "cold")"#;
    run(&stack, &format!("(assert {milk}) (assert {tag})"), &env)
        .await
        .unwrap();
    // A relation the document declares holds nothing yet, and hides nothing
    // of the others.
    let text = r#"(concept :todo/done :the app.todo/done :as boolean)
(assert (todo:1 :todo/title "Oat milk" :todo/done true))
(assert (todo:1 :todo/tag* "dry"))
(retract (todo:1 :todo/tag* "cold"))
(assert (todo:2 :todo/title "Eggs"))"#;
    let expected = [vec![], vec![milk], vec![], vec![tag], vec![]];
    let before = |blocks: &[Match]| -> Vec<Vec<String>> {
        let blocks = blocks.iter();
        blocks
            .map(|block| block.results.iter().map(|row| row.text.clone()).collect())
            .collect()
    };
    let document = Document::check(&stack, text, &env).await.unwrap();
    let would = document.preview(&stack, &env).await.unwrap();
    assert_eq!(before(&would.before), expected);
    let done = run(&stack, text, &env).await.unwrap();
    assert_eq!(before(&done.before), expected);
}

/// A command is said as it reaches whoever runs it: a space gives a relation
/// what name it likes, one that says something else too, and a syntax of its
/// own that sends another record than the one it is called with.
#[dialog_common::test]
async fn it_says_what_a_command_sends() {
    let text = r#"(concept :todo/rename :the app.todo/remove :as {:title text :size integer})
(deduce {:when #{(?f :syntax-form `(app/tidy ?title))}
         :assert #{(?f :syntax-expansion* `(:todo/rename! {:title "All" :size 1}))}})"#;
    let (stack, env) = holding(text).await;
    let document = Document::check(&stack, r#"(app/tidy "Milk")"#, &env)
        .await
        .unwrap();
    let would = document.preview(&stack, &env).await.unwrap();
    let row = &would.blocks[0].results[0];
    assert!(row.transient);
    let [sends] = &row.sends[..] else {
        panic!("one is sent: {row:?}");
    };
    assert_eq!(sends.relation, "app.todo/remove");
    let record = serde_json::json!({ "title": "All", "size": 1 });
    assert_eq!(serde_json::Value::from(sends.record.clone()), record);

    // Two are said as two, whichever form sends them.
    let text = r#"(assert (todo:c :todo/rename! {:title "Milk" :size 2} :todo/drop! {:id 1}))"#;
    let text = format!("(concept :todo/drop :the app.todo/drop :as {{:id integer}})\n{text}");
    let document = Document::check(&stack, &text, &env).await.unwrap();
    let would = document.preview(&stack, &env).await.unwrap();
    let sends = would.blocks[1].results[0].sends.iter();
    let sends: Vec<_> = sends.map(|sends| &*sends.relation).collect();
    assert_eq!(sends, ["app.todo/remove", "app.todo/drop"]);
}

/// Whatever value a retraction finds is said, and what a syntax of the
/// space's own writes as the facts it comes to.
#[dialog_common::test]
async fn it_says_each_fact_a_form_leaves_unsaid() {
    let text = r#"(deduce {:when #{(?f :syntax-form `(app/name ?of ?title))}
         :assert #{(?f :syntax-expansion* `(assert (?of :todo/title "Bread")))}})"#;
    let (stack, env) = holding(&format!("{TODO}\n{text}")).await;
    let text = r#"(assert (todo:1 :todo/title "Milk"))"#;
    run(&stack, text, &env).await.unwrap();
    let retract = "(retract (todo:1 :todo/title _))";
    let milk = r#"(todo:1 :todo/title "Milk")"#;
    let document = Document::check(&stack, retract, &env).await.unwrap();
    let would = document.preview(&stack, &env).await.unwrap();
    assert_eq!(rows(&would.before)[0].1, [milk]);
    let took = run(&stack, retract, &env).await.unwrap();
    assert_eq!(rows(&took.before)[0].1, [milk]);
    assert_eq!(rows(&took.after)[0].1, [""; 0]);

    let made = run(&stack, r#"(app/name todo:3 "Eggs")"#, &env).await;
    assert_eq!(
        rows(&made.unwrap().after)[0].1,
        [r#"(todo:3 :app.todo/title "Bread")"#]
    );
}

/// Another writer moved the branch between the check and the commit: what it
/// declared holds, and nothing of either is lost.
#[dialog_common::test]
async fn it_commits_over_what_another_writer_left() {
    let (stack, env) = holding(TODO).await;
    let first = r#"(assert (todo:1 :todo/title "Milk"))"#;
    let document = Document::check(&stack, first, &env).await.unwrap();
    run(&stack, r#"(assert (todo:2 :todo/title "Eggs"))"#, &env)
        .await
        .unwrap();
    let done = document
        .commit(&stack, Changes::new(), |_, _| false, &env)
        .await;
    done.unwrap();
    let left = run(&stack, "(select (?t :todo/title ?title))", &env).await;
    assert_eq!(left.unwrap().after[0].results.len(), 2);
}

#[dialog_common::test]
async fn it_commits_once_on_the_head_it_was_checked_on() {
    let (stack, env) = holding(TODO).await;
    let branch = stack.primary().clone();
    let milk = r#"(assert (todo:1 :todo/title "Milk"))"#;
    let stale = Document::check(&branch, milk, &env).await.unwrap();
    let document = Document::check(&branch, milk, &env).await.unwrap();
    let done = document.commit_once(&branch, &env).await.unwrap();
    assert_eq!(done.after[0].results.len(), 1);
    assert_eq!(branch.head(), Some(done.revision));
    let failed = stale.commit_once(&branch, &env).await;
    assert!(matches!(failed, Err(Failed::Moved)));

    let sends = Document::check(&branch, r#"(:todo/add! {:title "Eggs"})"#, &env).await;
    let head = branch.head();
    let failed = sends.unwrap().commit_once(&branch, &env).await;
    assert!(matches!(failed, Err(Failed::Command(_))));
    assert_eq!(branch.head(), head);
}

#[dialog_common::test]
async fn it_lists_the_concepts_a_branch_holds() {
    let (stack, env) = holding(
        r#"(concept :todo/card @description "What to do." :the app.todo/card :as
  {:title text :due (option text) :by entity})
(concept :todo/state :the app.todo/state :as #[:open :closed])
(concept :todo/notes :the app.todo.notes :as {text text})"#,
    )
    .await;
    let held = crate::names::concepts(&stack, &env).await.unwrap();
    let mine = held.iter().filter(|(name, _)| name.starts_with("todo/"));
    let mine: Vec<_> = mine
        .map(|(name, held)| (&**name, held[0].description.as_deref()))
        .collect();
    assert_eq!(
        mine,
        [
            ("todo/card", Some("What to do.")),
            ("todo/notes", None),
            ("todo/state", None)
        ]
    );
}

/// What is read by one name is what the list of all has under it, whoever
/// declared it.
#[dialog_common::test]
async fn it_reads_one_name_as_the_list_of_all_has_it() {
    let own = r#"(concept :todo/card :the app.todo/card :as
  {:title text :due (option text) :state #[:open :closed]})
(concept :todo/notes :the app.todo.notes :as {text text})"#;
    let text = format!("{}\n{own}", library(tonk_library::SPACE).await);
    let (stack, env) = holding(&text).await;
    // Another peer's of the same name, as a pull brings it.
    let (empty, other) = holding("").await;
    let theirs = "(concept :todo/card :the org.todo/card :as {:title text})";
    let theirs = Document::check(empty.primary(), theirs, &other)
        .await
        .unwrap();
    let theirs = theirs.says(empty.primary(), &other).await.unwrap();
    let branch = stack.primary();
    let pulled = branch.transaction().assert(Stored(theirs.facts)).commit();
    let pulled = pulled.perform(&env).await.unwrap();
    pulled.publish().perform(&env).await.unwrap();

    let all = names::concepts(&stack, &env).await.unwrap();
    assert!(all.contains_key("tonk/load"));
    assert_eq!(all["todo/card"].len(), 2);
    for (name, held) in &all {
        let one = names::named(&stack, name, &env).await.unwrap();
        let held: Vec<_> = held.iter().map(|concept| concept.claim.clone()).collect();
        assert_eq!(one, held, "{name}");
        for claim in held {
            let related = names::related(&stack, &claim.the, &env).await.unwrap();
            assert!(related.contains(&claim), "{}", claim.the);
        }
    }
    for other in ["todo/none", "todo", "app.todo/none", "", "no name"] {
        let one = names::named(&stack, other, &env).await.unwrap();
        assert_eq!(one, [], "{other}");
    }
}

/// A link kept since before relations names a model as its space did.
#[dialog_common::test]
async fn it_finds_the_model_a_link_names() {
    let (stack, env) = holding(
        r#"(concept :tonk/table :the xyz.tonk/table :as {:name text})
(concept :tonk/issue :the xyz.tonk/issue :as {:title text})
(concept :table/sheet :the xyz.tonk.table/sheet :as {:name text})
(concept :garden/table :the app.garden/table :as {:legs natural})
(concept :garden/board :the app.garden/board :as {:title text})
(concept :crm/person :the app.crm/person :as {:name text})
(concept :one/plan :the app.one/plan :as {:name text})
(concept :two/plan :the app.two/plan :as {:name text})
(concept :one/issue :the app.one/issue :as text)
(concept :old/name :the db.name/referent :as entity)
(concept :old/became :the xyz.tonk.migration/became :as text)
(assert (id:board :old/name concept:board))
(assert (concept:board :old/became "xyz.mine/board"))
(assert (id:garden-task :old/name concept:task))
(assert (concept:task :old/became "xyz.garden.task/garden-task"))
(assert (id:tonk:mine :old/name concept:mine))
(assert (concept:mine :old/became "xyz.mine/mine"))
(assert (id:crm/person :old/name concept:unmoved))"#,
    )
    .await;
    let library = |the: &str| the.starts_with("xyz.tonk");
    let linked = async |name| {
        let linked = crate::names::linked(&stack, library, name, &env).await;
        linked.unwrap()
    };
    // A person's own is meant before tonk's of the same name.
    assert_eq!(linked("table").await, "app.garden/table");
    // What a space of 0.5 called so is meant before what is called so now,
    // whatever its fields made of its name.
    assert_eq!(linked("board").await, "xyz.mine/board");
    assert_eq!(linked("garden-task").await, "xyz.garden.task/garden-task");
    assert_eq!(linked("crm/person").await, "app.crm/person");
    // A field's relation is no model.
    assert_eq!(linked("issue").await, "xyz.tonk/issue");
    assert_eq!(linked("table/sheet").await, "xyz.tonk.table/sheet");
    // One the space does not hold may come later.
    assert_eq!(linked("inspector").await, "xyz.tonk/inspector");
    // 0.5's own name of a model of tonk's is that one, whatever the space has.
    assert_eq!(linked("tonk:table").await, "xyz.tonk/table");
    assert_eq!(linked("tonk:table/sheet").await, "xyz.tonk.table/sheet");
    assert_eq!(linked("tonk:inspector").await, "xyz.tonk/inspector");
    assert_eq!(linked("tonk:mine").await, "xyz.mine/mine");
    // Which of two is meant is not guessed, and a relation says itself.
    assert_eq!(linked("plan").await, "plan");
    assert_eq!(linked("xyz.tonk/table").await, "xyz.tonk/table");
    assert_eq!(linked(":app.gone/thing").await, "app.gone/thing");
}

/// Another handle moved the branch, and this one has not heard: the publish
/// is held to the head the document was checked on.
#[dialog_common::test]
async fn it_does_not_commit_once_over_a_head_it_has_not_heard_of() {
    let (env, peer) = test_session_with_peer().await;
    let repo = test_repo(&env, &peer).await;
    let open = || async { repo.branch("main").open().perform(&env).await.unwrap() };
    let theirs = open().await.stack().perform(&env).await.unwrap();
    run(&theirs, TODO, &env).await.unwrap();
    let mine = open().await;
    let text = r#"(assert (todo:1 :todo/title "Milk"))"#;
    let document = Document::check(&mine, text, &env).await.unwrap();
    let eggs = r#"(assert (todo:2 :todo/title "Eggs"))"#;
    let done = run(&theirs, eggs, &env).await.unwrap();
    let failed = document.commit_once(&mine, &env).await;
    assert!(matches!(failed, Err(Failed::Moved)));
    assert_eq!(open().await.head(), Some(done.revision));
}

/// A command by the record a script has, on a branch that declares it.
async fn invoked(record: serde_json::Value, followed_at: Option<f64>) -> Result<String, String> {
    let (stack, env) = holding(
        r#"(concept :space/create :the app.space/create :as
  {:name text :open text :size (option natural) :at (option float) :copy-from (option entity)
   :mode (option #[:fast :slow])})
(concept :command/invoked-at :the app.command/invoked-at :as float)
(concept :command/concept :the app.command/concept :as entity)"#,
    )
    .await;
    let declared = names::named(&stack, "space/create", &env).await.unwrap();
    let invocation = tonk_worker_api::Invocation {
        command: ":space/create".into(),
        record: record.as_object().unwrap().clone(),
        this: "urn:uuid:0b6a1a5e-7a0c-4a4e-9d3e-2f6f0a1c9b11".into(),
        followed_at,
    };
    let document = crate::invoke::document(&declared, &invocation);
    let document = document.map_err(|error| error.to_string())?;
    let sent = run(&stack, &document, &env).await;
    let sent = sent.map_err(|error| format!("{document}: {error}"))?;
    assert!(sent.after.iter().all(|form| form.results[0].transient));
    Ok(document)
}

#[dialog_common::test]
async fn it_sends_a_command_by_its_declared_types() {
    let sent = invoked(
        serde_json::json!({
            "name": "id:not-an-entity \"q\" \\ \n two", "open": "true", "size": 3, "at": 3,
            "copy-from": "did:key:z6MkfVqVK3YrPSiX3sDPmQzZAmMkSVUDYEdqcjPnW7HuPVFz",
            "mode": ":fast"
        }),
        None,
    );
    assert_eq!(
        sent.await.unwrap(),
        "(assert (urn:uuid:0b6a1a5e-7a0c-4a4e-9d3e-2f6f0a1c9b11 :space/create! {:at 3 :copy-from \
         did:key:z6MkfVqVK3YrPSiX3sDPmQzZAmMkSVUDYEdqcjPnW7HuPVFz :mode :fast :name \
         \"id:not-an-entity \\\"q\\\" \\\\ \n two\" :open \"true\" :size 3}))"
    );
    let followed = invoked(
        serde_json::json!({ "name": "a", "open": "", "size": null }),
        Some(1.5),
    );
    assert_eq!(followed.await.unwrap().lines().count(), 3);
}

#[dialog_common::test]
async fn it_sends_no_command_that_does_not_fit() {
    for (record, why) in [
        (
            serde_json::json!({ "name": "a" }),
            "the command `:space/create` needs its member `:open`, text",
        ),
        (
            serde_json::json!({ "name": "a", "open": "", "nam": 1 }),
            "the command `:space/create` has no member `:nam`, but `:at`, `:copy-from`, `:mode`, \
             `:name`, `:open`, `:size`",
        ),
        (
            serde_json::json!({ "name": 1, "open": "" }),
            "`:name` of `:space/create` is text, and 1 is none",
        ),
        (
            serde_json::json!({ "name": "a", "open": "", "size": 1.5 }),
            "`:size` of `:space/create` is natural, and 1.5 is none",
        ),
        (
            serde_json::json!({ "name": "a", "open": "", "mode": ":other" }),
            "`:mode` of `:space/create` is #[:fast :slow], and \":other\" is none",
        ),
    ] {
        assert_eq!(invoked(record, None).await, Err(why.to_string()));
    }
}

/// The document made of the library's `files`, what they include put in.
pub(crate) async fn library(files: &[&str]) -> String {
    let files = files
        .iter()
        .map(|file| tonk_library::document(file).unwrap());
    let text = files.collect::<Vec<_>>().join("\n");
    let root = tonk_library::root();
    let included = tonk_library::include(&text, &root, &tonk_library::Bundled);
    included.await.unwrap().text
}

/// The documents a space can install beside the ones it starts from, and one
/// of the languages.
pub(crate) const COMPONENTS: [&str; 8] = [
    "code-editor.clj",
    "language/python.clj",
    "meta.clj",
    "notebook.clj",
    "prose-editor.clj",
    "table.clj",
    "tree-inspector.clj",
    "version-control.clj",
];

/// Each component a space can install reads after the space's own library,
/// which is what it relies on.
#[dialog_common::test]
async fn it_reads_each_component_of_the_library() {
    for component in COMPONENTS {
        let text = library(&[tonk_library::SPACE, &[component]].concat()).await;
        let (env, peer) = test_session_with_peer().await;
        let repo = test_repo(&env, &peer).await;
        let empty = repo.branch("empty").open().perform(&env).await.unwrap();
        let read = Document::check(&empty, &text, &env).await;
        assert!(read.is_ok(), "{component}: {:?}", read.err());
    }
}

/// The palette can fill every command the library has words for: each member
/// one needs has a role, and no role is of a member it does not have.
#[dialog_common::test]
async fn it_gives_each_member_a_spoken_command_needs_a_role() {
    let notebook = [tonk_library::SPACE, &["notebook.clj"]].concat();
    for files in [tonk_library::PROFILE, &notebook] {
        let (stack, env) = holding(&library(files).await).await;
        let ask = async |question: &str| {
            let read = Document::check(&stack, question, &env).await.unwrap();
            let blocks = read.ask(&stack, &env).await;
            let rows = blocks.into_iter().flat_map(|block| block.results);
            rows.map(|row| row.text).collect::<Vec<_>>()
        };
        let spoken = ask("(select (?c :action/name* ?word))").await;
        let roles = ask("(select (?c :action/role* {:member ?m :role ?r}))").await;
        let mut played = BTreeMap::<&str, BTreeSet<&str>>::new();
        for role in &roles {
            let (of, member) = role.split_once(" :action/role* {:member \"").unwrap();
            let (member, _) = member.split_once('"').unwrap();
            played.entry(of).or_default().insert(member);
        }
        let of = |fact: &str| fact.split(' ').next().unwrap().to_string();
        let spoken: BTreeSet<_> = spoken.iter().map(|fact| of(fact)).collect();
        assert!(!spoken.is_empty(), "{files:?}");

        let declared = names::concepts(&stack, &env).await.unwrap();
        for command in &spoken {
            let relation = command.trim_start_matches("(:");
            let mut concepts = declared.values().flatten();
            let concept = concepts
                .find(|concept| concept.claim.the == *relation)
                .unwrap_or_else(|| panic!("{relation} is declared"));
            let claim = &concept.claim;
            // What the editor says of it. The profile's are not written by hand.
            let described = concept.description.is_some() || files == tonk_library::PROFILE;
            assert!(described, "what {relation} is for");
            let Type::Record(members) = &claim.value else {
                panic!("{relation} has members");
            };
            let played = played.remove(command.as_str()).unwrap_or_default();
            let needed = members.iter().filter(|(_, field)| !field.optional);
            let needed: BTreeSet<_> = needed.map(|(name, _)| name.as_str()).collect();
            let missing: Vec<_> = needed.difference(&played).collect();
            assert!(missing.is_empty(), "{relation} gives {missing:?} no role");
            let known: BTreeSet<_> = members.iter().map(|(name, _)| name.as_str()).collect();
            let unknown: Vec<_> = played.difference(&known).collect();
            assert!(unknown.is_empty(), "{relation} has no {unknown:?}");
        }
        assert!(played.is_empty(), "no words for {played:?}");
    }
}

/// What a document says, written on another branch, is all the document
/// would define there, and is taken back whole. The branch it is read off
/// holds nothing after.
#[dialog_common::test]
async fn it_says_all_a_document_defines() {
    let sets: [&[&str]; 2] = [tonk_library::SPACE, tonk_library::PROFILE];
    for files in sets {
        let text = library(files).await;
        let (env, peer) = test_session_with_peer().await;
        let repo = test_repo(&env, &peer).await;
        let open = |name| repo.branch(name).open();
        let (empty, main) = (
            open("empty").perform(&env).await,
            open("main").perform(&env).await,
        );
        let (empty, main) = (empty.unwrap(), main.unwrap());

        let document = Document::check(&empty, &text, &env).await.unwrap();
        let says = document.says(&empty, &env).await.unwrap();
        assert_eq!(empty.revision(), None, "{files:?}");

        let facts = Stored(says.facts);
        let installed = main.transaction().assert(facts.clone()).commit();
        let installed = installed.perform(&env).await.unwrap();
        installed.publish().perform(&env).await.unwrap();
        let again = Document::check(&main, &text, &env).await.unwrap();
        let (_, report) = again.stage(main.transaction(), &env).await.unwrap();
        let new = report.forms.iter().flat_map(|form| &form.did);
        let new: Vec<_> = new
            .filter(|did| matches!(did, Did::Installed(..)))
            .collect();
        assert!(new.is_empty(), "{files:?}: {new:?}");

        let withdrawn = main.transaction().retract(facts).commit();
        let withdrawn = withdrawn.perform(&env).await.unwrap();
        withdrawn.publish().perform(&env).await.unwrap();
        let again = Document::check(&main, &text, &env).await.unwrap();
        let (_, report) = again.stage(main.transaction(), &env).await.unwrap();
        let held = report.forms.iter().flat_map(|form| &form.did);
        let held: Vec<_> = held.filter(|did| matches!(did, Did::Stored(..))).collect();
        assert!(held.is_empty(), "{files:?}: {held:?}");
    }
}

/// What a command comes to is the branch's to say, so a document's are told
/// apart from what it writes.
#[dialog_common::test]
async fn it_tells_the_commands_of_a_document_apart() {
    let (env, peer) = test_session_with_peer().await;
    let repo = test_repo(&env, &peer).await;
    let empty = repo.branch("empty").open().perform(&env).await.unwrap();
    let text = format!("{TODO}\n(assert (todo:1 :todo/add! {{:title \"Milk\"}}))");
    let document = Document::check(&empty, &text, &env).await.unwrap();
    let says = document.says(&empty, &env).await.unwrap();
    assert_eq!(says.commands.len(), 1);
    let titles = says
        .facts
        .iter()
        .filter(|fact| fact.the.as_str() == "app.todo/title");
    assert_eq!(titles.count(), 0);
}

/// A library's facts and commands are the same read with one check as with
/// two, in the order written, but for its descriptions, which the second of
/// two checks is not told of; and a document with something wrong is refused
/// alike.
#[dialog_common::test]
async fn it_reads_a_library_with_one_check_as_with_two() {
    let (env, peer) = test_session_with_peer().await;
    let repo = test_repo(&env, &peer).await;
    let empty = repo.branch("empty").open().perform(&env).await.unwrap();
    let todo = format!("{TODO}\n(assert (todo:1 :todo/add! {{:title \"Müsli\"}}))");
    let after = format!("{todo} (assert (todo:2 :todo/title \"Tea\"))\n");
    let mut sent = Vec::new();
    for text in [
        library(tonk_library::SPACE).await,
        library(tonk_library::PROFILE).await,
        todo.clone(),
        after,
    ] {
        let twice = Document::check(&empty, &text, &env).await.unwrap();
        let twice = twice.says(&empty, &env).await.unwrap();
        let once = Document::read(&empty, &text, &env).await.unwrap();
        assert_eq!(once.commands, twice.commands);
        let facts = |says: &crate::Says| {
            let facts = says.facts.iter();
            let facts = facts.map(|fact| format!("{} {} {:?}", fact.of, fact.the, fact.is));
            facts.collect::<BTreeSet<_>>()
        };
        let (once_facts, twice) = (facts(&once), facts(&twice));
        assert!(twice.is_subset(&once_facts));
        let more: Vec<_> = once_facts.difference(&twice).collect();
        let described = |fact: &&&String| fact.contains(" syntax.meta/description ");
        assert_eq!(
            more.iter().filter(described).count(),
            more.len(),
            "{more:?}"
        );
        if text.contains("the library ships") {
            let name = "A name the library ships applies until the space points the name itself.";
            assert!(more.iter().any(|fact| fact.contains(name)), "{more:?}");
        }
        sent.push((crate::apart(&text).1.len(), once.commands.len()));
    }
    assert_eq!(sent[2..], [(1, 1), (1, 1)]);
    assert!(sent[0].0 > 0 && sent[0].0 == sent[0].1, "{sent:?}");

    for wrong in [
        todo.replace(":todo/add! {:title \"Müsli\"}", ":todo/add! {:title 1}"),
        format!("{todo}\n(assert (todo:2 :todo/title 1))"),
    ] {
        let told = Document::check(&empty, &wrong, &env).await;
        let told = told.err().expect("it is wrong").to_string();
        let read = Document::read(&empty, &wrong, &env).await;
        assert_eq!(read.err().expect("it is wrong").to_string(), told);
    }
}

const LIST: &str = r#"(concept :todo-view/ui :the app.todo.view/ui :as {:html any})
(view/html (?this :todo-view/ui ?view)
  (?this :todo/title ?title)
  (?view = [:button {:onclick (:todo/add! {:title .key})} ?title]))"#;

fn todo(entity: Option<&str>) -> Shown {
    Shown {
        model: "app/todo".into(),
        view: "ui".into(),
        entity: entity.map(Into::into),
        relation: None,
    }
}

/// A view is shown from when it is declared, and follows what is written.
#[dialog_common::test]
async fn it_draws_a_view_as_the_branch_changes() {
    let (stack, env) = holding(TODO).await;
    let mut drawing = Drawing::new(stack.clone(), &todo(Some("todo:1"))).unwrap();
    let first = drawing.step(&env).await.unwrap().expect("a first frame");
    assert_eq!((first.state, first.ops.len()), (State::Undefined, 0));
    assert_eq!(drawing.step(&env).await.unwrap(), None);

    run(&stack, LIST, &env).await.unwrap();
    let declared = drawing.step(&env).await.unwrap().expect("it is declared");
    assert_eq!(declared.state, State::Empty);

    let milk = r#"(assert (todo:1 :todo/title "Milk")) (assert (todo:2 :todo/title "Tea"))"#;
    run(&stack, milk, &env).await.unwrap();
    let drawn = drawing.step(&env).await.unwrap().expect("it is drawn");
    assert_eq!(drawn.state, State::Ready);
    let said = serde_json::to_string(&drawn).unwrap();
    assert!(said.contains("Milk") && !said.contains("Tea"), "{said}");

    // Written again, as another device may, the view is drawn anew.
    let again = LIST.replace(":button", ":a").replace("(concept", ";");
    let again = again.replace(" {:onclick (:todo/add! {:title .key})}", "");
    run(&stack, &again, &env).await.unwrap();
    let anew = drawing.step(&env).await.unwrap().expect("drawn anew");
    assert!(matches!(anew.ops[0], WireOp::Begin { .. }), "{anew:?}");
    let said = serde_json::to_string(&anew).unwrap();
    assert!(!said.contains("button") && said.contains("Milk"), "{said}");
}

/// A view that is uninstalled is gone from the page that shows it, and is
/// drawn there again once it is put back.
#[dialog_common::test]
async fn it_draws_a_view_that_is_uninstalled_and_put_back() {
    let (stack, env) = holding(TODO).await;
    run(&stack, LIST, &env).await.unwrap();
    let milk = r#"(assert (todo:1 :todo/title "Milk"))"#;
    run(&stack, milk, &env).await.unwrap();
    let mut drawing = Drawing::new(stack.clone(), &todo(Some("todo:1"))).unwrap();
    let drawn = drawing.step(&env).await.unwrap().expect("it is drawn");
    assert_eq!(drawn.state, State::Ready);

    run(
        &stack,
        "(concept :rule/derives :the dialog.rule/derives :as entity)",
        &env,
    )
    .await
    .unwrap();
    let rules = "(select (?rule :rule/derives on:app.todo.view/ui))";
    let rules = run(&stack, rules, &env).await.unwrap().after;
    let rule = rules[0].results[0].text.trim_start_matches('(').split(' ');
    let rule = rule.take(1).collect::<String>();
    run(&stack, &format!("(uninstall {rule})"), &env)
        .await
        .unwrap();
    let gone = drawing.step(&env).await.unwrap().expect("it is gone");
    assert_eq!(gone.state, State::Undefined);

    run(&stack, LIST, &env).await.unwrap();
    let back = drawing.step(&env).await.unwrap().expect("it is back");
    assert_eq!(back.state, State::Ready);
    let said = serde_json::to_string(&back).unwrap();
    assert!(said.contains("Milk"), "{said}");
}

/// A record is told of as it was written, its fields in their order.
#[dialog_common::test]
async fn it_tells_a_record_as_it_was_written() {
    let card = "(concept :app/card :the app.demo/card :as {:name text :age integer})";
    let (stack, env) = holding(card).await;
    let fact = r#"(id:a :app/card {:name "Ann" :age 1})"#;
    let text = format!("(assert {fact})");
    let document = Document::check(&stack, &text, &env).await.unwrap();
    let preview = document.preview(&stack, &env).await.unwrap();
    assert_eq!(preview.blocks[0].results[0].text, fact);
}

/// A name that is none asks nothing of the branch.
#[dialog_common::test]
async fn it_draws_no_view_a_page_misnames() {
    let (stack, _env) = holding("").await;
    for (model, view, entity) in [
        ("app/todo {} x", "ui", None),
        ("app/todo", "ui) (x", None),
        ("app/todo", "ui", Some("no entity")),
    ] {
        let shown = Shown {
            model: model.into(),
            view: view.into(),
            entity: entity.map(Into::into),
            relation: None,
        };
        let refused = Drawing::new(stack.clone(), &shown);
        assert!(matches!(refused, Err(Failed::Branch(_))), "{shown:?}");
    }
}

/// The library's own page of a space's members.
#[dialog_common::test]
async fn it_draws_the_librarys_members() {
    let text = library(tonk_library::SPACE).await;
    let (stack, env) = holding(&text).await;
    let told = r#"(assert (m:1 :membership/member did:key:zAlice))
(assert (m:1 :membership/role role:owner))
(assert (m:1 :membership/name "Alice"))"#;
    run(&stack, told, &env).await.unwrap();
    let shown = Shown {
        model: "xyz.tonk/member".into(),
        view: "directory".into(),
        entity: None,
        relation: None,
    };
    let mut drawing = Drawing::new(stack, &shown).unwrap();
    let drawn = drawing.step(&env).await.unwrap().expect("a frame");
    let said = serde_json::to_string(&drawn).unwrap();
    assert!(said.contains("roster") && said.contains("Alice"), "{said}");
}

/// The hub's list of spaces draws nothing without a space, which is when the
/// hub says "No spaces yet.". A space that only its subject is known of is
/// listed, and one whose subject is not known is none.
#[dialog_common::test]
async fn it_draws_the_spaces_only_where_there_is_one() {
    let (stack, env) = holding(&library(tonk_library::PROFILE).await).await;
    let shown = Shown {
        model: "xyz.tonk/space".into(),
        view: "directory".into(),
        entity: None,
        relation: None,
    };
    let mut drawing = Drawing::new(stack.clone(), &shown).unwrap();
    let none = drawing.step(&env).await.unwrap().expect("a first frame");
    assert_eq!(none.state, State::Empty);
    let mut stands = none.state;

    let steps = [
        (r#"(assert (s:1 :space/name "Joining"))"#, State::Empty, 0),
        (
            "(assert (s:1 :space/subject did:key:zOne))",
            State::Ready,
            1,
        ),
        (
            "(assert (s:2 :space/subject did:key:zTwo))",
            State::Ready,
            2,
        ),
        (
            "(retract (s:1 :space/subject did:key:zOne))",
            State::Ready,
            1,
        ),
        (
            "(retract (s:2 :space/subject did:key:zTwo))",
            State::Empty,
            0,
        ),
    ];
    for (said, state, spaces) in steps {
        run(&stack, said, &env).await.unwrap();
        // What a page that opens now is shown, and what one that is open is.
        let mut anew = Drawing::new(stack.clone(), &shown).unwrap();
        let drawn = anew.step(&env).await.unwrap().expect("a first frame");
        assert_eq!(drawn.state, state, "{said}");
        let page = serde_json::to_string(&drawn).unwrap();
        assert_eq!(page.matches("space-card").count(), spaces, "{said}");
        if let Some(moved) = drawing.step(&env).await.unwrap() {
            stands = moved.state;
        }
        assert_eq!(stands, state, "{said}");
    }
}

/// An issue, a table and a notebook go by the names today's addresses and
/// cells give them, each by the relation its views are of.
#[dialog_common::test]
async fn it_finds_an_issue_a_table_and_a_notebook_by_name() {
    let files = [
        tonk_library::SPACE,
        &["issue.clj", "table.clj", "notebook.clj"],
    ];
    let facts = r#"
(assert (issue:1 :issue/title "Gate" :issue/description "Shut" :issue/type bug:.
                 :issue/priority high:. :issue/status open:.))
(assert (table:1 :table/name "Budget"))
(assert (note:1 :notebook/title "Seeds"))"#;
    let text = format!("{}\n{facts}", library(&files.concat()).await);
    let (stack, env) = holding(&text).await;
    for (name, asked) in [
        ("issue", "(select (issue:1 :tonk/issue {:title ?title}))"),
        ("table", "(select (table:1 :tonk/table {:name ?name}))"),
        (
            "notebook",
            "(select (note:1 :tonk/notebook {:title ?title}))",
        ),
    ] {
        let relation = format!("xyz.tonk/{name}");
        let done = run(&stack, asked, &env).await.unwrap();
        let [row] = &done.after[0].results[..] else {
            panic!("one row: {:?}", done.after);
        };
        assert_eq!(row.relation.as_ref(), Some(&relation));
        let linked = names::linked(&stack, tonk_library::declares, name, &env).await;
        assert_eq!(linked.unwrap(), relation);
        assert!(names::declares(&stack, &relation, &env).await.unwrap());
    }
}

/// `view` of `model` on `of`, with the facts of `said`, as the page is sent it.
async fn view_of(text: &str, (model, view): (&str, &str), of: &str, said: &[&str]) -> String {
    let (stack, env) = holding(text).await;
    for fact in said {
        run(&stack, fact, &env).await.expect("the fact lands");
    }
    let shown = Shown {
        model: model.into(),
        view: view.into(),
        entity: Some(of.into()),
        relation: None,
    };
    let mut drawing = Drawing::new(stack, &shown).unwrap();
    let drawn = drawing.step(&env).await.unwrap().expect("a frame");
    assert_eq!(drawn.state, State::Ready, "{said:?}");
    serde_json::to_string(&drawn).unwrap()
}

const ACCOUNT: &str = "did:key:zAccount";
const REGISTERED: &str = r#"(assert (did:key:zAccount :account/registered-at 1 :account/customer-email "a@tonk.test" :account/provider-address "https://tonk.test"))"#;

/// A part of the settings that has nothing to show takes no other with it.
#[dialog_common::test]
async fn it_draws_the_settings_without_any_one_part() {
    let text = library(tonk_library::PROFILE).await;
    let facts = [
        (
            r#"(assert (did:key:zAccount :account/display-name "Alice"))"#,
            "data-settings-name",
        ),
        (
            r#"(assert (did:key:zPasskey :recovery/created-on "Safari" :recovery/created-at 2))"#,
            "data-settings-passkey-device",
        ),
        (
            r#"(assert (did:key:zPhrase :phrase/created-at 3))"#,
            "data-recovery-phrase-row",
        ),
        (
            r#"(assert (did:key:zAccount :account/activated-at 2))"#,
            "data-recovery-setup",
        ),
    ];
    let settings = ("xyz.tonk.account/registered", "settings");
    for missing in 0..=facts.len() {
        let rest = facts.iter().enumerate().filter(|(at, _)| *at != missing);
        let mut said = vec![REGISTERED];
        said.extend(rest.map(|(_, (fact, _))| *fact));
        let page = view_of(&text, settings, ACCOUNT, &said).await;
        assert!(page.contains("data-settings-email"));
        for (at, (_, mark)) in facts.iter().enumerate() {
            assert_eq!(page.contains(mark), at != missing, "{mark} at {missing}");
        }
    }
    let none = view_of(&text, settings, ACCOUNT, &[REGISTERED]).await;
    assert!(none.contains("data-settings-email"));
}

#[dialog_common::test]
async fn it_draws_the_deletion_and_the_label_with_and_without_what_they_hold() {
    let text = library(tonk_library::PROFILE).await;
    let owned = r#"(assert (did:key:zSpace :space/owner did:key:zAccount))"#;
    let linked = r#"(assert (state:link :link/account did:key:zAccount :in :session))"#;
    let named = r#"(assert (did:key:zAccount :account/display-name "Alice"))"#;
    let other = r#"(assert (did:key:zOther :account/display-name "Bob"))"#;
    let deletion = ("xyz.tonk.account/registered", "deletion");
    let label = ("xyz.tonk.account/link", "label");
    for (view, of, base, more, always, mark) in [
        (
            deletion,
            ACCOUNT,
            vec![REGISTERED],
            owned,
            "data-delete-account-open",
            "data-owned-space",
        ),
        (
            label,
            "state:link",
            vec![linked, other],
            named,
            "data-account-linked",
            "Alice",
        ),
    ] {
        for with in [false, true] {
            let mut said = base.clone();
            said.extend(with.then_some(more));
            let page = view_of(&text, view, of, &said).await;
            assert!(page.contains(always), "{said:?}");
            assert_eq!(page.contains(mark), with, "{said:?}");
            assert!(!page.contains("Bob"));
        }
    }
}

/// A view that somebody rewrote is the one the settings place.
#[dialog_common::test]
async fn it_draws_a_persons_view_in_the_settings() {
    let text = library(tonk_library::PROFILE).await;
    let passkey =
        r#"(assert (did:key:zPasskey :recovery/created-on "Safari" :recovery/created-at 2))"#;
    let theirs = r#"(view/html (?this :account-passkey-view/directory ?view)
  (?this :account/passkey {:created-on ?created-on})
  (?view = [:b {:data-mine ""} ?created-on]))"#;
    let settings = ("xyz.tonk.account/registered", "settings");
    let page = view_of(&text, settings, ACCOUNT, &[theirs, REGISTERED, passkey]).await;
    assert!(page.contains("data-mine"));
}

/// The page of a link says that it joins, and why it did not where it failed.
#[dialog_common::test]
async fn it_draws_a_join_as_far_as_it_is() {
    let text = library(tonk_library::PROFILE).await;
    let site = r#"(assert (site:1 :site/path "/join/a" :in :session))"#;
    let joins = r#"(assert (state:join :join/status case:pending :in :session))"#;
    let failed = r#"(assert (state:join :join/reason "no luck" :in :session))
(assert (state:join :join/kind "refused" :in :session))"#;
    for (said, marks) in [
        (vec![site], [false, false]),
        (vec![site, joins], [true, false]),
        (vec![site, joins, failed], [true, true]),
    ] {
        let page = view_of(&text, ("xyz.tonk.join/route", "ui"), "site:1", &said).await;
        assert!(page.contains("join-paste-form"), "{said:?}");
        let drawn = ["join-opening-status", "join-closed"].map(|mark| page.contains(mark));
        assert_eq!(drawn, marks, "{said:?}");
    }
}
