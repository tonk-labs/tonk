//! The pages of tonk's library, each drawn of facts written here.

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_dedicated_worker);

#[path = "support/held.rs"]
mod held;

use std::collections::BTreeSet;

use held::holding;
use tonk_document::drawing::{Shown, State};
use tonk_render::{Host, RenderRoute, outline, render};

/// What a space may install beside what it starts from.
const TOOLS: &[&str] = &[
    "notebook.clj",
    "table.clj",
    "tree-inspector.clj",
    "version-control.clj",
];

fn space() -> Vec<&'static str> {
    [tonk_library::SPACE, TOOLS].concat()
}

/// The documents `files` of tonk's library, with what they include, and
/// `text` after them.
async fn library(files: &[&str], text: &str) -> String {
    let files = files.iter().map(|file| tonk_library::document(file));
    let mut whole: Vec<&str> = files.map(|file| file.expect("it is bundled")).collect();
    whole.push(text);
    let whole = whole.join("\n");
    let root = tonk_library::root();
    let included = tonk_library::include(&whole, &root, &tonk_library::Bundled).await;
    included.expect("what it includes is bundled").text
}

/// Where a tab is, as the worker writes it.
fn tab(facts: &str) -> String {
    let facts = facts.trim();
    let each = facts
        .lines()
        .map(|fact| format!("(assert (site:tab {} :in :session))\n", fact.trim()));
    each.collect()
}

async fn page(files: &[&str], facts: &str, route: &str) -> String {
    let host = holding(&[(None, &library(files, facts).await)]).await;
    let route = RenderRoute::parse(route).unwrap();
    let drawn = render(&host, &route).await;
    drawn.unwrap_or_else(|error| panic!("{route}: {error}"))
}

/// Every path leads to a concept that has a page.
#[dialog_common::test]
async fn it_has_a_view_for_the_page_of_every_path() {
    let mut missing = BTreeSet::new();
    let mut count = 0;
    for files in [space(), tonk_library::PROFILE.to_vec()] {
        let host = holding(&[(None, &library(&files, "").await)]).await;
        let concepts = host.concepts(None).await.unwrap();
        let question = "(select (?page :page/path* ?path))";
        for row in host.rows(None, question).await.unwrap() {
            count += 1;
            let (page, _) = row.trim_start_matches('(').split_once(' ').unwrap();
            let page = &concepts[page.trim_start_matches(':')][0];
            let shown = Shown {
                model: page.claim.the.clone(),
                view: "ui".into(),
                entity: None,
                relation: None,
            };
            if host.draw(None, &shown).await.unwrap().state == State::Undefined {
                missing.insert(shown.model);
            }
        }
    }
    assert!(count > 10, "{count} paths");
    assert!(missing.is_empty(), "no view: {missing:?}");
}

#[dialog_common::test]
async fn it_draws_the_hub() {
    let facts = tab(r#":site/path "/""#);
    let hub = page(tonk_library::PROFILE, &facts, "site:tab@xyz.tonk/hub").await;
    assert!(hub.contains("class=\"hub-page tonk-hub\""), "{hub}");
    assert!(hub.contains("Connect an agent"), "{hub}");
    // What the account's display says while there is no account.
    assert!(hub.contains("add an account"), "{hub}");
}

#[dialog_common::test]
async fn it_draws_a_page_that_is_not_found() {
    let facts = tab(r#":site/path "/nowhere/at/all""#);
    let route = "site:tab@xyz.tonk/not-found";
    let missing = page(tonk_library::PROFILE, &facts, route).await;
    assert!(missing.contains("/nowhere/at/all"), "{missing}");
}

/// The tab's page of a space draws its home, which is the concept the space
/// names, on the branch the tab is at.
#[dialog_common::test]
async fn it_draws_the_home_of_a_space() {
    let shell = tab(r#"
        :site/space "garden"
        :site/branch "main"
        :site/replica id:replica
        :site/repo "did:key:zGarden"
    "#);
    let home = r#"
(concept :garden/bed :the app.garden/bed :as text)
(concept :bed-view/ui :the app.garden.bed.view/ui :as {:html any})
(view/html (?this :bed-view/ui ?view)
  (?this :garden/bed ?name)
  (?view = [:h1 ?name]))
(assert (id:replica :garden/bed "Tomatoes"))
(assert (id:tonk/space :name/referent :app.garden/bed))
"#;
    let text = library(tonk_library::SPACE, &format!("{shell}{home}")).await;
    let there = Some("main@did:key:zGarden");
    let host = holding(&[(None, &text), (there, &text)]).await;
    let route = RenderRoute::parse("site:tab@xyz.tonk.workspace/shell").unwrap();
    let drawn = render(&host, &route).await.unwrap();
    assert!(drawn.contains("class=\"workspace-shell\""), "{drawn}");
    assert!(drawn.contains("<h1>Tomatoes</h1>"), "{drawn}");
}

/// A person may have a concept that shortens as one of the library's
/// (dialog-db#2798). A page is drawn, and lists its records, all the same.
#[dialog_common::test]
async fn it_draws_beside_a_persons_concepts_of_the_same_short_names() {
    let shell = tab(r#"
        :site/space "garden"
        :site/branch "main"
        :site/replica id:replica
        :site/repo "did:key:zGarden"
    "#);
    let home = r#"
(concept :garden/bed :the app.garden/bed :as text)
(concept :bed-view/ui :the app.garden.bed.view/ui :as {:html any})
(view/html (?this :bed-view/ui ?view)
  (?this :garden/bed ?name)
  (?view = [:h1 ?name]))
(assert (id:replica :garden/bed "Tomatoes"))
(assert (id:tonk/space :name/referent :app.garden/bed))
"#;
    // Each of the type the library's has, so nothing but the name tells them
    // apart.
    let own: String = [
        ("name/referent", "entity"),
        ("replica/subject", "entity"),
        ("tonk/notebook", "{:title text}"),
        ("garden/bed", "text"),
    ]
    .map(|(short, kind)| format!("(concept :{short} :the com.me.{short} :as {kind})\n"))
    .concat();
    let text = library(&space(), &format!("{shell}{home}")).await;
    let there = Some("main@did:key:zGarden");
    let host = holding(&[(None, &text), (there, &text), (None, &own), (there, &own)]).await;

    let route = RenderRoute::parse("site:tab@xyz.tonk.workspace/shell").unwrap();
    let drawn = render(&host, &route).await.unwrap();
    assert!(drawn.contains("<h1>Tomatoes</h1>"), "{drawn}");
    let route = RenderRoute::parse("id:replica@tonk/space").unwrap();
    let named = render(&host, &route).await.unwrap();
    assert_eq!(named, "<h1>Tomatoes</h1>");
    for (relation, record) in [
        ("xyz.tonk/notebook", "id:notebook/scratch"),
        ("app.garden/bed!ui", "id:replica"),
    ] {
        let route = RenderRoute::parse(relation).unwrap();
        let page = outline(&host, &route).await;
        let page = page.unwrap_or_else(|error| panic!("{relation}: {error}"));
        let listed: Vec<&str> = page.items.iter().map(|item| &*item.entity).collect();
        assert_eq!((page.error, listed), (None, vec![record]), "{relation}");
    }
}

#[dialog_common::test]
async fn it_draws_a_notebook() {
    let route = "id:notebook/scratch@xyz.tonk/notebook!ui";
    let notebook = page(&space(), "", route).await;
    assert!(notebook.contains("<tonk-notebook"), "{notebook}");
    assert!(notebook.contains("# Scratch"), "{notebook}");
}

#[dialog_common::test]
async fn it_draws_a_table() {
    let facts = r#"
(assert (table:1 :table/name "Budget"))
(assert (sheet:1 :sheet/table table:1 :sheet/name "Rent" :sheet/order "a"))
(assert (cell:1 :cell/sheet sheet:1 :cell/at "A1" :cell/content "1200"))
"#;
    let table = page(&space(), facts, "table:1@xyz.tonk/table!ui").await;
    for said in ["Rent", "1200"] {
        assert!(table.contains(said), "{said}: {table}");
    }
}

#[dialog_common::test]
async fn it_draws_the_tree_inspectors_page() {
    let facts = tab(r#"
        :site/repo "did:key:zGarden"
        :site/branch "main"
        :site/entity tree:root
    "#);
    let explored = "(assert (tree:root :tree-inspector/started 1.0 :in :session))";
    let facts = format!("{facts}{explored}");
    let route = "site:tab@xyz.tonk.tree-inspector/console";
    let page = page(&space(), &facts, route).await;
    assert!(page.starts_with("<tree-inspector"), "{page}");
    // The root it may explore, and the node the exploration may open.
    assert!(page.contains("data-root=\"tree:root\""), "{page}");
    assert!(page.contains("data-node=\"tree:root\""), "{page}");
}

/// What the move from 0.5 left as it was is told of on the page of the space,
/// and listed with its reasons. A space where nothing was left says nothing.
#[dialog_common::test]
async fn it_tells_what_the_move_from_0_5_left() {
    let shell = tab(r#"
        :site/space "garden"
        :site/branch "main"
        :site/replica id:replica
        :site/repo "did:key:zGarden"
    "#);
    let home = r#"
(assert (id:tonk/space :name/referent :xyz.tonk/blank))
"#;
    let left = r#"
(assert (id:column-view :name/referent concept:columns))
(assert (concept:columns :migration/kept* "a style that a value writes"))
(assert (concept:columns :migration/kept* "a name that is not here"))
(assert (concept:board :migration/kept* "a script"))
(assert (concept:columns :migration/without* "a font"))
"#;
    let route = "site:tab@xyz.tonk.workspace/shell";
    let there = Some("main@did:key:zGarden");
    for (left, told) in [("", false), (left, true)] {
        let text = library(tonk_library::SPACE, &format!("{shell}{home}{left}")).await;
        let host = holding(&[(None, &text), (there, &text)]).await;
        let route = RenderRoute::parse(route).unwrap();
        let shell = render(&host, &route).await.unwrap();
        assert_eq!(shell.contains("left as it was (2)"), told, "{shell}");
        assert_eq!(shell.contains("migration-left"), told, "{shell}");
        assert_eq!(shell.contains("go without (1)"), told, "{shell}");
        assert_eq!(shell.contains("migration-reduced"), told, "{shell}");
    }
    let facts = format!("{home}{left}");
    let kept = page(tonk_library::SPACE, &facts, "xyz.tonk.migration/kept").await;
    for said in [
        "id:column-view",
        "concept:columns",
        "that a value writes",
        "not here",
        "a script",
    ] {
        assert!(kept.contains(said), "{said}: {kept}");
    }
    let route = "xyz.tonk.migration/without";
    let without = page(tonk_library::SPACE, &facts, route).await;
    for said in ["id:column-view", "concept:columns", "a font"] {
        assert!(without.contains(said), "{said}: {without}");
    }
    assert!(!without.contains("a script"), "{without}");
}

#[dialog_common::test]
async fn it_visits_the_notebook_index_and_a_notebook() {
    let host = holding(&[(None, &library(&space(), "").await)]).await;
    let index = host.visit("/notebook").await.unwrap();
    let html = index.render().await.unwrap();
    assert!(html.contains("<tonk-notebook-index"), "{html}");
    let notebook = host.visit("/notebook/id:notebook/scratch").await.unwrap();
    let html = notebook.render().await.unwrap();
    assert!(html.contains("notebook-space"), "{html}");
    assert!(html.contains("# Scratch"), "{html}");
}

/// A tab draws the page its path opened. A page is its own view, which
/// the tab names beside it.
#[dialog_common::test]
async fn it_draws_a_page_on_its_tab() {
    let tab = tab(r#"
        :site/path "/notes/note:1"
        :route/at '[:notes note:1]
        :site/anchor ""
        :site/space "garden"
        :site/branch "main"
        :site/repo "garden"
        :site/replica id:replica
        :site/branch-entity id:branch
        :site/profile-branch "main"
        :site/route :notes/page
        :site/concept :concept.notes/page
        :site/drawn "concept.notes/page"
    "#);
    let notes = r#"
(concept :note/title :the app.note/title :as text)
(assert (note:1 :note/title "First"))
(assert (:notes/page :page/path* '[:notes (entity ?note)]))
(view/html (?tab :notes/page ?view)
  (?tab :route/path [:notes (entity ?note)])
  (?note :note/title ?title)
  (?view = [:h1 ?title]))
"#;
    let drawn = page(&space(), &format!("{notes}{tab}"), "site:tab@xyz.tonk/site").await;
    assert!(drawn.contains("<h1>First</h1>"), "{drawn}");
}
