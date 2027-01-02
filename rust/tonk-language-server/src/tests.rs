//! The server as a client sees it: messages in, messages out, over a branch
//! that holds something.

use async_trait::async_trait;
use dialog_common::{ConditionalSend, ConditionalSync};
use dialog_notation::apply::Writer;
use dialog_notation::{Analyzer, apply, check_on};
use dialog_peer::helpers::{test_repo, test_session_with_peer};
use dialog_repository::Branch;
use serde_json::{Value, json};

use crate::words::{CONSTRAINTS, FORMS, TYPES, formulas};
use crate::{EnvProvider, NoEnv, Opened, Repo, Server};

/// Refcounted handle to a value that may not be `Send + Sync` on wasm.
#[cfg(not(target_arch = "wasm32"))]
type Rc<T> = std::sync::Arc<T>;
#[cfg(target_arch = "wasm32")]
type Rc<T> = std::rc::Rc<T>;

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const URI: &str = "tonk-buffer:///did:key:zAlice/main/scratch-0";

/// What the branch of most tests holds.
const LIBRARY: &str = r#"
(concept :todo/title @description "What is to be done." :the app.todo/title :as text)
(concept :todo/done :the app.todo/done :as boolean)
(concept :todo/state :the app.todo/state :as #[:open :closed])
(concept :todo/notes :the app.todo.notes :as {text text})
; One thing to do.
(concept :todo/card :the app.todo/card :as
  {:title text :due (option text) :by entity})
"#;

struct Env<Op> {
    operator: Rc<Op>,
    branch: Branch,
}

impl<Op: Writer> Opened for Env<Op> {
    type Env = Op;

    fn branch(&self) -> &Branch {
        &self.branch
    }

    fn env(&self) -> &Op {
        &self.operator
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<Op: Writer + ConditionalSend + ConditionalSync> EnvProvider for Env<Op> {
    type Opened = Env<Op>;

    async fn open(&self, _repo: &Repo, _branch: &str) -> Option<Self::Opened> {
        Some(Env {
            operator: self.operator.clone(),
            branch: self.branch.clone(),
        })
    }
}

/// A new branch, holding what `text` says.
async fn holding(text: &str) -> Env<impl Writer> {
    let (operator, peer) = test_session_with_peer().await;
    let repo = test_repo(&operator, &peer).await;
    let branch = repo
        .branch("main")
        .open()
        .perform(&operator)
        .await
        .expect("the branch opens");
    let mut analyzer = Analyzer::new().expect("dialog reads its own forms");
    let checked = check_on(&analyzer, &branch, text, &operator)
        .await
        .expect("the branch is read");
    assert_eq!(checked.refusals().count(), 0, "{:?}", checked.diagnostics());
    apply(&mut analyzer, &branch, &checked, &operator)
        .await
        .expect("the document lands");
    Env {
        operator: Rc::new(operator),
        branch,
    }
}

fn server() -> Server {
    Server::new().expect("dialog reads its own forms")
}

async fn send(server: &mut Server, message: Value, env: &impl EnvProvider) -> Option<Value> {
    let bytes = serde_json::to_vec(&message).expect("a message serializes");
    let reply = server.handle_message(&bytes, env).await?;
    Some(serde_json::from_slice(&reply).expect("a reply is JSON"))
}

async fn open(server: &mut Server, text: &str, env: &impl EnvProvider) -> Value {
    let opened = json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": { "textDocument": {
            "uri": URI, "languageId": "dialog", "version": 7, "text": text,
        }}
    });
    assert!(send(server, opened, env).await.is_none());
    let mut said = server.take_outbound();
    assert_eq!(said.len(), 1, "each text is answered once");
    serde_json::to_value(said.remove(0)).expect("a notification serializes")["params"].clone()
}

/// What is said of `text`: of each, the severity, where, and the message.
async fn said(text: &str, env: &impl EnvProvider) -> Vec<(u64, String, String)> {
    let params = open(&mut server(), text, env).await;
    let each = params["diagnostics"].as_array().expect("a list").iter();
    each.map(|said| {
        let at = |end: &str| {
            let point = &said["range"][end];
            format!("{}:{}", point["line"], point["character"])
        };
        (
            said["severity"].as_u64().expect("a severity"),
            format!("{}-{}", at("start"), at("end")),
            said["message"].as_str().expect("a message").to_string(),
        )
    })
    .collect()
}

/// Ask `method` of `text` where a `|` is in it.
async fn ask(method: &str, marked: &str, env: &impl EnvProvider) -> Value {
    let (before, after) = marked.split_once('|').expect("a cursor");
    let line = before.rsplit('\n').next().unwrap_or_default();
    let mut server = server();
    open(&mut server, &format!("{before}{after}"), env).await;
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": method,
        "params": {
            "textDocument": { "uri": URI },
            "position": {
                "line": before.matches('\n').count(),
                "character": line.encode_utf16().count(),
            },
        }
    });
    let reply = send(&mut server, request, env).await.expect("a reply");
    reply["result"].clone()
}

async fn offered(marked: &str, env: &impl EnvProvider) -> Vec<Value> {
    let result = ask("textDocument/completion", marked, env).await;
    result["items"].as_array().expect("a list").clone()
}

async fn labels(marked: &str, env: &impl EnvProvider) -> Vec<String> {
    let mut items = offered(marked, env).await;
    items.sort_by_key(|item| item["sortText"].as_str().unwrap_or_default().to_string());
    let labels = items.iter().filter_map(|item| item["label"].as_str());
    labels.map(ToString::to_string).collect()
}

/// `marked` as it reads once its one completion `label` is taken.
async fn taken(marked: &str, label: &str, env: &impl EnvProvider) -> String {
    let items = offered(marked, env).await;
    let item = items.iter().find(|item| item["label"] == label);
    let edit = &item.unwrap_or_else(|| panic!("{label} in {items:?}"))["textEdit"];
    let text = marked.replacen('|', "", 1);
    let units: Vec<u16> = text.encode_utf16().collect();
    let at = |end: &str| {
        assert_eq!(edit["range"][end]["line"], 0, "one line is asked of");
        edit["range"][end]["character"].as_u64().expect("a column") as usize
    };
    let mut made = units[..at("start")].to_vec();
    made.extend(edit["newText"].as_str().expect("a text").encode_utf16());
    made.extend(&units[at("end")..]);
    String::from_utf16(&made).expect("whole characters")
}

async fn hovered(marked: &str, env: &impl EnvProvider) -> Option<String> {
    let result = ask("textDocument/hover", marked, env).await;
    result["contents"]["value"]
        .as_str()
        .map(ToString::to_string)
}

#[dialog_common::test]
async fn it_says_what_it_can_do() {
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "processId": null, "rootUri": null, "capabilities": {} }
    });
    let reply = send(&mut server(), request, &NoEnv).await.expect("a reply");
    let able = &reply["result"]["capabilities"];
    assert_eq!(able["positionEncoding"], "utf-16");
    assert_eq!(able["hoverProvider"], true);
    assert_eq!(
        able["completionProvider"]["triggerCharacters"],
        json!(["(", ":", "?", "/"])
    );
}

#[dialog_common::test]
async fn it_says_nothing_of_a_sound_document_and_echoes_its_version() {
    let env = holding(LIBRARY).await;
    let text = "(select (?t :todo/title ?title))";
    let params = open(&mut server(), text, &env).await;
    assert_eq!(params["diagnostics"], json!([]));
    assert_eq!(params["version"], 7);
    assert_eq!(params["uri"], URI);
}

#[dialog_common::test]
async fn it_answers_a_change_with_the_version_of_the_change() {
    let mut server = server();
    open(&mut server, "(select", &NoEnv).await;
    let change = json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": { "uri": URI, "version": 8 },
            "contentChanges": [{ "text": "" }],
        }
    });
    send(&mut server, change, &NoEnv).await;
    let said = serde_json::to_value(server.take_outbound()).expect("serializes");
    assert_eq!(said[0]["params"]["version"], 8);
    assert_eq!(said[0]["params"]["diagnostics"], json!([]));
}

#[dialog_common::test]
async fn it_says_where_a_name_nothing_declares_is() {
    let env = holding(LIBRARY).await;
    let text = "(select (?t :todo/title ?x))\n(select (?t :todo/tilte ?x))";
    let said = said(text, &env).await;
    let [(1, at, message)] = said.as_slice() else {
        panic!("{said:?}");
    };
    assert!(message.contains(":todo/tilte"), "{message}");
    assert!(at.starts_with("1:"), "{at}");
}

/// A form that does not stand hides nothing that is wrong with another.
#[dialog_common::test]
async fn it_says_what_is_wrong_with_each_form() {
    let env = holding(LIBRARY).await;
    let text = "(assert (todo:1 :todo/title 5))\n(select (?t :todo/nothing ?x))\n(foo)";
    let said = said(text, &env).await;
    let lines: Vec<_> = said.iter().map(|(_, at, _)| &at[..2]).collect();
    assert_eq!(lines, ["0:", "1:", "2:"], "{said:?}");
}

/// The protocol counts UTF-16 units and dialog counts characters.
#[dialog_common::test]
async fn it_counts_columns_as_the_protocol_does() {
    let env = holding(LIBRARY).await;
    let plain = said("(assert (todo:1 :todo/title \"ab\" :todo/no 1))", &env).await;
    let astral = said("(assert (todo:1 :todo/title \"🍞🍞\" :todo/no 1))", &env).await;
    let column = |said: &[(u64, String, String)]| -> usize {
        let end = said[0].1.rsplit(':').next().expect("a column");
        end.parse().expect("a number")
    };
    assert_eq!(plain.len(), 1, "{plain:?}");
    assert_eq!(column(&astral), column(&plain) + 2, "{astral:?}");
}

#[dialog_common::test]
async fn it_says_where_a_form_is_left_open() {
    let said = said("(select (?t :todo/title ?x)", &NoEnv).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, 1);
}

/// With no branch nothing knows what a name is, so none is said to be
/// missing.
#[dialog_common::test]
async fn it_does_not_call_a_name_missing_without_a_branch() {
    let said = said("(select (?t :todo/title ?x))", &NoEnv).await;
    assert_eq!(said, []);
}

/// A view is checked for the page it is drawn on.
#[dialog_common::test]
async fn it_checks_a_view_as_html() {
    let env = holding(LIBRARY).await;
    let view = |markup: &str| format!("(view/html (?t :todo/view {markup}) (?t :todo/title ?x))");
    assert_eq!(said(&view("[:li ?x]"), &env).await, []);
    let refused = said(&view("[:script ?x]"), &env).await;
    assert!(!refused.is_empty());
}

#[dialog_common::test]
async fn it_offers_forms_where_one_starts() {
    let env = holding(LIBRARY).await;
    assert_eq!(
        labels("(|)", &env).await,
        [
            "assert",
            "concept",
            "retract",
            "rule",
            "select",
            "uninstall",
            "view/html"
        ]
    );
    assert_eq!(labels("(sel|", &env).await, ["select"]);
    let inside = labels("(rule (|))", &env).await;
    assert!(inside.contains(&"deduce".to_string()), "{inside:?}");
    assert!(!inside.contains(&"concept".to_string()), "{inside:?}");
}

#[dialog_common::test]
async fn it_offers_the_relations_of_the_branch_and_of_the_document() {
    let env = holding(LIBRARY).await;
    let text = "(concept :todo/size :the app.todo/size :as natural)\n(select (?t :todo/|))";
    assert_eq!(
        labels(text, &env).await,
        [
            ":todo/card",
            ":todo/done",
            ":todo/notes",
            ":todo/size",
            ":todo/state",
            ":todo/title"
        ]
    );
    // One after another, of the same subject.
    let next = labels("(select (?t :todo/title ?x :todo/d|))", &env).await;
    assert_eq!(next, [":todo/done"]);
    // Where a value goes there is no relation.
    assert!(
        labels("(select (?t :todo/title :|))", &env)
            .await
            .is_empty()
    );
}

#[dialog_common::test]
async fn it_shows_the_type_and_the_comment_of_a_relation() {
    let env = holding(LIBRARY).await;
    let items = offered("(select (?t :todo/ti|))", &env).await;
    assert_eq!(items[0]["detail"], "text");
    assert_eq!(items[0]["documentation"], "What is to be done.");
}

/// The branch's rules read it, though the document holds none.
#[dialog_common::test]
async fn it_warns_only_of_a_command_no_rule_reads() {
    let env = holding(
        "(concept :todo/title :the app.todo/title :as text)
         (concept :todo/add :the app.todo/add :as {:title text})
         (concept :todo/drop :the app.todo/drop :as {:title text})
         (rule (?t :todo/add! {:title ?title}) (assert (?t :todo/title ?title)))",
    )
    .await;
    assert_eq!(said(r#"(:todo/add! {:title "milk"})"#, &env).await, []);
    let unread = said(r#"(:todo/drop! {:title "milk"})"#, &env).await;
    assert_eq!(unread.len(), 1, "{unread:?}");
    assert_eq!(unread[0].0, 2, "{unread:?}");
}

/// The client takes a word to end at a `/`, so the edit says what goes.
#[dialog_common::test]
async fn it_replaces_the_whole_word_typed_so_far() {
    let env = holding(LIBRARY).await;
    assert_eq!(
        taken("(select (?t :todo/ti|))", ":todo/title", &env).await,
        "(select (?t :todo/title))"
    );
    assert_eq!(
        taken(
            "(assert (todo:1 :todo/title \"🍞\" :todo/do|))",
            ":todo/done",
            &env
        )
        .await,
        "(assert (todo:1 :todo/title \"🍞\" :todo/done))"
    );
}

#[dialog_common::test]
async fn it_offers_the_members_of_a_record() {
    let env = holding(LIBRARY).await;
    assert_eq!(
        labels("(select (?t :todo/card {|}))", &env).await,
        [":by", ":due", ":title"]
    );
    assert_eq!(
        labels("(select (?t :todo/card {:title ?x :|}))", &env).await,
        [":by", ":due"]
    );
}

#[dialog_common::test]
async fn it_offers_what_dialog_computes() {
    let env = holding(LIBRARY).await;
    let offered = labels("(rule (deduce (?t :todo/done true)) (?x |))", &env).await;
    for name in [":todo/title", "math-sum", "tree-node", "<=", "coalesce"] {
        assert!(offered.contains(&name.to_string()), "{name}: {offered:?}");
    }
    assert_eq!(
        labels(
            "(select [?t ?y] (?t :todo/title ?x) ({:|} text-suffix ?y))",
            &env
        )
        .await,
        [":length", ":text"]
    );
    let cells = labels(
        "(select [?t ?x] (?t :todo/title ?x) (?t tree-node {:|}))",
        &env,
    )
    .await;
    assert!(cells.contains(&":kind".to_string()), "{cells:?}");
    assert!(!cells.contains(&":of".to_string()), "{cells:?}");
}

#[dialog_common::test]
async fn it_offers_the_variables_of_the_document() {
    let text = "(select [?t ?title] (?t :todo/title ?title) (?t :todo/done ?|)) ; ?not";
    assert_eq!(labels(text, &NoEnv).await, ["?t", "?title"]);
    // Not the one being typed.
    assert_eq!(labels("(select (?t :a/b ?ti|))", &NoEnv).await, [""; 0]);
}

#[dialog_common::test]
async fn it_offers_the_parts_of_a_concept() {
    assert_eq!(labels("(concept :a/b :|)", &NoEnv).await, [":as", ":the"]);
    let types = labels("(concept :a/b :the x.a/b :as |)", &NoEnv).await;
    assert!(types.contains(&"text".to_string()), "{types:?}");
    let member = labels("(concept :a/b :the x.a/b :as {:title te|})", &NoEnv).await;
    assert_eq!(member, ["text"]);
}

#[dialog_common::test]
async fn it_offers_nothing_in_a_text_or_a_comment() {
    let env = holding(LIBRARY).await;
    assert!(
        labels("(assert (a:1 :todo/title \"(se|\"))", &env)
            .await
            .is_empty()
    );
    assert!(labels("; (se|", &env).await.is_empty());
}

#[dialog_common::test]
async fn it_shows_a_concept_as_it_is_written() {
    let env = holding(LIBRARY).await;
    let shown = hovered("(select (?t :todo/ti|tle ?x))", &env).await;
    let shown = shown.expect("something is known");
    assert!(
        shown.contains("(concept :todo/title :the app.todo/title :as text)"),
        "{shown}"
    );
    assert!(shown.contains("What is to be done."), "{shown}");
    // Whichever channel a use of it names.
    assert!(
        hovered("(select (?t :todo/title|* ?x))", &env)
            .await
            .is_some()
    );
    // A stored type is written back as its concept wrote it.
    for (name, kind) in [
        ("state", "[:closed :open]"),
        ("notes", "{text text}"),
        ("card", "(option text)"),
    ] {
        let shown = hovered(&format!("(select (?t :todo/{name}| ?x))"), &env).await;
        let shown = shown.expect("something is known");
        assert!(shown.contains(kind), "{shown}");
    }
}

#[dialog_common::test]
async fn it_shows_a_member_and_a_word_of_dialogs_own() {
    let env = holding(LIBRARY).await;
    let member = hovered("(select (?t :todo/card {:du|e ?x}))", &env).await;
    let member = member.expect("something is known");
    assert!(member.contains(":due (option text)"), "{member}");
    assert!(member.contains(":todo/card"), "{member}");
    let form = hovered("(sel|ect (?t :todo/title ?x))", &env).await;
    assert!(form.expect("a form").contains("Asks for"));
    let kind = hovered("(concept :a/b :the x.a/b :as te|xt)", &env).await;
    assert!(kind.unwrap().contains("Milk"));

    let formula = hovered(
        "(select [?t ?n] (?t :todo/title ?x) (?x text-le|ngth ?n))",
        &env,
    )
    .await;
    assert!(
        formula
            .expect("a formula")
            .contains("(?of text-length ?is)")
    );
    assert_eq!(hovered("(select (?|t :todo/title ?x))", &env).await, None);
    assert_eq!(hovered("(select (?t :todo/no|ne ?x))", &env).await, None);
}

/// What the editor teaches is what the checker accepts: every example it
/// shows, checked.
#[dialog_common::test]
async fn it_shows_only_what_dialog_accepts() {
    let env = holding(
        "(concept :todo/title :the app.todo/title :as text)
         (concept :todo/done :the app.todo/done :as boolean)
         (concept :todo/open :the app.todo/open :as boolean)
         (concept :todo/titles :the app.todo/titles :as {:all any})
         (concept :todo/size :the app.todo/size :as {:items any})",
    )
    .await;
    for form in FORMS.iter().filter(|form| form.name != "uninstall") {
        let said = said(form.example, &env).await;
        assert!(
            said.iter().all(|(severity, ..)| *severity == 2),
            "{}: {said:?}",
            form.name
        );
    }
}

#[dialog_common::test]
async fn it_offers_only_types_dialog_has() {
    let env = holding("(concept :a/any :the x.a/any :as any)").await;
    for (kind, _) in TYPES {
        let text = format!("(concept :a/b :the x.a/b :as {kind})");
        assert_eq!(said(&text, &env).await, [], "{kind}");
    }
}

/// Dialog lists them where it refuses one it does not have.
#[dialog_common::test]
async fn it_knows_every_formula_dialog_names() {
    let env = holding("(concept :a/any :the x.a/any :as any)").await;
    let refused = said("(select [?a ?y] (?a :a/any ?x) (?x no-such ?y))", &env).await;
    let (_, list) = refused[0]
        .2
        .split_once("the formulas are ")
        .expect("a list");
    let mut named: Vec<&str> = list
        .split(", ")
        .map(|name| name.trim_matches('`'))
        .collect();
    let formulas = formulas();
    let mut known: Vec<&str> = CONSTRAINTS.iter().map(|(name, ..)| *name).collect();
    known.extend(formulas.iter().map(|formula| &*formula.name));
    // Listed, and refused in a rule: it has no spelling there yet.
    named.retain(|name| *name != "starts-with");
    named.sort_unstable();
    known.sort_unstable();
    assert_eq!(known, named);
}

/// Every formula named here is one a rule may hold, called as shown.
#[dialog_common::test]
async fn it_shows_each_formula_as_dialog_calls_it() {
    let env = holding(
        "(concept :a/any :the x.a/any :as any)
         (concept :a/float :the x.a/float :as float)",
    )
    .await;
    let constraints = CONSTRAINTS
        .iter()
        .map(|(.., example)| (*example).to_string());
    let mut refused = Vec::new();
    for call in formulas().iter().map(|f| f.usage()).chain(constraints) {
        let mut bound: Vec<&str> = call
            .split(|c: char| c.is_whitespace() || "(){}[]".contains(c))
            .filter(|word| word.starts_with('?'))
            .collect();
        bound.sort_unstable();
        bound.dedup();
        // Read as a condition: whether what it reads is bound to the right
        // type is another question.
        let head = bound.iter().map(|name| format!(":{} {name}", &name[1..]));
        let head = head.collect::<Vec<_>>().join(" ");
        // Arithmetic is of numbers of one type, and gives what it gives.
        let (of, read) = match call.contains(" math-") {
            true => (
                "float",
                bound.iter().filter(|name| **name != "?is").collect(),
            ),
            false => ("any", bound.iter().collect::<Vec<_>>()),
        };
        let reads = read.iter().map(|name| format!("(_ :a/{of} {name})"));
        let reads = reads.collect::<Vec<_>>().join(" ");
        let members = bound.iter().map(|name| format!(":{} any", &name[1..]));
        let members = members.collect::<Vec<_>>().join(" ");
        let text = format!(
            "(concept :a/out :the x.a/out :as {{{members}}})
             (rule (deduce (a:b :a/out* {{{head}}})) {reads} {call})"
        );
        let said = said(&text, &env).await.into_iter();
        let errors = said.filter(|(severity, ..)| *severity == 1);
        refused.extend(errors.map(|(.., said)| format!("{call}: {said}")));
    }
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

/// A command is offered by the name it is sent by, wherever one is written: on
/// its own, in a handler, and in the head of the rule that answers it. What no
/// rule answers is no command.
#[dialog_common::test]
async fn it_offers_the_commands_a_space_answers() {
    let library = "(concept :todo/add @description \"Adds one.\" :the app.todo/add :as {:title text})\n\
                   (rule (?t :todo/add! {:title ?title}) (assert (?t :todo/title ?title)))";
    let env = holding(&format!("{LIBRARY}\n{library}")).await;
    assert_eq!(labels("(:|", &env).await, [":todo/add!"]);
    assert_eq!(labels("(:todo/a|)", &env).await, [":todo/add!"]);
    let made = taken("(:todo/a|)", ":todo/add!", &env).await;
    assert_eq!(made, "(:todo/add!)");
    let offered = &offered("(:todo/|", &env).await[0];
    assert_eq!(offered["detail"], "{:title text}");
    assert_eq!(offered["documentation"], "Adds one.");
    for open in ["[:button {:onclick (:todo/a|", "(rule (_ :todo/a|"] {
        let labels = labels(open, &env).await;
        assert!(
            labels.contains(&":todo/add!".to_owned()),
            "{open} {labels:?}"
        );
    }
    let asked = labels("(select (?t :todo/a|", &env).await;
    assert_eq!(asked, [":todo/add"]);

    let text = "(concept :todo/drop :the app.todo/drop :as {:title text})\n\
                (rule (?t :todo/drop! {:title ?title}) (retract (?t :todo/title ?title)))\n(:todo/|";
    assert_eq!(labels(text, &NoEnv).await, [":todo/drop!"]);
}
