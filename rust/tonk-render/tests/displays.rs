//! A route drawn, and the displays in it.

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_dedicated_worker);

#[path = "support/held.rs"]
mod held;

use held::holding;
use tonk_render::{Host, RenderError, RenderRoute, outline, render};

/// A trip, whose view shows the list of what to do for it.
const TRIP: &str = r##"
(concept :trip/title :the app.trip/title :as text)
(concept :app/trip :the app.notes/trip :as {:title text} @description "A trip being planned")
(rule (deduce (?this :app/trip {:title ?title})) (?this :trip/title ?title))
(concept :trip-view/ui :the app.notes.trip.view/ui :as {:html any})
(view/html (?this :trip-view/ui ?view)
  (?this :trip/title ?title)
  (?view = [:section [:h1 ?title] [:tonk-display {:model :app.notes/todo}]]))

(concept :todo/task :the app.todo/task :as text)
(concept :app/todo :the app.notes/todo :as {:task text})
(rule (deduce (?this :app/todo {:task ?task})) (?this :todo/task ?task))
(concept :todo-view/ui :the app.notes.todo.view/ui :as {:html any})
(view/html (?this :todo-view/ui ?view)
  (?this :todo/task ?task)
  (?view = [:label [:input {:type "checkbox"}] ?task]))
(concept :todo-view/directory :the app.notes.todo.view/directory :as {:html any})
(view/html (app:todos :todo-view/directory ?view)
  (?todo :todo/task ?task)
  (?view = [:ul ... (distinct [:li ?task])]))

(assert (trip:lisbon :trip/title "Lisbon & <Porto>"))
(assert (todo:flights :todo/task "Book flights"))
(assert (todo:pack :todo/task "Pack"))
"##;

async fn drawn(host: &impl Host, route: &str) -> Result<String, RenderError> {
    render(host, &RenderRoute::parse(route)?).await
}

#[dialog_common::test]
async fn it_draws_one_entity_with_the_displays_in_it() {
    let host = holding(&[(None, TRIP)]).await;
    let page = drawn(&host, "trip:lisbon@app/trip").await.unwrap();
    assert_eq!(
        page,
        "<section><h1>Lisbon &amp; &lt;Porto&gt;</h1>\
         <tonk-display model=\"app.notes/todo\">\
         <ul><li>Book flights</li><li>Pack</li></ul></tonk-display></section>"
    );
}

/// A concept is found by its relation, its short name, or the last part of
/// that.
#[dialog_common::test]
async fn it_finds_a_concept_by_each_of_its_names() {
    let host = holding(&[(None, TRIP)]).await;
    for name in ["app.notes/todo", ":app.notes/todo", "app/todo", "todo"] {
        let list = drawn(&host, name).await.unwrap();
        assert_eq!(list, "<ul><li>Book flights</li><li>Pack</li></ul>");
    }
    let one = drawn(&host, "todo:pack@todo").await.unwrap();
    assert_eq!(one, "<label><input type=\"checkbox\">Pack</label>");
}

#[dialog_common::test]
async fn it_draws_every_entity_of_a_view_that_is_of_each() {
    let host = holding(&[(None, TRIP)]).await;
    let all = drawn(&host, "todo!ui").await.unwrap();
    assert_eq!(all.matches("<label>").count(), 2, "{all}");
}

/// Whatever is not there is said by its name.
#[dialog_common::test]
async fn it_names_what_is_missing() {
    let host = holding(&[(None, TRIP)]).await;
    let missing = drawn(&host, "nothing").await.unwrap_err();
    assert!(matches!(&missing, RenderError::NoConcept(name) if name == "nothing"));

    let missing = drawn(&host, "trip:lisbon@trip!card").await.unwrap_err();
    assert!(
        matches!(&missing, RenderError::NoView { model, view, .. }
            if model == "app.notes/trip" && view == "card"),
        "{missing}"
    );

    let missing = drawn(&host, "lisbon@trip").await.unwrap_err();
    assert!(matches!(&missing, RenderError::NoEntity(name) if name == "lisbon"));

    // It has a view, and nothing is known of it.
    assert_eq!(drawn(&host, "trip:rome@trip").await.unwrap(), "");
}

#[dialog_common::test]
async fn it_asks_which_of_two_concepts_a_name_says() {
    let other = "(concept :work/todo :the app.work/todo :as {:task text})";
    let host = holding(&[(None, &format!("{TRIP}\n{other}"))]).await;
    let error = drawn(&host, "todo").await.unwrap_err();
    assert!(
        matches!(&error, RenderError::Ambiguous { fits, .. }
            if *fits == ["app/todo", "work/todo"]),
        "{error}"
    );
}

/// A display says which branch it is of, and those in it are of that too.
#[dialog_common::test]
async fn it_draws_a_display_of_another_branch() {
    let page = r#"
(concept :app/shown :the app.notes/shown :as text)
(concept :shown-view/ui :the app.notes.shown.view/ui :as {:html any})
(view/html (?this :shown-view/ui ?view)
  (?this :app/shown ?branch)
  (?view = [:tonk-display {:with ?branch :model :app.notes/trip :entity trip:lisbon}]))
(assert (page:1 :app/shown "main"))
(assert (page:2 :app/shown "gone"))
"#;
    let host = holding(&[(None, page), (Some("main"), TRIP)]).await;
    let drawn_there = drawn(&host, "page:1@app/shown").await.unwrap();
    assert!(drawn_there.contains("Lisbon"), "{drawn_there}");
    assert!(drawn_there.contains("<li>Pack</li>"), "{drawn_there}");

    let gone = drawn(&host, "page:2@app/shown").await.unwrap_err();
    assert!(matches!(&gone, RenderError::Elsewhere(place) if place == "gone"));
}

/// What stands in a display is drawn while its view draws nothing.
#[dialog_common::test]
async fn it_leaves_what_stands_in_for_an_empty_view() {
    let text = TRIP.replace(
        "[:tonk-display {:model :app.notes/todo}]",
        r#"[:tonk-display {:model :app.notes/todo :entity todo:gone} [:p "none yet"]]
           [:tonk-display {:model :app.notes/todo :entity todo:pack} [:p "not this"]]"#,
    );
    let host = holding(&[(None, &text)]).await;
    let page = drawn(&host, "trip:lisbon@trip").await.unwrap();
    assert!(page.contains("<p>none yet</p>"), "{page}");
    assert!(!page.contains("not this"), "{page}");
}

/// A view that shows itself is told of, and not followed.
#[dialog_common::test]
async fn it_does_not_follow_a_view_that_shows_itself() {
    let looped = r#"
(concept :app/loop :the app.notes/loop :as text)
(concept :loop-view/ui :the app.notes.loop.view/ui :as {:html any})
(view/html (?this :loop-view/ui ?view)
  (?this :app/loop ?name)
  (?view = [:tonk-display {:model :app.notes/loop :entity ?this}]))
(assert (loop:1 :app/loop "round"))
"#;
    let host = holding(&[(None, looped)]).await;
    let error = drawn(&host, "loop:1@app/loop").await.unwrap_err();
    assert!(matches!(&error, RenderError::Cycle(_)), "{error}");
}

/// Displays that never come back to the same one still end.
#[dialog_common::test]
async fn it_draws_displays_to_a_depth() {
    let mut chain = String::from(
        r#"
(concept :link/next :the app.link/next :as entity)
(concept :link-view/ui :the app.notes.link.view/ui :as {:html any})
(concept :app/link :the app.notes/link :as {:next entity})
(rule (deduce (?this :app/link {:next ?next})) (?this :link/next ?next))
(view/html (?this :link-view/ui ?view)
  (?this :link/next ?next)
  (?view = [:b [:tonk-display {:model :app.notes/link :entity ?next}]]))
"#,
    );
    for at in 0..20 {
        chain += &format!("(assert (link:{at} :link/next link:{}))\n", at + 1);
    }
    let host = holding(&[(None, &chain)]).await;
    let error = drawn(&host, "link:0@link").await.unwrap_err();
    assert!(matches!(&error, RenderError::Depth(16)), "{error}");
    // The last fourteen, and the end, which nothing is known of.
    let page = drawn(&host, "link:6@link").await.unwrap();
    assert_eq!(page.matches("<b>").count(), 14, "{page}");
}

#[dialog_common::test]
async fn it_lists_the_displays_of_a_page_and_the_records_of_each() {
    let host = holding(&[(None, TRIP)]).await;
    let route = RenderRoute::parse("trip:lisbon@trip").unwrap();
    let page = outline(&host, &route).await.unwrap();
    assert_eq!(page.model, "trip");
    assert_eq!(page.route, "trip:lisbon@app.notes/trip");
    assert_eq!(page.concept.as_deref(), Some("app.notes/trip"));
    assert_eq!(page.description.as_deref(), Some("A trip being planned"));
    assert_eq!(page.records, 1);

    let [todo] = &page.children[..] else {
        panic!("{page:#?}");
    };
    assert_eq!((&*todo.route, todo.records), ("app.notes/todo", 2));
    let items: Vec<(&str, &str)> = todo
        .items
        .iter()
        .map(|item| (&*item.route, &*item.text))
        .collect();
    assert_eq!(
        items,
        [
            (
                "todo:flights@app.notes/todo",
                r#"(todo:flights :app/todo {:task "Book flights"})"#
            ),
            (
                "todo:pack@app.notes/todo",
                r#"(todo:pack :app/todo {:task "Pack"})"#
            ),
        ]
    );
    // Each route draws the record alone.
    let alone = drawn(&host, items[1].0).await.unwrap();
    assert_eq!(alone, "<label><input type=\"checkbox\">Pack</label>");
}

/// A record a display in the list shows has that display's route.
#[dialog_common::test]
async fn it_lists_no_record_a_display_in_it_shows() {
    let text = TRIP.replace(
        "(distinct [:li ?task])",
        "(distinct [:li ?task [:tonk-display {:model :app.notes/todo :entity ?todo}]])",
    );
    let host = holding(&[(None, &text)]).await;
    let list = outline(&host, &RenderRoute::parse("todo").unwrap()).await;
    let list = list.unwrap();
    assert_eq!((list.children.len(), list.records), (2, 2), "{list:#?}");
    assert!(list.items.is_empty(), "{list:#?}");
}

/// In an outline one display that is not drawn keeps its place and hides
/// none beside it. In the page it is an error of the whole.
#[dialog_common::test]
async fn it_keeps_a_display_that_is_not_drawn_in_the_outline() {
    let text = TRIP.replace(
        "[:tonk-display {:model :app.notes/todo}]",
        "[:tonk-display {:model :app.notes/missing}] [:tonk-display {:model :app.notes/todo}]",
    );
    let host = holding(&[(None, &text)]).await;
    let route = RenderRoute::parse("trip:lisbon@trip").unwrap();
    let page = outline(&host, &route).await.unwrap();
    assert_eq!(page.children.len(), 2, "{page:#?}");
    let missing = page.children[0].error.as_deref();
    assert_eq!(missing, Some("no concept matched `app.notes/missing`"));
    assert_eq!(page.children[1].error, None);
    let error = render(&host, &route).await.unwrap_err();
    assert!(matches!(&error, RenderError::NoConcept(_)), "{error}");

    let root = outline(&host, &RenderRoute::parse("app/missing").unwrap()).await;
    assert!(matches!(root, Err(RenderError::NoConcept(_))));
}

#[dialog_common::test]
async fn it_visits_a_path_without_changing_the_branch_or_the_next_visit() {
    let text = r#"
(concept :route/path :the xyz.tonk.route/path :as text)
(concept :route/concept :the xyz.tonk.route/concept :as entity)
(concept :site/entity :the xyz.tonk.site/entity :as entity)
(concept :site/path :the xyz.tonk.site/path :as text)
(concept :site/anchor :the xyz.tonk.site/anchor :as text)
(concept :note/title :the demo.note/title :as text)
(concept :page/note :the demo.page/note :as entity)
(rule (deduce (?site :page/note ?note)) (?site :site/entity ?note :in :session))
(concept :note-view/ui :the demo.page.note.view/ui :as {:html any})
(view/html (?site :note-view/ui [:p ?title " / " ?anchor])
  (?site :page/note ?note)
  (?site :site/anchor ?anchor :in :session)
  (?note :note/title ?title))
(assert (site:render :site/entity id:note/one :in :session))
(assert (id:index :route/path "/index" :route/concept :demo.page/note))
(assert (id:fallback :route/path "/notes/{*rest}" :route/concept :demo.page/missing))
(assert (id:notes :route/path "/notes/{entity}" :route/concept :demo.page/note))
(assert (id:note/one :note/title "One"))
(assert (id:note/two :note/title "Two"))
"#;
    let host = holding(&[(None, text)]).await;
    let stack = host.primary();
    let before = stack.primary().revision();
    let index = host.visit("/index").await.unwrap();
    assert_eq!(index.render().await.unwrap(), "");
    let path = "/notes/id%3Anote%2Fone?show=true#here";
    let visit = host.visit(path).await.unwrap();
    assert_eq!(visit.render().await.unwrap(), "<p>One / here</p>");
    assert_eq!(visit.outline().await.unwrap().route, path);
    let next = host.visit("/notes/id:note%2Ftwo").await.unwrap();
    assert_eq!(next.render().await.unwrap(), "<p>Two / </p>");
    assert_eq!(visit.render().await.unwrap(), "<p>One / here</p>");
    assert!(
        host.rows(None, "(select (?s :site/path ?path :in :session))")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(before, stack.primary().revision());
    assert!(
        matches!(host.visit("/absent").await, Err(RenderError::NoRoute(path)) if path == "/absent")
    );
}

/// A route draws its content by a display that names the branch the page is on.
/// It is read with what the visit put there, the slash of a capture included.
#[dialog_common::test]
async fn it_reads_the_visit_in_a_display_that_names_its_branch() {
    let text = r#"
(concept :route/path :the xyz.tonk.route/path :as text)
(concept :route/concept :the xyz.tonk.route/concept :as entity)
(concept :site/rest :the xyz.tonk.site/rest :as text)
(concept :site/repo :the xyz.tonk.site/repo :as text)
(concept :site/branch :the xyz.tonk.site/branch :as text)
(concept :page/outer :the demo.page/outer :as text)
(concept :page/inner :the demo.page/inner :as text)
(concept :outer-view/ui :the demo.page.outer.view/ui :as {:html any})
(view/html (?site :outer-view/ui ?view)
  (?site :site/repo ?repo :in :session)
  (?site :site/branch ?branch :in :session)
  (?view = [:tonk-display {:with [?branch "@" ?repo] :entity ?site :model :demo.page/inner}]))
(concept :inner-view/ui :the demo.page.inner.view/ui :as {:html any})
(view/html (?site :inner-view/ui [:p ?rest])
  (?site :site/rest ?rest :in :session))
(assert (id:files :route/path "/files/{*rest}" :route/concept :demo.page/outer))
"#;
    let host = holding(&[(None, text)]).await;
    for (path, shown) in [
        ("/files/a/b%20c", "<p>a/b c</p>"),
        ("/files/a%2Fb/", "<p>a/b</p>"),
        // No text once it is decoded.
        ("/files/a%FF", "<p>a%FF</p>"),
    ] {
        let page = host.visit(path).await.unwrap().render().await.unwrap();
        assert!(page.contains(shown), "{path}: {page}");
    }
}
