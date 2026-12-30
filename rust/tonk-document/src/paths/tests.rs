use dialog_notation::Syntax;
use dialog_repository::Download;

use super::*;
use crate::drawing::{Drawing, Shown};
use crate::tests::{holding, holding_with_copy, library, run};

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// The pages the paths of these tests lead to.
const PAGES: &str = r#"(concept :page/path :the router.dialog/path :as any)
(concept :seed/install-version :the xyz.tonk.seed/install-version :as text)
(concept :note/title :the app.note/title :as text)
(concept :note/page :the app.note/page :as {:title text})
(rule (deduce (?n :note/page {:title ?title})) (?n :note/title ?title))
(concept :note/other :the app.note/other :as {:title text})
(rule (deduce (?n :note/other {:title ?title})) (?n :note/title ?title))
(view/html (?n :hub/page ?view)
  (?n :note/title ?title)
  (?view = [:p ?title]))
"#;

async fn paths(text: &str) -> Paths {
    let (stack, env) = holding(&format!("{PAGES}{text}")).await;
    let paths = Paths::of(stack.primary(), &env).await;
    paths.expect("the paths are read")
}

fn page(paths: &Paths, address: &str) -> Option<String> {
    Some(paths.open(address)?.page.name.to_string())
}

/// A page written as one form is drawn from its own relation, and a concept
/// declared apart from the view of it.
#[dialog_common::test]
async fn it_says_where_the_view_of_a_page_is_held() {
    let paths = paths(
        "(assert (:hub/page :page/path '[]))
(assert (:note/page :page/path '[:notes]))
",
    )
    .await;
    let drawn = |address| {
        let opened = paths.open(address).expect("a page");
        (opened.page.concept.to_string(), opened.drawn)
    };
    let hub = (
        "concept.hub/page:".to_owned(),
        "concept.hub/page".to_owned(),
    );
    assert_eq!(drawn("/"), hub);
    let notes = (
        "app.note/page:".to_owned(),
        "app.note.page.view/ui".to_owned(),
    );
    assert_eq!(drawn("/notes"), notes);
}

/// Of two pages at one path the space's own wins over a library's, and of
/// two of the space's own the one stored later.
#[dialog_common::test]
async fn it_opens_the_spaces_own_page_and_then_the_newest() {
    let (stack, env) = holding(PAGES).await;
    let paths = async || Paths::of(stack.primary(), &env).await.unwrap();
    let write = async |text: &str| {
        run(&stack, text, &env).await.unwrap();
        stack.primary().revision().expect("a head").version()
    };
    write("(assert (:note/page :page/path '[:notes ?note]))").await;
    let library = write("(assert (:note/other :page/path '[:notes ?id]))").await;
    let opened = async || page(&paths().await, "/notes/a");
    assert_eq!(opened().await.as_deref(), Some("note/other:"));

    // The later one came with a library.
    let library = {
        use base58::ToBase58 as _;
        library.key_bytes().to_base58()
    };
    let install = format!("(assert (seed:1 :seed/install-version {library:?}))");
    write(&install).await;
    assert_eq!(opened().await.as_deref(), Some("note/page:"));
}

/// The library's own pages, where a space's and a profile's addresses lead.
#[dialog_common::test]
async fn it_opens_the_librarys_pages() {
    let mut space = tonk_library::SPACE.to_vec();
    space.extend(["notebook.clj", "tree-inspector.clj", "version-control.clj"]);
    let space_pages = [
        ("/", "workspace/shell:", ""),
        (
            "/id:a/b@app/note!card",
            "adhoc/route:",
            "entity=id:a/b,model=app/note,view=card",
        ),
        (
            "/id:a@app/note",
            "artifact/route:",
            "entity=id:a,model=app/note",
        ),
        ("/app/note", "directory/route:", "model=app/note"),
        ("/notebook", "notebook/index-route:", ""),
        ("/notebook/id:n/1", "notebook/route:", "entity=id:n/1"),
        ("/console/tasks", "tasks/console:", ""),
        ("/console/tree", "tree-inspector/console:", ""),
        (
            "/console/tree/id:n",
            "tree-inspector/console:",
            "entity=id:n",
        ),
        ("/console/history", "version-control/console:", ""),
        (
            "/console/history/id:r",
            "version-control/console:",
            "entity=id:r",
        ),
    ];
    let profile_pages = [
        ("/", "tonk/hub:", ""),
        ("/account", "tonk/hub:", ""),
        ("/settings", "tonk/hub:", ""),
        ("/settings/link", "tonk/hub:", ""),
        ("/settings/agent", "tonk/hub:", ""),
        ("/join", "join/route:", ""),
        ("/join/https://a.b/c", "join/route:", "url=https://a.b/c"),
        ("/inspector", "inspector/route:", ""),
        ("/seed/https://a.b/c", "seed/route:", "url=https://a.b/c"),
        ("/space/main@x", "space/chrome:", "id=main@x"),
        ("/space/x/a/b", "space/chrome:", "id=x,rest=a/b"),
        ("/nope", "tonk/not-found:", "rest=nope"),
    ];
    for (files, pages) in [
        (&space[..], &space_pages[..]),
        (tonk_library::PROFILE, &profile_pages[..]),
    ] {
        let (stack, env) = holding(&library(files).await).await;
        let paths = Paths::of(stack.primary(), &env).await.unwrap();
        for (address, name, params) in pages {
            let opened = paths.open(address).expect(address);
            let took = opened
                .params
                .iter()
                .map(|(name, is)| format!("{name}={is}"));
            let took = took.collect::<Vec<_>>().join(",");
            assert_eq!((opened.page.name.as_str(), &*took), (*name, *params));
            let concluded: Entity = format!("on:{}", opened.drawn).parse().unwrap();
            let views = Selector::new().the("dialog.rule/derives".parse().unwrap());
            let views = views.is(Value::Entity(concluded));
            let views = stack.primary().claims().select(views).perform(&env).await;
            let view = pin!(views.unwrap()).next().await;
            assert!(view.is_some(), "{address}: {}", opened.drawn);
        }
    }
}

/// A page a space writes, over the library it holds: its path
/// opens it, and it is drawn on a tab that is there and on no other.
#[dialog_common::test]
async fn it_opens_and_draws_a_page_a_space_writes() {
    let (stack, env) = holding(&library(tonk_library::SPACE).await).await;
    let page = r#"(concept :note/title :the app.note/title :as text)
(assert (note:1 :note/title "First"))
(assert (:notes/page :page/path* '[:notes (entity ?note)]))
(view/html (?tab :notes/page ?view)
  (?tab :route/path [:notes (entity ?note)])
  (?tab :route/context {:repository ?repository :branch ?branch})
  (?note :note/title ?title)
  (?view = [:h1 ?title " in " ?repository "/" ?branch]))"#;
    run(&stack, page, &env).await.unwrap();
    let paths = Paths::of(stack.primary(), &env).await.unwrap();
    let opened = paths.open("/notes/note:1").expect("the page");
    assert_eq!(opened.page.name.as_str(), "notes/page:");

    let at = Syntax::try_from(&opened.at).unwrap();
    let tabs = format!(
        r#"(assert (tab:1 :route/at '{at} :in :session))
(assert (tab:2 :route/at '[:other] :in :session))
(assert (tab:1 :site/repo "home" :in :session))
(assert (tab:1 :site/branch "main" :in :session))
(assert (tab:2 :site/repo "home" :in :session))
(assert (tab:2 :site/branch "main" :in :session))"#
    );
    run(&stack, &tabs, &env).await.unwrap();
    for (tab, is) in [("tab:1", true), ("tab:2", false)] {
        let shown = Shown {
            model: opened.page.concept.as_str().trim_end_matches(':').into(),
            view: "ui".into(),
            entity: Some(tab.into()),
            relation: Some(opened.drawn.clone()),
        };
        let mut drawing = Drawing::new(stack.clone(), &shown).unwrap();
        let drawn = drawing.step(&env).await.unwrap().expect("a frame");
        let said = serde_json::to_string(&drawn).unwrap();
        assert_eq!(said.contains("First"), is, "{tab}: {said}");
        assert_eq!(said.contains("home"), is, "{tab}: {said}");
    }
}

/// One view, read by a route for each of its paths, is drawn at each: from one
/// document or from two, and on a device that got it by a pull.
#[dialog_common::test]
async fn it_draws_one_view_at_several_paths() {
    let view = r#"(view/html (?tab :hub/view ?view)
  (?tab :route/path [?section])
  (?view = [:h1 ?section]))
"#;
    let routes = r#"(assert (:hub/account :page/path* '[:account]))
(view/html (?tab :hub/account ?view)
  (?tab :route/path [:account])
  (?tab :hub/view {:html ?hub})
  (?view = [:main ?hub]))
(assert (:hub/settings :page/path* '[:settings]))
(view/html (?tab :hub/settings ?view)
  (?tab :route/path [:settings])
  (?tab :hub/view {:html ?hub})
  (?view = [:main ?hub]))
"#;
    let library = library(tonk_library::SPACE).await;
    for documents in [
        vec![format!("{view}{routes}")],
        vec![view.into(), routes.into()],
    ] {
        let (stack, copy, env) = holding_with_copy(&library).await;
        for text in &documents {
            run(&stack, text, &env).await.unwrap();
        }
        copy.pull(Download::MinimalRanges)
            .perform(&env)
            .await
            .unwrap();
        let copy = copy.stack().perform(&env).await.unwrap();
        for (stack, device) in [(stack, "the first"), (copy, "the second")] {
            let paths = Paths::of(stack.primary(), &env).await.unwrap();
            for (address, tab, name) in [
                ("/account", "tab:1", "account"),
                ("/settings", "tab:2", "settings"),
            ] {
                let opened = paths.open(address).expect(address);
                assert_eq!(opened.page.name.as_str(), format!("hub/{name}:"));
                let at = Syntax::try_from(&opened.at).unwrap();
                let at = format!("(assert ({tab} :route/at '{at} :in :session))");
                run(&stack, &at, &env).await.unwrap();
                let shown = Shown {
                    model: opened.page.concept.as_str().trim_end_matches(':').into(),
                    view: "ui".into(),
                    entity: Some(tab.into()),
                    relation: Some(opened.drawn),
                };
                let mut drawing = Drawing::new(stack.clone(), &shown).unwrap();
                let drawn = drawing.step(&env).await.unwrap().expect("a frame");
                let said = serde_json::to_string(&drawn).unwrap();
                for part in ["main", "h1", &format!("\"{name}\"")] {
                    assert!(said.contains(part), "{device}, {address}: {said}");
                }
            }
        }
    }
}

/// The library serves how the router's own document says a page has a path: all
/// of it before the form that writes both, which the library doesn't have yet.
#[dialog_common::test]
fn it_serves_the_routers_document() {
    let document = tonk_library::document("router.clj").unwrap();
    let rest = dialog_router::DOCUMENT.strip_prefix(document).unwrap();
    assert!(
        rest.trim_start()
            .starts_with("; A page and its path, one form:")
    );
}
