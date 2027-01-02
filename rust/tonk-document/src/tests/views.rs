//! A view as a page is sent it, and the events the page sends back.

use dialog_html::wire::WireOp;
use dialog_html::{Datum, Fired, HtmlNode};
use dialog_notation::Syntax;

use super::*;
use crate::{Ask, Event, Facts, Frame, Lack, Missing, Ops, View};

/// A card of a todo: its title, in a field that renames it and beside a
/// button that takes the todo's title for a new one.
const CARD: &str = r#"(concept :todo-view/ui :the app.todo.title.view/ui :as {:html any})
(concept :todo/rename :the app.todo/rename :as {:todo entity :title text})
(rule (_ :todo/rename! {:todo ?todo :title ?title}) (assert (?todo :todo/title ?title)))
(view/html (?this :todo-view/ui ?view)
  (?this :todo/title ?title)
  (?view = [:label
             [:input {:value ?title :oninput (:todo/rename! {:todo ?this :title .target.value})}]
             [:span ?title]]))
(assert (todo:1 :todo/title "Milk"))"#;

fn of(model: &str, entity: Option<&str>) -> Ask {
    Ask {
        model: model.into(),
        view: Some("ui".into()),
        entity: entity.map(|entity| entity.parse().expect("an entity")),
        relation: None,
        why: true,
    }
}

/// The operations of `frame`.
fn ops(frame: Option<Frame>) -> Ops {
    match frame {
        Some(Frame::Ops(ops)) => ops,
        other => panic!("operations: {other:?}"),
    }
}

/// The texts `ops` draw or set.
fn texts(ops: &Ops) -> Vec<&str> {
    let nodes = ops.ops.iter().filter_map(|op| match op {
        WireOp::Create { node, .. } | WireOp::Set { node, .. } => Some(node),
        _ => None,
    });
    nodes
        .filter_map(|node| match node {
            HtmlNode::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// What the first element with an event is bound to, and its `value`.
fn field(ops: &Ops) -> Option<(u32, Option<String>)> {
    ops.ops.iter().find_map(|op| match op {
        WireOp::Create {
            node: HtmlNode::Element {
                attributes, events, ..
            },
            ..
        }
        | WireOp::Set {
            node: HtmlNode::Element {
                attributes, events, ..
            },
            ..
        } => {
            let value = attributes.iter().find(|(name, _)| *name == "value");
            let value = value.and_then(|(_, value)| value.clone());
            events.first().map(|event| (event.binding, value))
        }
        _ => None,
    })
}

fn facts(text: &str, lacks: &[(usize, &str)]) -> Facts {
    let lacks = lacks.iter().map(|(line, why)| Lack {
        line: *line,
        why: (*why).to_owned(),
    });
    Facts {
        text: text.to_owned(),
        lacks: lacks.collect(),
    }
}

/// The command that `fired` sends from a page that applied `after` operations
/// of the drawing `nonce`.
fn sends(view: &View, nonce: u64, after: usize, fired: &Fired) -> Result<Syntax, String> {
    let event = Event {
        nonce,
        after,
        fired: fired.clone(),
        waited: false,
    };
    view.command(&event).map(|(_, command)| command)
}

fn typed(binding: u32, text: &str) -> Fired {
    Fired {
        binding,
        data: vec![Datum::Text(text.into())],
        command: None,
    }
}

#[dialog_common::test]
async fn it_draws_a_view_and_then_what_changes_of_it() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let mut view = View::new(stack.clone(), of("app.todo/title", Some("todo:1")));

    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    assert_eq!(drawn.from, 0);
    assert!(matches!(drawn.ops[0], WireOp::Begin { .. }));
    assert_eq!(texts(&drawn), ["Milk"]);
    assert_eq!(view.step(false, &env).await.expect("it steps"), None);

    run(
        &stack,
        r#"(assert (todo:1 :todo/title "Oats"))
(assert (todo:2 :todo/title "Bread"))"#,
        &env,
    )
    .await
    .expect("it lands");
    let changed = ops(view.step(false, &env).await.expect("it steps"));
    assert_eq!(
        (changed.nonce, changed.from),
        (drawn.nonce, drawn.ops.len())
    );
    assert_eq!(texts(&changed), ["Oats"], "and nothing of another todo");
    let created = |op: &WireOp| matches!(op, WireOp::Create { .. } | WireOp::Begin { .. });
    assert!(!changed.ops.iter().any(created), "nothing is drawn again");
}

/// A model that is written as an attribute writes one, and the view's name
/// left out.
#[dialog_common::test]
async fn it_finds_the_view_a_page_names() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let named = Ask {
        view: None,
        ..of(":app.todo/title", Some("todo:1"))
    };
    let mut view = View::new(stack, named);
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    assert_eq!(texts(&drawn), ["Milk"]);
}

/// A page written as one form is held under its own name, and a view under
/// its concept's where no relation is named.
#[dialog_common::test]
async fn it_finds_the_view_held_under_a_relation() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let page = r#"(concept :todo/title :the app.todo/title :as text)
(view/html (?tab :todo/index [:p ?title])
  (?tab :todo/title _)
  (todo:1 :todo/title ?title))"#;
    run(&stack, page, &env).await.expect("the page lands");
    let step = async |relation: Option<&str>| {
        let ask = Ask {
            relation: relation.map(Into::into),
            ..of("app.todo/title", Some("todo:1"))
        };
        View::new(stack.clone(), ask).step(false, &env).await
    };
    let page = ops(step(Some("concept.todo/index")).await.expect("it steps"));
    assert_eq!(texts(&page), ["Milk"]);
    assert!(field(&page).is_none(), "the page, not the card");
    for card in [None, Some("app.todo.title.view/ui")] {
        let card = ops(step(card).await.expect("it steps"));
        assert!(field(&card).is_some());
    }

    let absent = step(Some("concept.todo/none")).await.expect("it steps");
    let view = |frame: &Option<Frame>| match frame {
        Some(Frame::Absent { absent, .. }) => Some(*absent),
        _ => None,
    };
    assert_eq!(view(&absent), Some(Missing::View));
    // It is put in a text that is read, as the model is.
    for odd in [
        "",
        "todo",
        "/index",
        "concept.todo/",
        "concept.todo/a/b",
        "concept.todo/index :as any",
        "concept.todo/index)",
        "concept.todo/index\n",
    ] {
        let refused = step(Some(odd)).await.expect("it steps");
        assert_eq!(view(&refused), Some(Missing::Model), "{odd:?}");
    }
}

/// Of an entity with no row there is a drawing, of nothing.
#[dialog_common::test]
async fn it_draws_nothing_of_an_entity_with_no_row() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let mut view = View::new(stack, of("app.todo/title", Some("todo:none")));
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    assert!(matches!(drawn.ops[..], [WireOp::Begin { .. }]));
}

/// A view that draws an entity by its card, who it is for, and a state the
/// worker keeps.
const DETAIL: &str = r#"(concept :todo/card :the app.todo/card :as {:title text :done boolean :due (option text)})
(concept :todo/owner :the app.todo/owner :as entity)
(concept :todo/note :the app.todo/note :as text)
(concept :todo/open :the app.todo/open :as boolean)
(concept :todo/tag :the app.todo/tag :as text)
(concept :todo-view/ui :the app.todo.card.view/ui :as {:html any})
(view/html (?this :todo-view/ui ?view)
  (?this :todo/card {:title ?title})
  (?this :todo/owner ?owner)
  (?this :todo/note (option ?note))
  (?this :todo/open true :in :session)
  (?this :todo/tag* ?tag)
  (?view = [:p ?title ?owner (option [:i ?note]) [:ul ... (distinct [:li ?tag])]]))"#;

/// What the page is told of why nothing is drawn, after the operations.
async fn undrawn(view: &mut View, env: &impl dialog_notation::live::Reader) -> Option<Facts> {
    view.step(false, env).await.expect("it steps");
    match view.undrawn(env).await.expect("it says") {
        Some(Frame::Undrawn { undrawn }) => Some(undrawn),
        None => None,
        other => panic!("why nothing is drawn: {other:?}"),
    }
}

#[dialog_common::test]
async fn it_says_what_an_entity_that_is_not_drawn_lacks() {
    let (stack, env) = holding(DETAIL).await;
    let mut view = View::new(stack.clone(), of("app.todo/card", Some("todo:1")));
    let nothing = facts(
        "(todo:1 :todo/card _)\n(todo:1 :todo/open _)\n(todo:1 :todo/owner _)",
        &[
            (0, "nothing says `:todo/card` of it"),
            (1, "nothing says `:todo/open` of it"),
            (2, "nothing says `:todo/owner` of it"),
        ],
    );
    assert_eq!(undrawn(&mut view, &env).await, Some(nothing));
    assert_eq!(undrawn(&mut view, &env).await, None, "it is said once");

    let text = r#"(assert (todo:1 :todo/card {:title "Milk" :done false}))
(assert (todo:1 :todo/open true :in :session))"#;
    run(&stack, text, &env).await.expect("it lands");
    let owner = facts(
        "(todo:1 :todo/card\n  {:done false\n   :title \"Milk\"})\n(todo:1 :todo/open true)\n(todo:1 :todo/owner _)",
        &[(4, "nothing says `:todo/owner` of it")],
    );
    assert_eq!(undrawn(&mut view, &env).await, Some(owner));

    // Neither the note nor a tag is needed.
    let text = "(assert (todo:1 :todo/owner person:1))";
    run(&stack, text, &env).await.expect("it lands");
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    assert_eq!(texts(&drawn), ["Milk", "person:1"]);
    assert_eq!(view.undrawn(&env).await.expect("it says"), None);

    let text = "(retract (todo:1 :todo/owner person:1))";
    run(&stack, text, &env).await.expect("it lands");
    let again = undrawn(&mut view, &env).await.expect("nothing is drawn");
    assert_eq!(again.lacks.len(), 1, "and again once it is drawn no more");
}

/// What is not drawn is read again once the branch or a layer beside it moved,
/// and not each time the page's worker looks: opening any view makes it look.
#[dialog_common::test]
async fn it_reads_what_is_not_drawn_again_only_where_something_moved() {
    for ask in [
        of("app.todo/card", Some("todo:1")),
        of("app.todo/none", None),
    ] {
        let (stack, env) = holding(DETAIL).await;
        let mut view = View::new(stack.clone(), ask);
        view.step(false, &env).await.expect("it steps");
        view.undrawn(&env).await.expect("it says");
        let read = view.read.clone();
        assert!(read.is_some());
        view.step(false, &env).await.expect("it steps");
        view.undrawn(&env).await.expect("it says");
        assert_eq!(view.read, read);

        for text in [
            "(assert (todo:2 :todo/note \"tall\"))",
            "(assert (todo:2 :todo/open true :in :session))",
        ] {
            run(&stack, text, &env).await.expect("it lands");
            let before = view.read.clone();
            view.step(false, &env).await.expect("it steps");
            view.undrawn(&env).await.expect("it says");
            assert_ne!(view.read, before, "{text}");
        }
    }
}

/// What another release or a peer stored under the attribute of a concept
/// that says something else.
#[dialog_common::test]
async fn it_says_what_a_stored_value_is_not() {
    let (stack, env) = holding(DETAIL).await;
    let other = r#"(concept :todo/card :the app.todo/card :as {:title integer})
(assert (todo:1 :todo/card {:title 3}))"#;
    let (empty, elsewhere) = holding("").await;
    let says = Document::check(&empty, other, &elsewhere)
        .await
        .expect("it reads");
    let says = says
        .says(empty.primary(), &elsewhere)
        .await
        .expect("it says");
    let said = says.facts.into_iter();
    let said = said.filter(|fact| fact.the.to_string() == "app.todo/card");
    let written = stack.transaction().assert(Stored(said.collect())).commit();
    let written = written.perform(&env).await.expect("a peer writes it");
    written.publish().perform(&env).await.expect("it lands");

    let mut view = View::new(stack.clone(), of("app.todo/card", Some("todo:1")));
    let said = undrawn(&mut view, &env).await.expect("nothing is drawn");
    let misfit = facts(
        "(todo:1 :todo/card\n  {:title 3})\n(todo:1 :todo/open _)\n(todo:1 :todo/owner _)",
        &[
            (0, "`3` is no text"),
            (2, "nothing says `:todo/open` of it"),
            (3, "nothing says `:todo/owner` of it"),
        ],
    );
    assert_eq!(said, misfit);
}

/// Many views of a page are empty by design, and say nothing of it.
#[dialog_common::test]
async fn it_reads_no_reason_for_a_page_that_shows_none() {
    let (stack, env) = holding(DETAIL).await;
    let quiet = Ask {
        why: false,
        ..of("app.todo/card", Some("todo:3"))
    };
    let mut view = View::new(stack, quiet);
    view.step(false, &env).await.expect("it steps");
    assert_eq!(undrawn(&mut view, &env).await, None);
    assert_eq!(view.read, None);
}

/// Text that is no entity a document can write, and is put in none.
#[dialog_common::test]
async fn it_says_nothing_of_an_entity_no_document_writes() {
    let (stack, env) = holding(DETAIL).await;
    let entity = "todo:1)".parse().expect("an entity");
    let ask = Ask {
        entity: Some(entity),
        ..of("app.todo/card", None)
    };
    let mut view = View::new(stack, ask);
    assert_eq!(undrawn(&mut view, &env).await, None);
}

/// A list, a row an item, each with a list of its own.
const LIST: &str = r#"(concept :todo/title :the app.todo/title :as text)
(concept :todo/in :the app.todo/in :as entity)
(concept :list/title :the app.list/title :as text)
(concept :list-view/ui :the app.list.title.view/ui :as {:html any})
(view/html (?this :list-view/ui ?view)
  (?this :list/title ?name)
  (?todo :todo/in ?this)
  (?todo :todo/title ?title)
  (?view = [:section [:h1 ?name] [:ul ... (distinct [:li [:b ?title] ?todo])]]))
(assert (list:1 :list/title "Shop"))
(assert (todo:1 :todo/in list:1))
(assert (todo:1 :todo/title "Milk"))
(assert (todo:2 :todo/in list:1))
(assert (todo:2 :todo/title "Oats"))"#;

#[dialog_common::test]
async fn it_says_which_entity_each_row_is_of() {
    let (stack, env) = holding(LIST).await;
    let mut view = View::new(stack.clone(), of("app.list/title", Some("list:1")));
    assert!(view.rows().is_empty());
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    let tag = |node: u32| {
        drawn.ops.iter().find_map(|op| match op {
            WireOp::Create {
                id,
                node: HtmlNode::Element { tag, .. },
                ..
            } if *id == node => Some(tag.clone()),
            _ => None,
        })
    };
    let rows = view.rows();
    let said: Vec<_> = rows
        .iter()
        .map(|row| (tag(row.node), &*row.entity, &*row.relation))
        .collect();
    let li = || Some("li".to_owned());
    assert_eq!(
        said,
        [
            (Some("section".to_owned()), "list:1", "app.list/title"),
            (li(), "todo:1", "app.todo/in"),
            (li(), "todo:2", "app.todo/in"),
        ]
    );

    let text = "(retract (todo:1 :todo/in list:1))";
    run(&stack, text, &env).await.expect("it lands");
    view.step(false, &env).await.expect("it steps");
    let left = view.rows().into_iter().map(|row| row.entity);
    assert_eq!(left.collect::<Vec<_>>(), ["list:1", "todo:2"]);
}

#[dialog_common::test]
async fn it_says_what_is_missing_and_draws_the_view_once_it_is_there() {
    let (stack, env) = holding("").await;
    let absent = |absent| {
        Some(Frame::Absent {
            absent,
            facts: None,
        })
    };
    let mut view = View::new(stack.clone(), of("app.todo/title", Some("todo:1")));
    let told = view.step(false, &env).await.expect("it steps");
    assert_eq!(told, absent(Missing::Model));

    run(&stack, TODO, &env).await.expect("it lands");
    let told = view.step(true, &env).await.expect("it steps");
    let milk = facts(r#"(todo:1 :todo/title "Milk")"#, &[]);
    let there = |facts| Frame::Absent {
        absent: Missing::View,
        facts: Some(facts),
    };
    let none = facts(
        "(todo:1 :todo/title _)",
        &[(0, "nothing says `:todo/title` of it")],
    );
    assert_eq!(told, Some(there(none)));
    assert_eq!(view.step(true, &env).await.expect("it steps"), None);
    run(&stack, r#"(assert (todo:1 :todo/title "Milk"))"#, &env)
        .await
        .expect("it lands");
    let told = view.step(false, &env).await.expect("it steps");
    assert_eq!(told, Some(there(milk)), "as the facts change");

    run(&stack, CARD, &env).await.expect("it lands");
    let drawn = ops(view.step(true, &env).await.expect("it steps"));
    assert_eq!(texts(&drawn), ["Milk"]);
}

/// What a page asks for is put in a text the checker reads, so a name that
/// holds more than a name finds nothing.
#[dialog_common::test]
async fn it_reads_no_notation_in_a_name() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let models = [
        "app.todo/title :as text)",
        "app.todo/title.view/ui",
        "todo/title",
        "app.todo/",
        "",
    ];
    for model in models {
        let mut view = View::new(stack.clone(), of(model, Some("todo:1")));
        let told = view.step(false, &env).await.expect("it steps");
        let absent = Some(Frame::Absent {
            absent: Missing::Model,
            facts: None,
        });
        assert_eq!(told, absent, "{model}");
    }
}

#[dialog_common::test]
async fn it_starts_over_when_the_view_is_written_anew() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let mut view = View::new(stack.clone(), of("app.todo/title", Some("todo:1")));
    let drawn = ops(view.step(false, &env).await.expect("it steps"));

    // Another view defined, and this one the same.
    let other = "(concept :card-view/ui :the app.todo.card.view/ui :as {:html any})
(view/html (?this :card-view/ui ?view) (?this :todo/card {:title ?t}) (?view = [:p ?t]))";
    run(&stack, other, &env).await.expect("it lands");
    assert_eq!(view.step(true, &env).await.expect("it steps"), None);

    let anew = "(view/html (?this :todo-view/ui ?view) (?this :todo/title ?t)
  (?view = [:b \"new: \" ?t]))";
    run(&stack, anew, &env).await.expect("it lands");
    let over = ops(view.step(true, &env).await.expect("it steps"));
    assert!(over.nonce > drawn.nonce);
    assert_eq!(over.from, 0);
    assert_eq!(texts(&over).concat(), "new: Milk");
}

#[dialog_common::test]
async fn it_sends_the_command_an_event_is_bound_to() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let mut view = View::new(stack.clone(), of("app.todo/title", Some("todo:1")));
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    let (binding, value) = field(&drawn).expect("a field");
    assert_eq!(value.as_deref(), Some("Milk"));

    // What would end a text or a form, were it read as notation.
    let text = r#"") (retract (todo:1 :todo/title "Milk")) ; "#;
    let fired = typed(binding, text);
    let command = sends(&view, drawn.nonce, drawn.ops.len(), &fired);
    let document = Document::send(&stack, command.expect("a command"), &env).await;
    let document = document.expect("it is sound");
    let landed = document
        .commit(&stack, Changes::new(), |_, _| false, &env)
        .await;
    landed.expect("it lands");
    let changed = ops(view.landed(&fired, &env).await.expect("it steps"));
    assert_eq!(changed.from, drawn.ops.len());
    assert_eq!(texts(&changed), [text]);
    assert_eq!(field(&changed), Some((binding, Some(text.into()))));
    let made = changed.from + changed.ops.len();
    assert_eq!(view.stands(), Some((drawn.nonce, made)));

    // The same again changes nothing, and the field is said again: the page
    // may hold what was typed since.
    let command = sends(&view, drawn.nonce, made, &fired);
    let document = Document::send(&stack, command.expect("a command"), &env).await;
    let document = document.expect("it is sound");
    let landed = document
        .commit(&stack, Changes::new(), |_, _| false, &env)
        .await;
    landed.expect("it lands");
    let again = ops(view.landed(&fired, &env).await.expect("it steps"));
    assert_eq!(field(&again), Some((binding, Some(text.into()))));
}

/// The page showed something else than the row is now, so what the person
/// meant is not known.
#[dialog_common::test]
async fn it_sends_nothing_for_a_page_that_is_behind() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let mut view = View::new(stack.clone(), of("app.todo/title", Some("todo:1")));
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    let (binding, _) = field(&drawn).expect("a field");
    let made = drawn.ops.len();
    let fired = typed(binding, "Oats");
    assert!(sends(&view, drawn.nonce, made, &fired).is_ok());
    assert!(sends(&view, drawn.nonce, made - 1, &fired).is_err());
    assert!(sends(&view, drawn.nonce - 1, made, &fired).is_err());
    assert!(sends(&view, drawn.nonce, made, &typed(9, "Oats")).is_err());

    let back = view.put_back(&fired).expect("the field is said again");
    assert_eq!(field(&back), Some((binding, Some("Milk".into()))));
}

/// A command the branch takes otherwise than the view sends it.
#[dialog_common::test]
async fn it_refuses_a_command_that_is_not_what_its_concept_says() {
    let (stack, env) = holding(TODO).await;
    run(&stack, CARD, &env).await.expect("it lands");
    let mut view = View::new(stack.clone(), of("app.todo/title", Some("todo:1")));
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    let (binding, _) = field(&drawn).expect("a field");
    let fired = Fired {
        binding,
        data: vec![Datum::Boolean(true)],
        command: None,
    };
    let command = sends(&view, drawn.nonce, drawn.ops.len(), &fired);
    let head = stack.head();
    let refused = Document::send(&stack, command.expect("a command"), &env).await;
    let said = refusals(refused.err().expect("a flag is no title"));
    assert!(said[0].message.contains("title"), "{}", said[0].message);
    assert_eq!(stack.head(), head);
}

/// Each view of the library can be asked for as a page asks for it, by a
/// policy that is the page's.
#[dialog_common::test]
async fn it_draws_each_view_of_the_library() {
    use tonk_library::{PROFILE, SPACE, document};
    let mut undrawn = Vec::new();
    // What a space takes in later, over what it starts from.
    let later = [
        "notebook.clj",
        "prose-editor.clj",
        "table.clj",
        "tree-inspector.clj",
        "version-control.clj",
    ];
    let later: Vec<&str> = SPACE.iter().copied().chain(later).collect();
    for documents in [&later, PROFILE] {
        let texts = documents.iter().filter_map(|path| document(path));
        let text = texts.collect::<Vec<_>>().join("\n");
        let (stack, env) = holding(&text).await;
        let relations = text.lines().filter_map(|line| {
            let view = line.strip_suffix(" :as {:html any})")?;
            let (_, relation) = view.split_once(" :the ")?;
            let (model, view) = relation.split_once(".view/")?;
            let (domain, name) = model.rsplit_once('.')?;
            Some((format!("{domain}/{name}"), view.to_owned()))
        });
        let (mut drawn, mut lacking) = (0, 0);
        for (model, view) in relations {
            let entity = Some("todo:1".parse().expect("an entity"));
            let ask = Ask {
                entity: entity.filter(|_| view != "directory"),
                model: model.clone(),
                view: Some(view.clone()),
                relation: None,
                why: true,
            };
            let mut kept = View::new(stack.clone(), ask);
            let frame = kept.step(false, &env).await.expect("it steps");
            match frame {
                Some(Frame::Ops(ops)) if ops.from == 0 => {
                    drawn += 1;
                    let why = kept.undrawn(&env).await.expect("it says why");
                    if let Some(Frame::Undrawn { undrawn }) = why {
                        let nothing = |lack: &Lack| lack.why.starts_with("nothing says");
                        assert!(undrawn.lacks.iter().all(nothing), "{undrawn:?}");
                        lacking += usize::from(!undrawn.lacks.is_empty());
                    }
                }
                other => undrawn.push(format!("{model} {view}: {other:?}")),
            }
        }
        assert!(drawn > 10, "{drawn}");
        assert!(lacking > 10, "{lacking}");
    }
    assert!(undrawn.is_empty(), "{}", undrawn.join("\n"));
}

/// With no space there is nothing where the list of them stands, so that the
/// page says there are none, and the first one brings the list.
#[dialog_common::test]
async fn it_draws_no_list_of_spaces_where_there_is_none() {
    use tonk_library::{PROFILE, document};
    let texts = PROFILE.iter().filter_map(|path| document(path));
    let (stack, env) = holding(&texts.collect::<Vec<_>>().join("\n")).await;
    let ask = Ask {
        view: None,
        ..of("xyz.tonk/space", None)
    };
    let mut view = View::new(stack.clone(), ask);
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    assert_eq!(drawn.ops.len(), 1, "nothing but the beginning: {drawn:?}");

    let first = "(assert (space:1 :space/subject space:1))";
    run(&stack, first, &env).await.expect("it lands");
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    let lists = drawn.ops.iter().filter(|op| {
        matches!(op, WireOp::Create { node: HtmlNode::Element { tag, .. }, .. } if *tag == "hub-collection")
    });
    assert_eq!(lists.count(), 1);
}

/// A list that others write to is often ahead of the page. A click counts
/// unless what it sends is what changed, and then nothing on the page needs
/// to have changed for it to be refused.
#[dialog_common::test]
async fn it_takes_a_late_event_unless_what_it_sends_changed() {
    let (stack, env) = holding(TODO).await;
    let copy = r#"(concept :todo-view/ui :the app.todo.title.view/ui :as {:html any})
(concept :todo/size :the app.todo/size :as integer)
(view/html (?this :todo-view/ui ?view)
  (?this :todo/title ?title)
  (?this :todo/size ?size)
  (?view = [:label [:button {:onclick (:todo/add! {:title ?title})} "Copy"] [:i ?size]]))
(assert (todo:1 :todo/title "Milk" :todo/size 1))"#;
    run(&stack, copy, &env).await.expect("it lands");
    let mut view = View::new(stack.clone(), of("app.todo/title", Some("todo:1")));
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    let applied = drawn.ops.len();
    let (binding, _) = field(&drawn).expect("a button");
    let fired = Fired {
        binding,
        data: Vec::new(),
        command: None,
    };

    run(&stack, "(assert (todo:1 :todo/size 2))", &env)
        .await
        .expect("it lands");
    let other = ops(view.step(false, &env).await.expect("it steps"));
    assert_eq!(texts(&other), ["2"]);
    assert!(sends(&view, drawn.nonce, applied, &fired).is_ok());

    run(
        &stack,
        r#"(assert (todo:1 :todo/title "Oats" :todo/size 3))"#,
        &env,
    )
    .await
    .expect("it lands");
    let both = ops(view.step(false, &env).await.expect("it steps"));
    assert_eq!(texts(&both), ["3"], "the page is not told of the title");
    let made = both.from + both.ops.len();
    assert!(sends(&view, drawn.nonce, applied, &fired).is_err());
    assert!(sends(&view, drawn.nonce, both.from, &fired).is_err());
    let now = sends(&view, drawn.nonce, made, &fired).expect("a command");
    assert!(now.to_string().contains("Oats"), "{now}");
    assert!(sends(&view, drawn.nonce, made + 1, &fired).is_err());
}

/// An edit made while a browser had stopped the worker is sent to the next
/// one, which draws the view under other numbers: it is the same command on
/// the same record, or none.
#[dialog_common::test]
async fn it_takes_an_event_that_waited_by_what_it_posts() {
    let (stack, env) = holding(TODO).await;
    // The button names the title, so it is of that title alone.
    let card = CARD.replace(
        "[:span ?title]",
        "[:button {:onclick (:todo/add! {:title ?title})} \"Copy\"]",
    );
    run(&stack, &card, &env).await.expect("it lands");
    let binding = |ops: &Ops, tag: &str| {
        ops.ops.iter().find_map(|op| match op {
            WireOp::Create {
                node: HtmlNode::Element {
                    tag: of, events, ..
                },
                ..
            } if of == tag => events.first().cloned(),
            _ => None,
        })
    };
    let ask = || of("app.todo/title", Some("todo:1"));
    let mut before = View::new(stack.clone(), ask());
    let drawn = ops(before.step(false, &env).await.expect("it steps"));
    let fired = |tag: &str, data: Vec<Datum>| {
        let binding = binding(&drawn, tag).expect("it listens");
        Fired {
            // Another's, or nobody's, in the next drawing.
            binding: binding.binding + 7,
            data,
            command: binding.command,
        }
    };
    let field = fired("input", vec![Datum::Text("Oats".into())]);
    let button = fired("button", Vec::new());
    drop(before);

    let mut next = View::new(stack.clone(), ask());
    let all = ops(next.step(false, &env).await.expect("it steps"));
    let waited = |next: &View, fired: &Fired| {
        next.command(&Event {
            nonce: all.nonce,
            after: 0,
            fired: fired.clone(),
            waited: true,
        })
    };
    let (meant, command) = waited(&next, &field).expect("the same field is there");
    let there = binding(&all, "input").expect("it listens").binding;
    assert_eq!(meant.binding, there);
    assert!(command.to_string().contains("Oats"), "{command}");
    assert!(waited(&next, &button).is_ok());
    // One that says a number alone is of nobody here, though the number is.
    let unsaid = Fired {
        binding: there,
        command: None,
        ..field.clone()
    };
    assert!(waited(&next, &unsaid).is_err());

    // The button would add another title than the person saw.
    let told = r#"(assert (todo:1 :todo/title "Tea"))"#;
    run(&stack, told, &env).await.expect("it lands");
    ops(next.step(false, &env).await.expect("it steps"));
    assert!(waited(&next, &button).is_err());
    assert!(waited(&next, &field).is_ok());

    // The record is gone, and no other is written in its place.
    let gone = r#"(retract (todo:1 :todo/title "Tea"))"#;
    run(&stack, gone, &env).await.expect("it lands");
    ops(next.step(false, &env).await.expect("it steps"));
    assert!(waited(&next, &field).is_err());
}

/// `/item` lists what the space has of a concept nobody drew a directory of.
#[dialog_common::test]
async fn it_lists_a_concept_that_has_no_directory() {
    let (stack, env) = holding(TODO).await;
    let ask = Ask {
        view: None,
        ..of("app.todo/title", None)
    };
    let mut view = View::new(stack.clone(), ask);
    let listed = |ops: &Ops| {
        let said = serde_json::to_string(&ops.ops).unwrap();
        said.matches("\"tonk-display\"").count()
    };
    let drawn = ops(view.step(false, &env).await.expect("it steps"));
    assert!(drawn.default);
    let before = listed(&drawn);
    run(&stack, r#"(assert (todo:9 :todo/title "Rye"))"#, &env)
        .await
        .expect("it lands");
    let more = ops(view.step(false, &env).await.expect("it steps"));
    assert_eq!((before, listed(&more), more.default), (0, 1, false));

    let own = r#"(concept :title-view/directory :the app.todo.title.view/directory :as {:html any})
(view/html (page:titles :title-view/directory ?view) (?view = [:p "All"]))"#;
    run(&stack, own, &env).await.expect("it lands");
    let drawn = ops(view.step(true, &env).await.expect("it steps"));
    assert_eq!((texts(&drawn), drawn.default), (vec!["All"], false));
}
