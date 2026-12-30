//! `tonk render`: a page of a site drawn from its branches. What a page is
//! drawn as is tested in `tonk-render`; here it is read from a site.

use anyhow::Result;
use tonk_cli::render::{self, RenderRoute};
use tonk_render::{Outline, RenderError};

use crate::common::TestSite;

/// People, with a card for one and a list of them all.
const PERSON: &str = r#"
(concept :person/name :the app.person/name :as text)
(concept :app/person :the app.people/person :as {:name text} @description "A person")
(rule (deduce (?this :app/person {:name ?name})) (?this :person/name ?name))
(concept :person-view/ui :the app.people.person.view/ui :as {:html any})
(view/html (?this :person-view/ui ?view)
  (?this :person/name ?name)
  (?view = [:article [:h2 ?name]]))
(concept :person-view/directory :the app.people.person.view/directory :as {:html any})
(view/html (app:people :person-view/directory ?view)
  (?person :person/name ?name)
  (?view = [:ul ... (distinct [:li ?name])]))
(assert (person:ann :person/name "Ann"))
(assert (person:bo :person/name "Bo"))
"#;

async fn people() -> Result<TestSite> {
    let test = TestSite::new().await?;
    test.eval_inline(PERSON).await?;
    Ok(test)
}

async fn drawn(test: &TestSite, route: &str) -> Result<String, RenderError> {
    render::render(&test.site, &RenderRoute::parse(route)?).await
}

/// A new site holds the views a space starts from, and its home is the one
/// the space names.
#[dialog_common::test]
async fn it_draws_the_home_the_space_names() -> Result<()> {
    let test = TestSite::new().await?;
    let concept = tonk_cli::schema::find_concept(&test.site, "tonk/blank").await?;
    assert!(concept.is_some(), "a space's first home is there");
    let home = drawn(&test, "tonk/space").await?;
    assert!(home.contains("This space is empty."), "{home}");
    test.eval_inline(PERSON).await?;
    test.eval_inline("(assert (id:tonk/space :name/referent :app.people/person))")
        .await?;
    // The home is of the replica, which is no person.
    assert_eq!(drawn(&test, "tonk/space").await?, "");
    Ok(())
}

#[dialog_common::test]
async fn it_draws_one_entity_and_all_of_them() -> Result<()> {
    let test = people().await?;
    let one = drawn(&test, "person:ann@person").await?;
    assert_eq!(one, "<article><h2>Ann</h2></article>");
    let all = drawn(&test, "person").await?;
    assert_eq!(all, "<ul><li>Ann</li><li>Bo</li></ul>");
    Ok(())
}

#[dialog_common::test]
async fn it_names_a_concept_and_a_view_that_are_not_there() -> Result<()> {
    let test = people().await?;
    let error = drawn(&test, "nobody").await.unwrap_err();
    assert!(
        matches!(&error, RenderError::NoConcept(name) if name == "nobody"),
        "{error}"
    );
    let error = drawn(&test, "person:ann@person!badge").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "no view `badge` found for `app.people/person`"
    );
    Ok(())
}

/// What a session holds is on the page, and the page is of the branch the
/// site is on.
#[dialog_common::test]
async fn it_draws_what_the_session_holds() -> Result<()> {
    let test = people().await?;
    test.eval_inline(
        r#"(concept :badge-view/ui :the app.people.badge.view/ui :as {:html any})
           (concept :app/badge :the app.people/badge :as text)
           (view/html (?this :badge-view/ui ?view)
             (?this :app/badge ?text :in :session)
             (?view = [:b ?text]))"#,
    )
    .await?;
    test.eval_inline(r#"(assert (person:ann :app/badge "here" :in :session))"#)
        .await?;
    let badge = drawn(&test, "person:ann@app/badge").await?;
    assert_eq!(badge, "<b>here</b>");
    Ok(())
}

/// A display names the space it is of: this one is read, on the branch it
/// says, and another is not here.
#[dialog_common::test]
async fn it_draws_a_display_of_this_space_and_refuses_another() -> Result<()> {
    let test = people().await?;
    test.eval_inline(
        r#"(concept :app/window :the app.people/window :as text)
           (concept :window-view/ui :the app.people.window.view/ui :as {:html any})
           (view/html (?this :window-view/ui ?view)
             (?this :app/window ?place)
             (?view = [:tonk-display {:with ?place :model :app.people/person :entity person:bo}]))"#,
    )
    .await?;
    let own = test.site.repository.did();
    test.eval_inline(&format!(
        r#"(assert (window:1 :app/window "main@{own}"))
           (assert (window:2 :app/window "main@did:key:zElsewhere"))"#
    ))
    .await?;
    let window = drawn(&test, "window:1@app/window").await?;
    assert!(window.contains("<h2>Bo</h2>"), "{window}");
    let error = drawn(&test, "window:2@app/window").await.unwrap_err();
    assert!(
        matches!(&error, RenderError::Elsewhere(place) if place.contains("zElsewhere")),
        "{error}"
    );
    Ok(())
}

#[dialog_common::test]
async fn it_outlines_a_page_with_a_route_for_each_record() -> Result<()> {
    let test = people().await?;
    let page: Outline = render::outline(&test.site, &RenderRoute::parse("person")?).await?;
    assert_eq!((page.records, page.items.len()), (2, 2), "{page:#?}");
    assert_eq!(page.description.as_deref(), Some("A person"));
    for item in &page.items {
        let alone = drawn(&test, &item.route).await?;
        assert!(alone.starts_with("<article>"), "{alone}");
    }
    Ok(())
}

#[dialog_common::test]
async fn it_renders_and_outlines_the_same_path() -> Result<()> {
    let test = people().await?;
    test.eval_inline(
        r#"
(concept :app/card :the app.people/card :as entity)
(concept :card-view/ui :the app.people.card.view/ui :as {:html any})
(view/html (?site :card-view/ui ?view)
  (?site :site/entity ?person :in :session)
  (?view = [:tonk-display {:model :app.people/person :entity ?person}]))
(assert (id:card :route/path "/people/{entity}" :route/concept :app.people/card))
"#,
    )
    .await?;
    let target = "/people/person:ann";
    let html = render::render_target(&test.site, target).await?;
    assert!(html.contains("<h2>Ann</h2>"), "{html}");
    let tree = render::outline_target(&test.site, target).await?;
    assert_eq!(tree.route, target);
    assert_eq!(tree.children[0].entity.as_deref(), Some("person:ann"));
    Ok(())
}
