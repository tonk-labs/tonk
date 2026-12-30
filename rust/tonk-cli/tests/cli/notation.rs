//! Behavioural tests for the notation surface:
//! evaluation, error reporting, output rendering, schema
//! introspection, and the bundled guide.

mod when_evaluating_a_document {
    use anyhow::Result;
    use tonk_cli::eval::Options;

    use crate::common::{ATTRIBUTE_DECL, CONCEPT_DECL, TestSite};

    /// A space that has the task concept, with the tasks `text` asserts.
    async fn tasks(text: &str) -> Result<TestSite> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline(text).await?;
        Ok(test)
    }

    /// What `question` finds, a row of notation each.
    async fn found(test: &TestSite, question: &str) -> Result<Vec<String>> {
        let answer = test.eval_inline(question).await?;
        let rows = answer.response.matches_after.into_iter();
        Ok(rows
            .flat_map(|block| block.results)
            .map(|row| row.text)
            .collect())
    }

    #[dialog_common::test]
    async fn it_answers_a_question_with_the_facts_it_found() -> Result<()> {
        let test = tasks(
            r#"
(assert (task:milk :task/title "Buy milk" :task/done false))
(assert (task:tea :task/title "Make tea" :task/done true))
"#,
        )
        .await?;
        assert_eq!(
            found(
                &test,
                "(select (?t :tonk/task {:title ?title :done false}))"
            )
            .await?,
            [r#"(task:milk :tonk/task {:done false :title "Buy milk"})"#]
        );
        // Two premises that share `?t` keep what both hold of.
        assert_eq!(
            found(
                &test,
                "(select (?t :task/title ?title) (?t :task/done true))"
            )
            .await?,
            [r#"(task:tea :task/title "Make tea")"#]
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_names_each_question_of_a_document() -> Result<()> {
        let test = tasks(r#"(assert (task:milk :task/title "Buy milk"))"#).await?;
        let answer = test
            .eval_inline("(select (?t :task/title ?title))\n(select (?t :task/done ?done))")
            .await?;
        let blocks = answer.response.matches_after.iter();
        let counts: Vec<_> = blocks.map(|block| block.results.len()).collect();
        assert_eq!(counts, [1, 0]);
        Ok(())
    }

    #[dialog_common::test]
    async fn it_takes_back_what_it_says_to_retract() -> Result<()> {
        let test = tasks(r#"(assert (task:milk :task/title "Buy milk" :task/done false))"#).await?;
        test.eval_inline("(retract (task:milk :task/title _))")
            .await?;
        assert!(
            found(&test, "(select (?t :task/title ?title))")
                .await?
                .is_empty()
        );
        assert_eq!(
            found(&test, "(select (?t :task/done ?done))").await?,
            ["(task:milk :task/done false)"]
        );
        Ok(())
    }

    /// A dry run says what it would write, and writes nothing.
    /// A command that nothing in the space acts on is accepted and does
    /// nothing, so the answer names it.
    #[dialog_common::test]
    async fn it_says_which_commands_nothing_acted_on() -> Result<()> {
        let test = TestSite::new().await?;
        let declared = r#"(concept :light/on :the app.light/on :as boolean)
(concept :light/switch :the app.light/switch :as {:lamp entity})
(concept :light/break :the app.light/break :as {:lamp entity})
(rule (assert (?lamp :light/on true))
  (_ :light/switch! {:lamp ?lamp}))"#;
        test.eval_inline(declared).await?;
        let sent = "(:light/switch! {:lamp lamp:1})\n(:light/break! {:lamp lamp:1})";
        let outcome = test.eval_inline(sent).await?;
        assert_eq!(outcome.unheard, ["app.light/break"]);
        let lit = test.eval_inline("(select (?lamp :light/on true))").await?;
        assert!(lit.stdout.contains("lamp:1"), "{}", lit.stdout);
        assert!(lit.unheard.is_empty());
        Ok(())
    }

    #[dialog_common::test]
    async fn it_does_not_commit_a_dry_run() -> Result<()> {
        let test = tasks(r#"(assert (task:real :task/title "Real task"))"#).await?;
        let before = test.tree_root().await?;
        let dry_run = || Options {
            dry_run: true,
            ..Options::default()
        };
        let drafted = test
            .eval_inline_with(r#"(assert (task:t :task/title "Drafted"))"#, dry_run())
            .await?;
        assert!(!drafted.committed);
        assert_eq!(drafted.response.commits.claims, 1);
        assert_eq!(
            drafted.response.revision_before,
            drafted.response.revision_after
        );
        assert_eq!(test.tree_root().await?, before);

        let asked = test
            .eval_inline_with("(select (?t :task/title ?title))", dry_run())
            .await?;
        assert_eq!(asked.response.matches_after[0].results.len(), 1);
        Ok(())
    }

    /// A claim can reference a blob entity, and the blob concept from
    /// the standard library can describe it.
    #[dialog_common::test]
    async fn it_references_blob_entities_from_notation() -> Result<()> {
        let test = TestSite::new().await?;
        // A 32-byte hash in base58, as `tonk blob add` would print.
        let outcome = test
            .eval_inline(
                r#"
(assert (blob:AsimTVBhbHkeicMyxturKmMKGWDLW8YyaQpEqhk6JsyM
  :blob/content-type "image/png" :blob/name "vacation.png"))
"#,
            )
            .await?;
        assert!(outcome.committed);
        assert_eq!(outcome.response.commits.claims, 2);
        Ok(())
    }
}

mod when_reporting_errors {
    use anyhow::Result;

    use crate::common::TestSite;
    use tonk_cli::Coded;
    use tonk_cli::ExitCode;
    use tonk_cli::eval::EvalError;

    #[dialog_common::test]
    async fn it_says_where_a_document_does_not_read() -> Result<()> {
        let test = TestSite::new().await?;
        let error = test.eval_inline("\n  (select (?x").await.unwrap_err();
        assert!(matches!(error, EvalError::Parse(_)), "{error:?}");
        assert_eq!(error.exit_code(), ExitCode::ParseError);
        assert!(error.to_string().contains("<inline>:2:"), "{error}");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_says_where_a_name_is_unknown_and_writes_nothing() -> Result<()> {
        let test = TestSite::new().await?;
        let before = test.tree_root().await?;
        let error = test
            .eval_inline(
                "(concept :note/body :the xyz.tonk.note/body :as text)\n\
                 (assert (note:one :note/nope \"x\"))",
            )
            .await
            .unwrap_err();
        assert!(matches!(error, EvalError::Analyze(_)), "{error:?}");
        assert_eq!(error.exit_code(), ExitCode::AnalyzeError);
        assert!(error.to_string().contains("<inline>:2:"), "{error}");
        assert_eq!(test.tree_root().await?, before);
        Ok(())
    }
}

mod when_rendering_query_output {
    use anyhow::Result;
    use tonk_cli::eval::{Options, Source, run_against_site};

    use crate::common::{ATTRIBUTE_DECL, CONCEPT_DECL, TestSite};

    /// The rows are facts, and the envelope is comments, so what a question
    /// prints is a document: `assert` around a row writes the same fact.
    #[dialog_common::test]
    async fn it_prints_a_document() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline(r#"(assert (task:ax :task/title "Buy \"milk\"" :task/done false))"#)
            .await?;
        let outcome = test.eval_inline("(select (?t :task/title ?title))").await?;
        let rows: Vec<&str> = outcome.stdout.lines().collect();
        let rows: Vec<&str> = rows
            .into_iter()
            .filter(|row| row.starts_with('('))
            .collect();
        assert_eq!(rows, [r#"(task:ax :task/title "Buy \"milk\"")"#]);

        let copy = TestSite::new().await?;
        copy.eval_inline(ATTRIBUTE_DECL).await?;
        let text: String = outcome
            .stdout
            .lines()
            .map(|line| match line.starts_with('(') {
                true => format!("(assert {line})\n"),
                false => format!("{line}\n"),
            })
            .collect();
        let written = run_against_site(&copy.site, Source::Inline(text), Options::default());
        assert_eq!(written.await?.response.commits.claims, 1);
        Ok(())
    }
}

mod when_introspecting_the_schema {
    use anyhow::Result;
    use tonk_cli::schema;

    use crate::common::{ATTRIBUTE_DECL, CONCEPT_DECL, TestSite};

    #[dialog_common::test]
    async fn it_prints_a_document_that_declares_the_same_concepts() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;

        test.eval_inline("(concept :task/due :the xyz.tonk.task/due :as (option text))")
            .await?;

        let rendered = schema::render(&test.site).await?;
        for declared in [
            "(concept :task/due :the xyz.tonk.task/due :as (option text))",
            r#"(concept :task/title :the xyz.tonk.task/title :as text @description "task title")"#,
            "(concept :tonk/task :the xyz.tonk/task :as {:done boolean :title text}",
        ] {
            assert!(rendered.contains(declared), "`{declared}` in:\n{rendered}");
        }
        let fresh = TestSite::new().await?;
        assert!(fresh.eval_inline(&rendered).await?.committed);
        assert_eq!(schema::render(&fresh.site).await?, rendered);
        Ok(())
    }
}

mod when_serving_the_guide {
    use crate::common;
    use tonk_cli::eval::{self, Source};
    use tonk_cli::guide;

    /// The blocks of notation in `body`: the line each begins at, the words
    /// it is refused with where it shows a mistake, and its text.
    fn examples(topic: &str, body: &str) -> Vec<(String, Option<String>, String)> {
        let mut examples = Vec::new();
        let mut lines = body.lines().enumerate();
        while let Some((at, line)) = lines.next() {
            let Some(tag) = line.trim_start().strip_prefix("```clj") else {
                continue;
            };
            let refused = tag.trim().strip_prefix("error=\"");
            let refused = refused.map(|words| words.trim_end_matches('"').to_string());
            let text = lines.by_ref().map(|(_, line)| line);
            let text: Vec<_> = text.take_while(|line| line.trim() != "```").collect();
            examples.push((format!("{topic}:{}", at + 1), refused, text.join("\n")));
        }
        examples
    }

    /// Every example is a whole document that a new space takes, or is
    /// refused by with the words the guide says.
    #[dialog_common::test]
    async fn it_shows_examples_that_run() -> anyhow::Result<()> {
        let test = common::TestSite::new().await?;
        let mut wrong = Vec::new();
        let mut count = 0;
        for topic in guide::TOPICS {
            let body = guide::topic(topic).expect("an advertised topic has a body");
            assert!(!body.contains("```yaml"), "{topic} has YAML in it");
            for (at, refused, text) in examples(topic, body) {
                count += 1;
                let options = eval::Options {
                    dry_run: true,
                    ..eval::Options::default()
                };
                let ran = eval::run_against_site(&test.site, Source::Inline(text), options).await;
                match (ran, refused) {
                    (Ok(_), None) => {}
                    (Err(error), Some(words)) if error.to_string().contains(&words) => {}
                    (Ok(_), Some(words)) => wrong.push(format!("{at}: ran, and says {words:?}")),
                    (Err(error), _) => wrong.push(format!("{at}: {error}")),
                }
            }
        }
        assert!(count > 0, "the guides show no notation");
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
        Ok(())
    }

    /// The guide's rename, sent to a space for the space itself, renames it.
    #[dialog_common::test]
    async fn it_renames_a_space_as_the_guide_says() -> anyhow::Result<()> {
        let test = common::TestSite::new().await?;
        let body = guide::topic("spaces").expect("the guide of spaces");
        let (_, _, rename) = examples("spaces", body)
            .into_iter()
            .find(|(_, _, text)| text.contains("rename-repository!"))
            .expect("an example that renames");
        let space = test.site.repository.did().to_string();
        test.eval_inline(&rename.replace("urn:example:authorized-space", &space))
            .await?;
        let named = test
            .eval_inline(&format!("(select ({space} :repo/name ?name))"))
            .await?;
        assert!(
            named.stdout.contains("\"New space name\""),
            "{}",
            named.stdout
        );
        Ok(())
    }

    #[dialog_common::test]
    fn it_returns_each_topic_body() {
        assert!(
            guide::topic("glossary")
                .unwrap()
                .contains("A **fact** relates")
        );
        assert!(
            guide::topic("notation")
                .unwrap()
                .contains("(concept :task/title")
        );
        assert!(guide::topic("spaces").unwrap().contains("TONK_SPACE"));
        assert!(guide::topic("tutorial").unwrap().contains("tonk assert"));
        assert!(guide::topic("sync").unwrap().contains("upstream"));
        assert!(guide::topic("views").unwrap().contains("(view/html"));
        assert!(
            guide::topic("events")
                .unwrap()
                .contains("(rule (_ :counter/increment!")
        );
        assert!(
            guide::topic("routes")
                .unwrap()
                .contains(":route/path \"/notes\"")
        );
        assert!(guide::topic("bogus").is_none());
    }

    #[dialog_common::test]
    fn it_returns_the_full_guide_for_all() {
        assert!(guide::GUIDE.starts_with("# Glossary"));
        for topic in guide::TOPICS {
            let heading = guide::topic(topic)
                .expect("topic body")
                .lines()
                .next()
                .unwrap();
            assert!(guide::GUIDE.contains(heading), "full guide omits {topic}");
        }
    }

    #[dialog_common::test]
    fn it_resolves_every_advertised_topic() {
        // `TOPICS`, the `topic()` match arms, and the unknown-topic
        // error message are three hand-synced lists. Drive the test
        // off `TOPICS` so a name advertised there but missing a match
        // arm (or vice versa) is caught.
        for name in guide::TOPICS {
            let body =
                guide::topic(name).unwrap_or_else(|| panic!("advertised topic {name} has no body"));
            assert!(!body.is_empty(), "topic {name} is empty");
            assert!(
                guide::description(name).is_some(),
                "topic {name} lacks summary"
            );
        }
        assert!(guide::topic("bogus").is_none());
    }
}

mod eval_home {
    use anyhow::Result;
    use tonk_cli::eval::{self, Source};

    use crate::common;

    const TODO_DIRECTORY_VIEW: &str = r#"
(concept :todo-view/directory :the xyz.tonk.todo.view/directory :as {:html any})
(view/html (tonk:tonk/todo :todo-view/directory ?view)
  (?this :tonk/todo {:title ?title})
  (?view = [:ul ... (distinct [:li ?title])]))
"#;

    async fn seed_todo(test: &common::TestSite) -> Result<()> {
        tonk_cli::data_ops::concept_add(
            &test.site,
            "todo",
            &["title:text:one".into()],
            Some("a todo"),
            Default::default(),
        )
        .await?;
        tonk_cli::data_ops::assert_op(
            &test.site,
            "todo",
            None,
            &["--title".into(), "Write".into()],
        )
        .await?;
        Ok(())
    }

    /// The page the space opens on: what its name refers to, and the views
    /// that draw it.
    async fn home(test: &common::TestSite) -> Result<(String, Vec<String>)> {
        let home = tonk_cli::views::entity_for_name(&test.site, "tonk/space").await?;
        let rules =
            tonk_cli::views::rules_of(&test.site, tonk_cli::authoring::SPACE_HOME_VIEW).await?;
        let rules = rules.iter().map(ToString::to_string).collect();
        Ok((home.expect("a space has a home").to_string(), rules))
    }

    #[dialog_common::test]
    async fn it_installs_a_view_and_home_in_one_eval_commit() -> Result<()> {
        let test = common::TestSite::new().await?;
        seed_todo(&test).await?;
        let before = test
            .site
            .branch()
            .await?
            .handle()
            .revision()
            .expect("revision before eval home")
            .edition
            .value();

        eval::run_against_site(
            &test.site,
            Source::Inline(TODO_DIRECTORY_VIEW.to_owned()),
            eval::Options {
                home: Some("todo".to_owned()),
                ..eval::Options::default()
            },
        )
        .await?;

        let after = test
            .site
            .branch()
            .await?
            .handle()
            .revision()
            .expect("revision after eval home")
            .edition
            .value();
        assert_eq!(after, before + 1, "view and home must share one commit");

        let (entity, rules) = home(&test).await?;
        assert_eq!(entity, "xyz.tonk.space/home:");
        assert_eq!(rules.len(), 1, "{rules:?}");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_accepts_a_home_concept_declared_in_the_same_document() -> Result<()> {
        let test = common::TestSite::new().await?;
        let doc = format!(
            "(concept :todo/title :the xyz.tonk.todo/title :as text)\n\
             (concept :tonk/todo :the xyz.tonk/todo :as {{:title text}})\n\
             (rule (deduce (?this :tonk/todo {{:title ?title}})) (?this :todo/title ?title))\n\
             (assert (todo:write :todo/title \"Write\"))\n{TODO_DIRECTORY_VIEW}"
        );
        eval::run_against_site(
            &test.site,
            Source::Inline(doc),
            eval::Options {
                home: Some("todo".to_owned()),
                ..eval::Options::default()
            },
        )
        .await?;

        assert_eq!(home(&test).await?.0, "xyz.tonk.space/home:");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_previews_eval_home_without_mutating() -> Result<()> {
        let test = common::TestSite::new().await?;
        seed_todo(&test).await?;
        let before = test.site.branch().await?.handle().revision();

        let outcome = eval::run_against_site(
            &test.site,
            Source::Inline(TODO_DIRECTORY_VIEW.to_owned()),
            eval::Options {
                dry_run: true,
                home: Some("todo".to_owned()),
                ..eval::Options::default()
            },
        )
        .await?;

        assert!(!outcome.committed);
        assert_eq!(
            outcome.response.revision_before,
            outcome.response.revision_after
        );
        assert_eq!(test.site.branch().await?.handle().revision(), before);
        assert_eq!(home(&test).await?, ("xyz.tonk/blank:".into(), Vec::new()));
        Ok(())
    }

    #[dialog_common::test]
    async fn it_rejects_eval_home_for_an_unknown_concept_without_mutating() -> Result<()> {
        let test = common::TestSite::new().await?;
        seed_todo(&test).await?;
        let before = test.site.branch().await?.handle().revision();

        let error = eval::run_against_site(
            &test.site,
            Source::Inline(TODO_DIRECTORY_VIEW.to_owned()),
            eval::Options {
                home: Some("missing".to_owned()),
                ..eval::Options::default()
            },
        )
        .await
        .expect_err("an unknown home concept must fail analysis");

        assert!(matches!(error, eval::EvalError::Analyze(_)), "{error}");
        assert_eq!(test.site.branch().await?.handle().revision(), before);
        Ok(())
    }
}
