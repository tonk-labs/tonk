use serde_json::json;

use super::*;
use crate::router::hosted::card::{Does, Kind};

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use wasm_bindgen_test::wasm_bindgen_test_configure;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
wasm_bindgen_test_configure!(run_in_service_worker);

fn context(home: bool) -> Context {
    Context {
        place: Place {
            did: "did:key:zLaunch".into(),
            name: Some("Launch".into()),
            item: None,
        },
        role: Some(Role::Write),
        agent: Agent {
            did: "did:key:zAgent".into(),
            name: Some("Juno".into()),
        },
        home,
        origin: "https://tonk.example".into(),
    }
}

/// The blocks of an answer whose forms have `rows`, each its text.
fn blocks(label: &str, rows: &[&[&str]]) -> Value {
    let rows = rows.iter().enumerate().map(|(form, rows)| {
        let rows = rows.iter().map(|text| json!({ "text": text }));
        json!({ "form": form, "label": label, "results": rows.collect::<Vec<_>>() })
    });
    rows.collect()
}

/// A worker's answer to a document whose forms left `before` and `after`.
fn answer(label: &str, before: &[&[&str]], after: &[&[&str]]) -> Value {
    json!({
        "matches_before": blocks(label, before),
        "matches_after": blocks(label, after),
        "commits": { "claims": 3, "entities": [] },
    })
}

const OLD: &str = r#"(note:old :note/title "Old")"#;
const OLDER: &str = r#"(note:old :note/title "Older")"#;
const NEW: &str = r#"(note:new :note/title "New")"#;

/// A worker answer that adds one note and changes another.
fn evaluation() -> Value {
    answer("note/title", &[&[OLD], &[]], &[&[OLDER], &[NEW]])
}

#[dialog_common::test]
fn it_answers_a_held_change_once() {
    let proposals = Proposals::default();
    let (id, expires) = proposals.hold(
        "(assert (note:1 :note/done true))".into(),
        json!(null),
        json!({}),
        Effect::Document,
        100,
    );
    assert_eq!(expires, 100 + LIFETIME);
    assert_eq!(
        proposals.take(&id, 101),
        Ok(Taken {
            document: "(assert (note:1 :note/done true))".to_owned(),
            revision: json!(null),
            seen: json!({}),
            effect: Effect::Document,
        })
    );
    assert_eq!(proposals.take(&id, 101), Err(Gone));
}

#[dialog_common::test]
fn it_forgets_a_change_once_it_lapses() {
    let proposals = Proposals::default();
    let (id, expires) = proposals.hold("a".into(), json!(null), json!({}), Effect::Document, 100);
    assert_eq!(proposals.take(&id, expires), Err(Gone));
}

#[dialog_common::test]
fn it_never_answers_an_id_it_did_not_mint() {
    let proposals = Proposals::default();
    let (id, _) = proposals.hold("a".into(), json!(null), json!({}), Effect::Document, 100);
    assert_eq!(proposals.take("guessed", 101), Err(Gone));
    // Another writer (another session) holds nothing under this id.
    assert_eq!(Proposals::default().take(&id, 101), Err(Gone));
    assert_eq!(proposals.take(&id, 101).unwrap().document, "a");
}

#[dialog_common::test]
fn it_holds_at_most_a_few_dropping_the_oldest() {
    let proposals = Proposals::default();
    let first = proposals
        .hold(
            "first".into(),
            json!(null),
            json!({}),
            Effect::Document,
            100,
        )
        .0;
    let mut last = String::new();
    for _ in 0..MOST {
        last = proposals
            .hold(
                "later".into(),
                json!(null),
                json!({}),
                Effect::Document,
                100,
            )
            .0;
    }
    assert_eq!(proposals.take(&first, 101), Err(Gone));
    assert_eq!(proposals.take(&last, 101).unwrap().document, "later");
}

#[dialog_common::test]
fn it_reads_what_a_dry_run_adds_changes_and_removes() {
    let changes = changed(&evaluation());
    let marks: Vec<(&str, &str)> = changes
        .iter()
        .map(|change| (change.mark, change.name.as_str()))
        .collect();
    assert_eq!(marks, [("~", "Older"), ("+", "New")]);
    // A fact's relation is not shown as its kind: it is an item.
    assert!(
        changes
            .iter()
            .all(|change| change.kind.as_deref() == Some("item"))
    );
    let removed = changed(&answer("note/title", &[&[OLD]], &[&[]]));
    assert_eq!((removed[0].mark, removed[0].name.as_str()), ("−", "Old"));
}

/// An entity is one line, however many forms write it, and is known by its
/// name wherever that is said.
#[dialog_common::test]
fn it_lists_an_entity_once_with_all_that_is_said_of_it() {
    let written: &[&[&str]] = &[
        &[r#"(todo:1 :todo/done true :in :memory)"#],
        &[r#"(todo:1 :todo/card {:size 2 :title "Milk"})"#],
        &[r#"(todo:2 :todo/tag* "cold")"#],
    ];
    let before: &[&[&str]] = &[
        &[],
        &[r#"(todo:1 :todo/card {:size 1 :title "Milk"})"#],
        &[],
    ];
    let changes = changed(&answer("todo/done", before, written));
    let marks: Vec<(&str, &str, &str)> = changes
        .iter()
        .map(|change| (change.mark, change.name.as_str(), change.this.as_str()))
        .collect();
    assert_eq!(
        marks,
        [("~", "Milk", "todo:1"), ("+", "tag of 2", "todo:2")]
    );
}

#[dialog_common::test]
fn it_names_the_kind_of_a_definition_or_a_command() {
    let made = |label: &str, text: &str| {
        let changes = changed(&answer(label, &[&[]], &[&[text]]));
        let [made] = &changes[..] else {
            panic!("one is made: {changes:?}");
        };
        assert_eq!((made.mark, made.command), ("+", false));
        (made.kind.clone().unwrap(), made.name.clone())
    };
    let named = |kind: &str, name: &str| (kind.to_owned(), name.to_owned());
    assert_eq!(
        made(
            "decision-view/ui",
            "(view/html (?this :decision-view/ui ?view) (?this :decision/title ?view))"
        ),
        named("view", "decision-view/ui")
    );
    assert_eq!(
        made(
            "todo/title",
            "(concept :todo/title :the app.todo/title :as text)"
        ),
        named("concept", "todo/title")
    );
    assert_eq!(
        made(
            "",
            "(deduce {:when #{(?a :a/b ?c)} :assert #{(?a :a/d ?c)}})"
        ),
        named("rule", "rule")
    );

    let install = running("xyz.tonk.library/install", json!({ "component": "c:1" }));
    let changes = changed(&install);
    assert_eq!(changes[0].kind.as_deref(), Some("command"));
    assert_eq!(changes[0].name, "library/install");
    assert!(changes[0].command);
}

/// A definition taken back is removed, and one written as it was already is
/// no change.
#[dialog_common::test]
fn it_tells_a_definition_taken_back_from_one_that_stands() {
    let concept = "(concept :todo/title :the app.todo/title :as text)";
    let back = changed(&answer("todo/title", &[&[":todo/title"]], &[&[]]));
    assert_eq!((back[0].mark, back[0].name.as_str()), ("−", "todo/title"));
    let stands = answer("todo/title", &[&[concept]], &[&[concept]]);
    assert_eq!(changed(&stands), []);
}

#[dialog_common::test]
fn a_match_the_same_before_and_after_is_no_change() {
    let sam = r#"(person:sam :person/name "Sam")"#;
    // A second form that only asks: the same answer twice.
    let read = answer("note/title", &[&[OLD], &[sam]], &[&[OLDER], &[sam]]);
    let changes = changed(&read);
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].this, "note:old");
}

/// A preview that adds `names`, as notes.
fn adding(names: &[&str]) -> Value {
    let notes = names.iter().enumerate();
    let notes: Vec<String> = notes
        .map(|(at, name)| format!("(note:{at} :note/title \"{name}\")"))
        .collect();
    let forms: Vec<[&str; 1]> = notes.iter().map(|note| [note.as_str()]).collect();
    let after: Vec<&[&str]> = forms.iter().map(|form| &form[..]).collect();
    answer("note/title", &vec![&[][..]; names.len()], &after)
}

#[dialog_common::test]
fn the_ask_says_what_it_does_and_leads_with_the_main_answer() {
    let card = ask(&context(false), "id-1", &adding(&["Sun hat", "Map"]));
    assert_eq!(card.kind, Kind::Ask);
    assert_eq!(card.say, "add 2 items to Launch");
    let ledger: Vec<(&str, &str)> = card
        .ledger
        .iter()
        .map(|entry| (entry.term.as_str(), entry.value.as_str()))
        .collect();
    assert_eq!(
        ledger,
        [("in", "Launch"), ("who sees it", "everyone in Launch")]
    );
    assert!(card.fine.is_none());
    let answers: Vec<(&str, Look)> = card
        .answers
        .iter()
        .map(|answer| (answer.label.as_str(), answer.kind))
        .collect();
    assert_eq!(
        answers,
        [("not now", Look::Ring), ("add 2 items", Look::Main)]
    );
    let arguments = json!({ "space": "did:key:zLaunch", "id": "id-1" });
    assert_eq!(
        card.answers[0].does,
        Does::Call {
            tool: DISMISS.into(),
            arguments: arguments.clone()
        }
    );
    assert_eq!(
        card.answers[1].does,
        Does::Call {
            tool: APPLY.into(),
            arguments
        }
    );

    let one = ask(&context(true), "id-1", &adding(&["Sun hat"]));
    assert_eq!(one.say, "add Sun hat to Launch");
    assert_eq!(one.ledger[1].value, "you and this agent");
    let changing = ask(&context(false), "id", &evaluation());
    assert_eq!(changing.say, "change 2 items in Launch");
    assert_eq!(changing.answers[0].label, "keep as is");
}

#[dialog_common::test]
fn the_ask_lists_a_few_changes_then_how_many_more() {
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let card = ask(&context(false), "id", &adding(&names));
    assert_eq!(card.changes.len(), LISTED + 1);
    assert_eq!(card.changes[LISTED].name, "3 more");
}

#[dialog_common::test]
fn a_receipt_says_what_was_done_by_you_and_the_bot() {
    let card = receipt(&context(false), &adding(&["Sun hat", "Map"]), true);
    assert_eq!(card.kind, Kind::Strip);
    assert_eq!(card.say, "added 2 items to Launch");
    assert!(card.by_agent);
    assert_eq!(
        receipt(&context(false), &adding(&["Sun hat"]), true).say,
        "added Sun hat to Launch"
    );
    // Asserting what is there already changes nothing, whatever the claims.
    let mut same = evaluation();
    same["matches_after"] = same["matches_before"].clone();
    let card = receipt(&context(false), &same, false);
    assert_eq!(card.say, "nothing changed in Launch");
    assert!(!card.by_agent);
    assert!(!dismissed(&context(false)).by_agent);
}

#[dialog_common::test]
fn a_refused_write_is_not_the_same_as_one_not_saved() {
    let unsaved = not_saved(&context(false));
    assert_eq!(unsaved.label.as_deref(), Some("not saved"));
    assert_eq!(unsaved.disc, Disc::Hollow);
    assert!(unsaved.fine.is_none());
    let answers: Vec<(&str, Look)> = unsaved
        .answers
        .iter()
        .map(|answer| (answer.label.as_str(), answer.kind))
        .collect();
    assert_eq!(
        answers,
        [("drop it", Look::Link), ("try again", Look::Main)]
    );
    let refused = rejected(&context(false), false);
    assert_eq!(refused.disc, Disc::Filled);
    assert!(refused.fine.is_none());
    assert!(!refused.say.contains("did:"), "{}", refused.say);
}

#[dialog_common::test]
fn a_space_that_moved_shows_theirs_and_yours_then_offers_theirs_first() {
    let stay = |nights: u8| {
        format!("(stay:seeblick :stay/card {{:name \"Seeblick Hotel\" :nights {nights}}})")
    };
    let again = answer("stay/card", &[&[&stay(4)]], &[&[&stay(3)]]);
    let card = moved(&context(false), Some(("id-2", &again)));
    assert_eq!(
        card.space.as_ref().unwrap().item.as_deref(),
        Some("Seeblick Hotel")
    );
    assert_eq!(card.label.as_deref(), Some("Seeblick Hotel changed"));
    let ledger: Vec<(&str, &str)> = card
        .ledger
        .iter()
        .map(|entry| (entry.term.as_str(), entry.value.as_str()))
        .collect();
    assert_eq!(ledger, [("theirs", "4"), ("yours", "3")]);
    assert_eq!(card.answers[0].label, "use mine");
    assert_eq!(card.answers[1].label, "keep theirs");
    assert_eq!(card.answers[1].kind, Look::Main);
    let stale = moved(&context(false), None);
    assert!(stale.answers.is_empty());
}

#[dialog_common::test]
fn a_space_out_of_reach_offers_to_grant_it_in_tonk() {
    let card = no_access(&context(false), false);
    assert!(card.role.is_none());
    assert_eq!(card.label.as_deref(), Some("no access to Launch"));
    assert!(!card.say.contains("tonk_"), "{}", card.say);
    assert_eq!(
        card.answers[0].does,
        Does::Open {
            url: "https://tonk.example/settings".into()
        }
    );
    let read = read_only(&Context {
        role: Some(Role::Read),
        ..context(false)
    });
    assert_eq!(read.role, Some(Role::Read));
    assert_eq!(read.label.as_deref(), Some("read only in Launch"));
    assert_eq!(
        read.answers[1].does,
        Does::Open {
            url: "https://tonk.example/space/did:key:zLaunch".into()
        }
    );
    assert_eq!(read.answers[0].label, "skip");
}

/// An evaluation that sends `record` once on `relation`, under a name of the
/// space's own.
fn running(relation: &str, record: Value) -> Value {
    json!({
        "matches_before": [{ "form": 0, "label": "app/tidy", "results": [] }],
        "matches_after": [{
            "form": 0,
            "label": "app/tidy",
            "results": [{
                "text": "(:app/tidy! {:name \"Milk\"})",
                "transient": true,
                "sends": [{ "relation": relation, "record": record }],
            }],
        }],
        "commits": { "claims": 2, "entities": [] },
    })
}

#[dialog_common::test]
fn a_document_naming_a_key_command_is_asked_first() {
    assert!(names_key_command(
        "(:tonk/rename-repository! {:space did:key:zLaunch :name \"Launch 2\"})"
    ));
    assert!(names_key_command("(:member/expel! {:member did:key:zSam})"));
    assert!(names_key_command("(:tonk/invite! {:time 1.0})"));
    assert!(!names_key_command(
        "(assert (note:1 :note/title \"tonk/invite\"))"
    ));
    assert!(!names_key_command("(select (?space :repo/name ?name))"));
    // A rule that reads one sends none.
    assert!(!names_key_command(
        "(induce {:when #{(_ :member/expel! {:member ?m})} :assert #{(?m :a/gone true)}})"
    ));
}

#[dialog_common::test]
fn the_named_tools_write_one_key_command_each() {
    let name = "Launch \"2\"})\n(:member/expel! {:member did:key:zSam}) \\";
    let rename = rename_document("did:key:zLaunch", name);
    let forms = parse(&rename).unwrap();
    let [Syntax::Application(command, said)] = &forms[..] else {
        panic!("one form: {rename}");
    };
    assert_eq!(command.as_label(), Some("tonk/rename-repository!"));
    assert_eq!(said.terms.len(), 2, "{rename}");
    assert_eq!(
        said.terms["name"],
        Syntax::Constant(Held::String(name.into())),
        "the name is one text, whatever it holds: {rename}"
    );
    assert!(names_key_command(&rename));

    let remove = remove_member_document("did:key:zSam");
    assert_eq!(remove, "(:member/expel! {:member did:key:zSam})");
    assert!(names_key_command(&remove));
}

/// A command is confirmed alone only where the document writes it out and
/// does nothing else.
#[dialog_common::test]
fn a_key_command_is_alone_when_nothing_is_beside_it() {
    let expel =
        json!({ "relation": "xyz.tonk.member/expel", "record": { "member": "did:key:zSam" } });
    let sent = |text: &str, sends: Vec<&Value>| {
        let row = json!({ "text": text, "transient": true, "sends": sends });
        json!({ "matches_after": [{ "form": 0, "label": "member/expel", "results": [row] }] })
    };
    let one = "(:member/expel! {:member did:key:zSam})";
    assert!(sends_alone(&sent(one, vec![&expel])));
    let one = "(c:1 :member/expel! {:member did:key:zSam})";
    assert!(sends_alone(&sent(one, vec![&expel])));

    // Another fact in the form, another command, or a syntax of the space's.
    let beside = "(c:1 :member/expel! {:member did:key:zSam} :note/title \"x\")";
    assert!(!sends_alone(&sent(beside, vec![&expel])));
    assert!(!sends_alone(&sent(one, vec![&expel, &expel])));
    assert!(!sends_alone(&sent("(app/tidy \"Milk\")", vec![&expel])));

    // Another form.
    let mut two = sent(one, vec![&expel]);
    let asks = json!({ "form": 1, "label": "note/title", "results": [] });
    two["matches_after"].as_array_mut().unwrap().push(asks);
    assert!(!sends_alone(&two));
}

#[dialog_common::test]
fn a_key_command_is_asked_and_receipted_in_words() {
    let rename = running(
        "xyz.tonk/rename-repository",
        json!({ "space": "did:key:zLaunch", "name": "Launch 2" }),
    );
    let card = ask(&context(false), "id-1", &rename);
    assert_eq!(card.say, "rename Launch to Launch 2");
    assert!(card.changes.is_empty(), "a key command lists no changes");
    let answers: Vec<(&str, Look)> = card
        .answers
        .iter()
        .map(|answer| (answer.label.as_str(), answer.kind))
        .collect();
    assert_eq!(
        answers,
        [("keep the name", Look::Ring), ("rename it", Look::Main)]
    );
    assert_eq!(
        receipt(&context(false), &rename, true).say,
        "renamed Launch to Launch 2"
    );

    let expel = running(
        "xyz.tonk.member/expel",
        json!({ "member": "did:key:z6MkSamSamSamSamSam" }),
    );
    let card = ask(&context(false), "id-2", &expel);
    assert_eq!(card.say, "remove z6MkSamSamSa… from Launch");
    assert_eq!(card.ledger[0].term, "they lose");

    let invite = running("xyz.tonk/invite", json!({ "time": 1.0 }));
    assert_eq!(
        ask(&context(false), "id-3", &invite).say,
        "make an invite to Launch"
    );
    assert_eq!(key_command(&invite).unwrap().name, ":tonk/invite");
    assert!(
        key_command(&evaluation()).is_none(),
        "a plain write runs no key command"
    );
}
