use anyhow::Result;

use crate::common::TestSite;

mod when_adding_a_concept {
    use super::*;

    #[dialog_common::test]
    async fn it_authors_a_concept_usable_by_the_data_verbs() -> Result<()> {
        let test = TestSite::new().await?;
        tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into(), "target:text:one".into()],
            Some("a tracked habit"),
            Default::default(),
        )
        .await?;
        tonk_cli::data_ops::assert_op(
            &test.site,
            "habit",
            None,
            &[
                "--name".into(),
                "Run".into(),
                "--target".into(),
                "5k".into(),
            ],
        )
        .await?;
        let out = tonk_cli::data_ops::query(&test.site, "habit", false).await?;
        assert!(out.contains("Run"), "authored concept round-trips:\n{out}");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_rejects_an_existing_concept_name() -> Result<()> {
        let test = TestSite::new().await?;
        tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into()],
            None,
            Default::default(),
        )
        .await?;
        let err = tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into()],
            None,
            Default::default(),
        )
        .await
        .unwrap_err();
        assert!(format!("{err}").contains("already exists"), "{err}");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_enumerates_valid_types_on_a_bad_attr() -> Result<()> {
        let test = TestSite::new().await?;
        let err = tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:string:one".into()],
            None,
            Default::default(),
        )
        .await
        .unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("natural") && msg.contains("text"), "{msg}");
        Ok(())
    }
}

async fn seed_habit(test: &TestSite) -> Result<()> {
    tonk_cli::data_ops::concept_add(
        &test.site,
        "habit",
        &["name:text:one".into()],
        Some("a habit"),
        Default::default(),
    )
    .await?;
    tonk_cli::data_ops::assert_op(&test.site, "habit", None, &["--name".into(), "Run".into()])
        .await?;
    Ok(())
}

/// Ask for the home `named` as the page of a space does, which finds a view to
/// draw it by.
async fn opens(test: &TestSite, named: &str) -> Result<()> {
    let session = test.site.branch().await?;
    let ask = tonk_document::Ask {
        model: named.trim_end_matches(':').to_string(),
        view: None,
        entity: Some("home:1".parse()?),
        relation: None,
        why: false,
    };
    let mut view = tonk_document::View::new(session.state.stack().clone(), ask);
    let drawn = view.step(false, &test.site.operator).await?;
    assert!(
        matches!(drawn, Some(tonk_document::Frame::Ops(_))),
        "{named}: {drawn:?}"
    );
    Ok(())
}

/// The concepts whose pages the space opens on, by their relations, and none
/// where it opens on the page a new space has.
async fn home(test: &TestSite) -> Result<Vec<String>> {
    let entity = tonk_cli::views::entity_for_name(&test.site, "tonk/space").await?;
    opens(test, entity.as_ref().expect("a space has a home").as_str()).await?;
    let rules = tonk_cli::views::rules_of(&test.site, tonk_cli::authoring::SPACE_HOME_VIEW).await?;
    match entity.expect("a space has a home").as_str() {
        "xyz.tonk/blank:" => assert!(rules.is_empty(), "{rules:?}"),
        "xyz.tonk.space/home:" => assert_eq!(rules.len(), 1, "{rules:?}"),
        other => panic!("{other} is no home the tool gives a space"),
    }
    let mut pages = Vec::new();
    for rule in rules {
        let facts = tonk_cli::views::facts_for_entity(&test.site, rule.as_str()).await?;
        let (_, facts) = facts.expect("a rule has facts");
        let body = facts.iter().map(|fact| &*fact.value).collect::<String>();
        for page in ["xyz.tonk/habit", "xyz.tonk/note"] {
            if body.contains(page) {
                pages.push(page.to_string());
            }
        }
    }
    Ok(pages)
}

mod when_setting_the_home {
    use super::*;

    #[dialog_common::test]
    async fn it_makes_the_page_of_a_concept_the_home() -> Result<()> {
        let test = TestSite::new().await?;
        seed_habit(&test).await?;
        tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            tonk_cli::authoring::ViewKind::Detail,
            "[:b ?name]",
            false,
            Default::default(),
        )
        .await?;
        let out =
            tonk_cli::data_ops::home(&test.site, &["habit".into()], Default::default()).await?;
        assert!(
            out.contains("/space/"),
            "home should print the live path:\n{out}"
        );
        assert_eq!(home(&test).await?, ["xyz.tonk/habit"]);
        Ok(())
    }

    #[dialog_common::test]
    async fn it_errors_on_an_unknown_model() -> Result<()> {
        let test = TestSite::new().await?;
        let err = tonk_cli::data_ops::home(&test.site, &["nope".into()], Default::default())
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("no concept named 'nope'"),
            "{err}"
        );
        Ok(())
    }
}

mod when_adding_a_view {
    use super::*;
    use tonk_cli::authoring::ViewKind;

    #[dialog_common::test]
    async fn it_asserts_the_view_and_auto_surfaces_an_unset_home() -> Result<()> {
        let test = TestSite::new().await?;
        super::seed_habit(&test).await?;
        let before = test
            .site
            .branch()
            .await?
            .handle()
            .revision()
            .expect("seed revision")
            .edition
            .value();
        let out = tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            tonk_cli::authoring::ViewKind::Detail,
            "[:b ?name]",
            false,
            Default::default(),
        )
        .await?;
        assert!(
            out.contains("/space/"),
            "auto-surface should print the live path:\n{out}"
        );
        let after = test
            .site
            .branch()
            .await?
            .handle()
            .revision()
            .expect("view revision")
            .edition
            .value();
        assert_eq!(
            after,
            before + 1,
            "the view and automatic home update should commit together"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn dry_run_reports_identity_without_committing() -> Result<()> {
        let test = TestSite::new().await?;
        super::seed_habit(&test).await?;
        let before = test.site.branch().await?.handle().revision();

        let out = tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            ViewKind::Detail,
            "[:b ?name]",
            false,
            tonk_cli::data_ops::WriteOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .await?;

        assert!(out.contains("dry run — nothing committed"), "{out}");
        assert!(out.contains("would have asserted the ui view"), "{out}");
        assert_eq!(test.site.branch().await?.handle().revision(), before);
        Ok(())
    }

    /// A rule is what it says, so a view written another way is a second
    /// rule, and the first would go on drawing beside it.
    #[dialog_common::test]
    async fn it_takes_the_place_of_the_view_there_was() -> Result<()> {
        let test = TestSite::new().await?;
        super::seed_habit(&test).await?;
        let mut rules = Vec::new();
        for template in ["[:b ?name]", "[:i ?name]"] {
            tonk_cli::data_ops::view_add(
                &test.site,
                "habit",
                ViewKind::Detail,
                template,
                false,
                Default::default(),
            )
            .await?;
            let view = tonk_cli::views::describe(&test.site, "habit-view/ui").await?;
            let view = view.expect("the view is listed");
            assert_eq!(view.model, "habit");
            assert_eq!(view.facet, "ui");
            assert_eq!(view.rules.len(), 1, "{view:?}");
            rules.extend(view.rules);
        }
        assert_ne!(rules[0], rules[1]);
        Ok(())
    }

    #[dialog_common::test]
    async fn it_refuses_a_name_that_is_no_field() -> Result<()> {
        let test = TestSite::new().await?;
        super::seed_habit(&test).await?;
        let before = test.tree_root().await?;
        let error = tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            ViewKind::Detail,
            "[:b ?nmae]",
            false,
            Default::default(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                &error,
                tonk_cli::data_ops::DataOpError::Shape(
                    tonk_cli::shape::ShapeError::UnknownField { .. }
                )
            ),
            "{error:?}"
        );
        assert_eq!(test.tree_root().await?, before);
        Ok(())
    }

    #[dialog_common::test]
    async fn it_does_not_repoint_an_already_set_home() -> Result<()> {
        let test = TestSite::new().await?;
        super::seed_habit(&test).await?;
        tonk_cli::data_ops::home(&test.site, &["habit".into()], Default::default()).await?;
        let out = tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            tonk_cli::authoring::ViewKind::Detail,
            "[:i ?name]",
            false,
            Default::default(),
        )
        .await?;
        assert!(
            !out.contains("home set:"),
            "an explicitly set home must not be re-pointed by view add:\n{out}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_makes_a_first_directory_view_the_home() -> Result<()> {
        let test = TestSite::new().await?;
        super::seed_habit(&test).await?;
        tonk_cli::data_ops::assert_op(&test.site, "habit", None, &["--name".into(), "Walk".into()])
            .await?;

        let out = tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            ViewKind::Directory,
            "[:ul ... (distinct [:li ?name])]",
            false,
            Default::default(),
        )
        .await?;
        assert!(out.contains("set the home to habit"), "{out}");

        assert_eq!(home(&test).await?, ["xyz.tonk/habit"]);
        Ok(())
    }

    #[dialog_common::test]
    async fn label_and_title_views_do_not_auto_surface_a_blank_home() -> Result<()> {
        let test = TestSite::new().await?;
        super::seed_habit(&test).await?;

        for kind in [ViewKind::Label, ViewKind::Title] {
            let out = tonk_cli::data_ops::view_add(
                &test.site,
                "habit",
                kind,
                "[:b ?name]",
                false,
                Default::default(),
            )
            .await?;
            assert!(out.contains("home unchanged"), "{out}");
            assert!(!out.contains("live at /space/"), "{out}");
        }

        assert_eq!(home(&test).await?, Vec::<String>::new());
        Ok(())
    }

    #[dialog_common::test]
    async fn explicit_home_replaces_the_existing_home_in_one_revision() -> Result<()> {
        let test = TestSite::new().await?;
        super::seed_habit(&test).await?;
        tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            ViewKind::Detail,
            "[:b ?name]",
            false,
            Default::default(),
        )
        .await?;
        tonk_cli::data_ops::concept_add(
            &test.site,
            "note",
            &["title:text:one".into()],
            Some("a note"),
            Default::default(),
        )
        .await?;
        tonk_cli::data_ops::assert_op(
            &test.site,
            "note",
            None,
            &["--title".into(), "Write".into()],
        )
        .await?;
        let before = test
            .site
            .branch()
            .await?
            .handle()
            .revision()
            .expect("revision before explicit home")
            .edition
            .value();

        let out = tonk_cli::data_ops::view_add(
            &test.site,
            "note",
            ViewKind::Directory,
            "[:ul ... (distinct [:li ?title])]",
            true,
            Default::default(),
        )
        .await?;
        assert!(out.contains("set the home to note"), "{out}");
        let after = test
            .site
            .branch()
            .await?
            .handle()
            .revision()
            .expect("revision after explicit home")
            .edition
            .value();
        assert_eq!(after, before + 1);

        assert_eq!(home(&test).await?, ["xyz.tonk/note"]);
        Ok(())
    }
}

mod when_defining_an_element {
    use super::*;
    use tonk_cli::data_ops::element_add;
    use tonk_cli::elements;
    use tonk_cli::shape::Texts;

    const TAG: &str = "tally-widget";

    fn texts(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = |(name, text): &(&str, &str)| ((*name).to_owned(), (*text).to_owned());
        pairs.iter().map(owned).collect()
    }

    fn names(pairs: &[(String, String)]) -> Vec<&str> {
        pairs.iter().map(|(name, _)| &**name).collect()
    }

    #[dialog_common::test]
    async fn it_lists_the_element_under_its_tag_with_its_methods() -> Result<()> {
        let test = TestSite::new().await?;
        let methods = texts(&[
            ("disconnected", "(self) => {}"),
            ("connected", "(self) => { self.textContent = \"hi\"; }"),
        ]);
        let written = Texts {
            methods: &methods,
            ..Default::default()
        };
        element_add(
            &test.site,
            TAG,
            "A running tally",
            written,
            Default::default(),
        )
        .await?;

        let listed = elements::list(&test.site).await?;
        let ours: Vec<_> = listed.iter().filter(|one| one.tag == TAG).collect();
        assert_eq!(ours.len(), 1, "{listed:?}");
        assert_eq!(ours[0].methods, vec!["connected", "disconnected"]);
        assert_eq!(ours[0].entity.as_str(), "tonk:element/tally-widget");
        assert_eq!(
            elements::methods_of(&test.site, TAG).await?[0].1,
            "(self) => { self.textContent = \"hi\"; }"
        );
        Ok(())
    }

    /// Each text is a fact of its own: one changed takes the place of the one
    /// before it, and leaves the others.
    #[dialog_common::test]
    async fn it_changes_what_it_names_and_leaves_the_rest() -> Result<()> {
        let test = TestSite::new().await?;
        let methods = texts(&[("connected", "(self) => 1"), ("bump", "(self) => 2")]);
        let attributes = texts(&[("start", "0")]);
        let getters = texts(&[("value", "(self) => 3")]);
        let setters = texts(&[("value", "(self, next) => 4")]);
        let first = Texts {
            methods: &methods,
            attributes: &attributes,
            getters: &getters,
            setters: &setters,
        };
        element_add(
            &test.site,
            TAG,
            "A running tally",
            first,
            Default::default(),
        )
        .await?;

        let methods = texts(&[("connected", "(self) => 5")]);
        let second = Texts {
            methods: &methods,
            ..Default::default()
        };
        element_add(
            &test.site,
            TAG,
            "A running tally",
            second,
            Default::default(),
        )
        .await?;

        let now = elements::methods_of(&test.site, TAG).await?;
        assert_eq!(
            now,
            texts(&[("bump", "(self) => 2"), ("connected", "(self) => 5")])
        );
        assert_eq!(elements::attributes_of(&test.site, TAG).await?, attributes);
        for (field, held) in [("getter", &getters), ("setter", &setters)] {
            assert_eq!(elements::entries_of(&test.site, TAG, field).await?, *held);
        }
        Ok(())
    }

    #[dialog_common::test]
    async fn it_gives_each_tag_a_definition_of_its_own() -> Result<()> {
        let test = TestSite::new().await?;
        for (tag, name) in [("a-one", "connected"), ("b-two", "disconnected")] {
            let methods = texts(&[(name, "(self) => 1")]);
            let written = Texts {
                methods: &methods,
                ..Default::default()
            };
            element_add(
                &test.site,
                tag,
                "The same words",
                written,
                Default::default(),
            )
            .await?;
        }
        let a = elements::methods_of(&test.site, "a-one").await?;
        let b = elements::methods_of(&test.site, "b-two").await?;
        assert_eq!(
            (names(&a), names(&b)),
            (vec!["connected"], vec!["disconnected"])
        );
        assert!(elements::methods_of(&test.site, "c-none").await?.is_empty());
        assert!(
            elements::entries_of(&test.site, "a-one", "nonesuch")
                .await?
                .is_empty()
        );
        Ok(())
    }
}
