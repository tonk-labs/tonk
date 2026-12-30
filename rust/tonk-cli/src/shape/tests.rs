//! What the verbs write, checked and run on a branch.

use dialog_corpus::Changes;
use dialog_notation::apply::Writer;
use dialog_notation::phase::Claim;
use dialog_notation::{Syntax, parse};
use dialog_peer::helpers::{test_repo, test_session_with_peer};
use dialog_repository::{Stack, StackEnv};
use tonk_document::{Document, Match};

use super::*;

/// A new branch, through its stack.
async fn fresh() -> (Stack, impl Writer + StackEnv) {
    let (env, peer) = test_session_with_peer().await;
    let repo = test_repo(&env, &peer).await;
    let branch = repo.branch("main").open().perform(&env).await;
    let stack = branch.expect("the branch opens").stack();
    let stack = stack.perform(&env).await.expect("the stack opens");
    (stack, env)
}

/// `text`, taken whole and run.
async fn run(stack: &Stack, text: &str, env: &(impl Writer + StackEnv)) -> Vec<Match> {
    let document = Document::check(stack, text, env).await;
    let document = document.unwrap_or_else(|error| panic!("{text}\n{error}"));
    if !document.writes() {
        return document.ask(stack, env).await;
    }
    let landed = document
        .commit(stack, Changes::new(), |_, _| false, env)
        .await
        .unwrap_or_else(|error| panic!("{text}\n{error}"));
    assert_eq!(landed.said, [], "{text}");
    landed.after
}

fn rows(blocks: &[Match]) -> Vec<Vec<&str>> {
    let rows = |block: &Match| {
        assert_eq!(block.error, None);
        block.results.len()
    };
    blocks
        .iter()
        .filter(|block| rows(block) < usize::MAX)
        .map(|block| block.results.iter().map(|row| &*row.text).collect())
        .collect()
}

/// The claims `text` declares.
fn claims(text: &str) -> Vec<Claim> {
    let forms: Vec<Syntax> = parse(text).expect("the text reads");
    let claims = forms.iter().filter_map(|form| match form {
        Syntax::Said(form, _) => Claim::read(form).ok(),
        form => Claim::read(form).ok(),
    });
    claims.collect()
}

fn field(name: &str, kind: &str, many: bool) -> NewField {
    NewField {
        name: name.into(),
        kind: kind.into(),
        many,
    }
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn todo() -> (String, Shape) {
    let fields = [
        field("title", "text", false),
        field("done", "boolean", false),
        field("tag", "text", true),
    ];
    let text = declare("todo", Some("A \"thing\" to do."), &fields).unwrap();
    let shape = find(&claims(&text), "todo").unwrap().expect("it is found");
    (text, shape)
}

#[dialog_common::test]
fn it_declares_a_concept_by_the_names_a_converted_one_has() {
    let (text, shape) = todo();
    assert_eq!(
        text,
        r#"(concept :todo/title :the xyz.tonk.todo/title :as text)
(concept :todo/done :the xyz.tonk.todo/done :as boolean)
(concept :todo/tag :the xyz.tonk.todo/tag :as text)
(concept :tonk/todo :the xyz.tonk/todo :as {:title text :done boolean} @description "A \"thing\" to do.")
(rule (deduce (?this :tonk/todo {:title ?title :done ?done}))
  (?this :todo/title ?title)
  (?this :todo/done ?done))
"#
    );
    assert_eq!(shape.name, "tonk/todo");
    let fields: Vec<_> = shape
        .fields
        .iter()
        .map(|field| (&*field.name, field.claim.as_deref(), field.many))
        .collect();
    assert_eq!(
        fields,
        [
            ("done", Some("todo/done"), false),
            ("title", Some("todo/title"), false),
            ("tag", Some("todo/tag"), true),
        ]
    );
}

/// Declared, written, read, changed and taken back, each by what a verb
/// writes and nothing else.
#[dialog_common::test]
async fn it_writes_what_a_branch_takes() {
    let (stack, env) = fresh().await;
    let (text, shape) = todo();
    run(&stack, &text, &env).await;
    let new = pairs(&[
        ("title", "Buy \"oat\" milk\n(now)"),
        ("done", "false"),
        ("tag", "errand"),
        ("tag", "shop"),
    ]);
    let one = shape.mint(&new).unwrap();
    run(&stack, &shape.assert(&one, &new).unwrap(), &env).await;
    run(
        &stack,
        &shape
            .assert("todo:2", &pairs(&[("title", "Call"), ("done", "true")]))
            .unwrap(),
        &env,
    )
    .await;

    let all = run(&stack, &shape.query(None, &[]).unwrap(), &env).await;
    let mut all = rows(&all);
    all.iter_mut().for_each(|rows| rows.sort());
    let first =
        format!("({one} :tonk/todo {{:done false :title \"Buy \\\"oat\\\" milk\n(now)\"}})");
    let mut records = vec![&*first, r#"(todo:2 :tonk/todo {:done true :title "Call"})"#];
    records.sort();
    let (errand, shop) = (
        format!(r#"({one} :todo/tag* "errand")"#),
        format!(r#"({one} :todo/tag* "shop")"#),
    );
    assert_eq!(all, [records, vec![&*errand, &*shop]]);

    let open = pairs(&[("done", "false"), ("tag", "shop")]);
    let open = run(&stack, &shape.query(None, &open).unwrap(), &env).await;
    let mut open = rows(&open);
    open.iter_mut().for_each(|rows| rows.sort());
    assert_eq!(open, [vec![&*first], vec![&*errand, &*shop]]);

    // One field changed leaves the others.
    let done = shape.assert(&one, &pairs(&[("done", "true")])).unwrap();
    run(&stack, &done, &env).await;
    let get = shape.query(Some(&one), &[]).unwrap();
    let changed = run(&stack, &get, &env).await;
    assert!(rows(&changed)[0][0].contains(":done true"), "{changed:?}");
    assert_eq!(rows(&changed)[1].len(), 2);

    // Every value of a field of many, and then all there is.
    run(&stack, &shape.retract(&one, Some("tag")).unwrap(), &env).await;
    let untagged = run(&stack, &get, &env).await;
    assert_eq!(rows(&untagged)[0].len(), 1);
    assert!(rows(&untagged)[1].is_empty(), "{untagged:?}");
    run(&stack, &shape.retract(&one, None).unwrap(), &env).await;
    let gone = run(&stack, &get, &env).await;
    assert!(rows(&gone).iter().all(Vec::is_empty), "{gone:?}");
    let other = run(&stack, &shape.query(Some("todo:2"), &[]).unwrap(), &env).await;
    assert_eq!(rows(&other)[0].len(), 1);
}

/// A value of each type a flag can say goes in and comes out.
#[dialog_common::test]
async fn it_says_a_value_of_each_type() {
    let (stack, env) = fresh().await;
    let kinds = [
        ("a", "text", ":not/a-keyword", r#"":not/a-keyword""#),
        ("b", "natural", "3", "3"),
        ("c", "integer", "7", "7"),
        ("d", "integer", "-7", "-7"),
        ("e", "float", "2", "2"),
        ("f", "boolean", "true", "true"),
        ("g", "entity", "did:key:z6MkfZ", "did:key:z6MkfZ"),
    ];
    let fields = kinds.map(|(name, kind, ..)| field(name, kind, false));
    let text = declare("all/kinds", None, &fields).unwrap();
    run(&stack, &text, &env).await;
    let shape = find(&claims(&text), "all/kinds").unwrap().unwrap();
    let said = kinds.map(|(name, _, raw, _)| (name.to_string(), raw.to_string()));
    run(&stack, &shape.assert("kinds:1", &said).unwrap(), &env).await;
    let answer = run(&stack, &shape.query(Some("kinds:1"), &[]).unwrap(), &env).await;
    let members = kinds.map(|(name, _, _, value)| format!(":{name} {value}"));
    assert_eq!(
        rows(&answer),
        [[format!("(kinds:1 :all/kinds {{{}}})", members.join(" "))]]
    );
}

#[dialog_common::test]
fn it_says_which_value_is_wrong() {
    let fields = [
        field("count", "natural", false),
        field("size", "float", false),
        field("done", "boolean", false),
        field("owner", "entity", false),
    ];
    let shape = find(&claims(&declare("box", None, &fields).unwrap()), "box");
    let shape = shape.unwrap().unwrap();
    for (name, raw) in [
        ("count", "-1"),
        ("size", "inf"),
        ("done", "yes"),
        ("owner", "no entity"),
    ] {
        let refused = shape.assert("box:1", &pairs(&[(name, raw)]));
        assert!(
            matches!(&refused, Err(ShapeError::BadValue { field, .. }) if field == name),
            "{refused:?}"
        );
    }
    let unknown = shape.assert("box:1", &pairs(&[("colour", "red")]));
    assert!(matches!(unknown, Err(ShapeError::UnknownField { valid, .. }) if valid.len() == 4));
    let twice = shape.assert("box:1", &pairs(&[("count", "1"), ("count", "2")]));
    assert!(matches!(twice, Err(ShapeError::Twice { .. })));
    // A form said as an entity is no way out of the write.
    let subject = shape.assert("box:1 :box/count 1)) (retract (box:1", &[]);
    assert!(
        matches!(subject, Err(ShapeError::BadEntity { .. })),
        "{subject:?}"
    );
}

/// A concept that a rule concludes of others' facts is asked as any is, and
/// no verb writes it.
#[dialog_common::test]
async fn it_asks_and_never_writes_what_a_rule_concludes_of_others() {
    let (stack, env) = fresh().await;
    let (text, _) = todo();
    let open = r#"(concept :todo/open :the xyz.tonk.todo/open :as {:title text})
(rule (deduce (?this :todo/open {:title ?title}))
  (?this :todo/title ?title)
  (?this :todo/done false))"#;
    let text = format!("{text}{open}");
    run(&stack, &text, &env).await;
    let claims = claims(&text);
    let shape = find(&claims, "open").unwrap().unwrap();
    let refused = shape.assert("todo:1", &pairs(&[("title", "x")]));
    assert!(matches!(refused, Err(ShapeError::Concluded { .. })));
    let refused = shape.retract("todo:1", None);
    assert!(matches!(refused, Err(ShapeError::Concluded { .. })));

    let todo = find(&claims, "todo").unwrap().unwrap();
    // The record in the domain of `todo` is no field of it.
    assert_eq!(todo.fields.len(), 3);
    let said = pairs(&[("title", "Call"), ("done", "false")]);
    run(&stack, &todo.assert("todo:1", &said).unwrap(), &env).await;
    let answer = run(&stack, &shape.query(None, &[]).unwrap(), &env).await;
    assert_eq!(rows(&answer), [[r#"(todo:1 :todo/open {:title "Call"})"#]]);
}

#[dialog_common::test]
fn it_asks_which_of_two_is_meant() {
    let title = [field("title", "text", false)];
    let text = ["home/todo", "work/todo"].map(|name| declare(name, None, &title).unwrap());
    let claims = claims(&text.concat());
    assert_eq!(
        find(&claims, "todo"),
        Err(ShapeError::Ambiguous {
            name: "todo".into(),
            fits: vec!["home/todo".into(), "work/todo".into()],
        })
    );
    assert_eq!(
        find(&claims, "work/todo").unwrap().unwrap().name,
        "work/todo"
    );
    assert_eq!(find(&claims, "nothing"), Ok(None));
}

#[dialog_common::test]
fn it_gives_the_same_values_the_same_entity() {
    let (_, shape) = todo();
    let one = shape.mint(&pairs(&[("title", "a"), ("done", "true")]));
    let other = shape.mint(&pairs(&[("done", "true"), ("title", "a")]));
    assert_eq!(one, other);
    assert_ne!(one, shape.mint(&pairs(&[("title", "b"), ("done", "true")])));
    assert!(one.unwrap().starts_with("todo:"));
}

#[dialog_common::test]
fn it_refuses_a_name_no_relation_can_have() {
    let title = [field("title", "text", false)];
    for name in ["", "To-do", "a/b/c", "a b", "to.do", "do-", "1st"] {
        let refused = declare(name, None, &title);
        assert!(
            matches!(refused, Err(ShapeError::BadName { .. })),
            "{name}: {refused:?}"
        );
    }
    let tags = declare("todo", None, &[field("tag", "text", true)]);
    assert_eq!(tags, Err(ShapeError::NoRecord));
    let twice = [title[0].clone(), field("title", "text", true)];
    let twice = declare("todo", None, &twice);
    assert!(matches!(twice, Err(ShapeError::Twice { .. })));
}

/// A view of one and a view of all draw what is stored.
#[dialog_common::test]
async fn it_draws_a_concept() {
    let (stack, env) = fresh().await;
    let (text, shape) = todo();
    run(&stack, &text, &env).await;
    for (of, title) in [("todo:1", "Milk"), ("todo:2", "Bread")] {
        let said = pairs(&[("title", title), ("done", "true"), ("tag", "shop")]);
        run(&stack, &shape.assert(of, &said).unwrap(), &env).await;
    }
    let ui = "[:li {:data-of ?this} ?title [:input {:type \"checkbox\" :checked ?done}] ... (distinct [:i ?tag])]";
    run(&stack, &shape.view("ui", ui).unwrap(), &env).await;
    let all = "[:ul ... (distinct [:li {:subject ?this} ?title])]";
    run(&stack, &shape.view("directory", all).unwrap(), &env).await;

    let one = run(&stack, "(select (todo:1 :todo-view/ui ?view))", &env).await;
    let one = &rows(&one)[0];
    assert_eq!(one.len(), 1);
    assert!(
        ["Milk", "shop", "todo:1", "checkbox"]
            .iter()
            .all(|part| one[0].contains(part)),
        "{one:?}"
    );
    let ask = "(select (tonk:tonk/todo :todo-view/directory ?view))";
    let all = run(&stack, ask, &env).await;
    let all = &rows(&all)[0];
    assert_eq!(all.len(), 1);
    assert!(
        all[0].contains("Milk") && all[0].contains("Bread"),
        "{all:?}"
    );
}

#[dialog_common::test]
fn it_says_what_is_wrong_with_a_markup() {
    let (_, shape) = todo();
    let unknown = shape.view("ui", "[:li ?titel]");
    assert!(matches!(unknown, Err(ShapeError::UnknownField { field, .. }) if field == "titel"));
    // Two forms, one of which would be a write beside the view.
    for markup in [
        "",
        "[:li",
        "[:li ?title] [:p]",
        "[:li])) (retract (todo:1 :todo/title _)",
    ] {
        let refused = shape.view("ui", markup);
        assert!(
            matches!(refused, Err(ShapeError::BadMarkup { .. })),
            "{markup}: {refused:?}"
        );
    }
}

/// An element is defined, and one text of it changed leaves the others.
#[dialog_common::test]
async fn it_defines_an_element() {
    let (stack, env) = fresh().await;
    // As the library declares them.
    let library = r#"(concept :name/referent :the db.name/referent :as entity)
(concept :element/description :the xyz.tonk.element/description :as text)
(concept :element/method :the xyz.tonk.element.method :as {text text})
(concept :element/attribute :the xyz.tonk.element.attribute :as {text text})
(concept :element/getter :the xyz.tonk.element.getter :as {text text})
(concept :element/setter :the xyz.tonk.element.setter :as {text text})"#;
    run(&stack, library, &env).await;
    let methods = pairs(&[
        ("connected", "(self) => { self.n = \"1\"; }"),
        ("tick", "() => {}"),
    ]);
    let texts = Texts {
        methods: &methods,
        attributes: &pairs(&[("step", "1")]),
        ..Texts::default()
    };
    run(&stack, &element("tally-box", Some("Counts."), texts), &env).await;
    let methods = pairs(&[("tick", "() => 2")]);
    let texts = Texts {
        methods: &methods,
        ..Texts::default()
    };
    run(&stack, &element("tally-box", None, texts), &env).await;
    let ask = "(select (id:tally-box :name/referent ?e) (?e :element/description ?d))
(select (tonk:element/tally-box :element/method {?name ?source}))";
    let answer = run(&stack, ask, &env).await;
    let answer = rows(&answer);
    assert_eq!(answer[0].len(), 1);
    assert_eq!(answer[1].len(), 2, "{answer:?}");
    assert!(answer[1].iter().any(|row| row.contains("() => 2")));
}
