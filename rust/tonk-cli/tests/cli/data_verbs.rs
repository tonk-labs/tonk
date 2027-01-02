use anyhow::Result;

use crate::common::{
    ATTRIBUTE_DECL, CONCEPT_DECL, NOTE_ATTRIBUTE_DECL, NOTE_CONCEPT_DECL, TestSite,
};

// The verbs are exercised through the library handlers, not the binary,
// to avoid spawning a subprocess. Each handler returns its rendered
// stdout + an ExitCode.

/// Pull every raw `(the, ?of, ?is)` claim for a bare attribute URI
/// directly off `main` — bypasses the concept query entirely, so it
/// can tell a single-field retraction (one attribute's claims gone,
/// the rest untouched) apart from a whole-instance retraction (every
/// attribute's claims gone). A concept-completeness query can't make
/// that distinction: it requires every `with:` field bound, so it
/// stops matching the row the instant *any* field is missing.
async fn select_claims(test: &TestSite, the: &str) -> Result<Vec<dialog_query::Claim>> {
    use anyhow::anyhow;
    use dialog_corpus::Relation;
    use dialog_query::{AttributeQuery, Output as _, Term, attribute};

    let attr: Relation = the
        .parse()
        .map_err(|e| anyhow!("{the} should be a valid attribute URI: {e:?}"))?;
    let the_term: attribute::Relation = attr.into();
    let session = test.site.branch().await?;
    session
        .handle()
        .query()
        .select(AttributeQuery::new(
            Term::from(the_term),
            Term::<dialog_corpus::Entity>::var("of"),
            Term::<dialog_query::Any>::var("is"),
            Term::<Vec<u8>>::blank(),
            None,
        ))
        .perform(&test.site.operator)
        .try_vec()
        .await
        .map_err(|e| anyhow!("{the} query failed: {e:?}"))
}

mod when_rendering_a_concept_schema_subset {
    use super::*;
    use crate::common::VIEW_DECL;

    #[dialog_common::test]
    async fn it_emits_only_the_named_concepts_notation() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        // A second concept on the branch that must NOT appear.
        test.eval_inline(VIEW_DECL).await?;
        let out = tonk_cli::data_ops::schema_subset(&test.site, "task").await?;
        assert!(
            out.contains("(concept :tonk/task :the xyz.tonk/task :as {:done boolean :title text}"),
            "subset should carry the concept block:\n{out}"
        );
        assert!(
            out.contains("(concept :task/title :the xyz.tonk.task/title :as text"),
            "subset should carry the referenced attribute decls:\n{out}"
        );
        assert!(
            !out.contains("task-view"),
            "subset must not leak other concepts:\n{out}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_resubmits_cleanly_on_a_fresh_site() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let out = tonk_cli::data_ops::schema_subset(&test.site, "task").await?;
        // Same format as `tonk show --notation`: the subset is a valid
        // notation document a fresh branch accepts wholesale.
        let fresh = TestSite::new().await?;
        fresh.eval_inline(&out).await?;
        let described = tonk_cli::data_ops::schema_subset(&fresh.site, "task").await?;
        assert!(
            described.contains("(concept :tonk/task "),
            "re-submitted subset should reconstruct the concept:\n{described}"
        );
        Ok(())
    }
}

mod when_the_concept_is_unknown {
    use super::*;

    #[dialog_common::test]
    async fn it_errors_with_a_known_concepts_list() -> anyhow::Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let err = tonk_cli::data_ops::schema_subset(&test.site, "widget")
            .await
            .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("task"),
            "unknown-concept error should list known concepts: {msg}"
        );
        Ok(())
    }
}

mod when_reading_instances {
    use super::*;

    #[dialog_common::test]
    async fn it_lists_all_instances_of_a_concept() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline(
            "(assert (task:one :task/title \"alpha\" :task/done false))(assert (task:two :task/title \"beta\" :task/done false))",
        )
        .await?;
        let out = tonk_cli::data_ops::query(&test.site, "task", false).await?;
        assert!(
            out.contains("alpha") && out.contains("beta"),
            "list should show both:\n{out}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_emits_json_when_requested() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline("(assert (task:one :task/title \"gamma\" :task/done false))")
            .await?;
        let out = tonk_cli::data_ops::query(&test.site, "task", true).await?;
        assert!(
            out.trim_start().starts_with('{') || out.trim_start().starts_with('['),
            "json output:\n{out}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_gets_a_single_instance_by_entity() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let outcome = test
            .eval_inline("(assert (task:t :task/title \"delta\" :task/done false))")
            .await?;
        assert!(
            outcome.response.commits.entities.contains("task:t"),
            "{:?}",
            outcome.response.commits
        );

        let out = tonk_cli::data_ops::get(&test.site, "task", "task:t", false).await?;
        assert!(
            out.contains("delta"),
            "get should show the fetched instance:\n{out}"
        );
        Ok(())
    }
}

// `task` (see `CONCEPT_DECL`) has two fields, and its record holds both, so
// a new one needs both flags: with one missing the command line is refused
// before anything is written.
mod when_asserting_a_new_instance {
    use super::*;

    #[dialog_common::test]
    async fn it_commits_an_instance_from_typed_flags() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let argv = vec![
            "--title".to_string(),
            "Write the plan".to_string(),
            "--done".to_string(),
            "false".to_string(),
        ];
        tonk_cli::data_ops::assert_op(&test.site, "task", None, &argv).await?;
        // Verify it landed: list should now show the title.
        let out = tonk_cli::data_ops::query(&test.site, "task", false).await?;
        assert!(
            out.contains("Write the plan"),
            "added instance should appear in list:\n{out}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_errors_enumerating_valid_flags_on_unknown_field() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let argv = vec!["--nope".to_string(), "x".to_string()];
        let err = tonk_cli::data_ops::assert_op(&test.site, "task", None, &argv)
            .await
            .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("title"),
            "error should enumerate valid flags:\n{msg}"
        );
        Ok(())
    }

    /// The usage line is what an agent reads on every mis-shaped
    /// write, so it has to be a command that runs, not a sketch of
    /// one. It used to render `tonk … task`, with a literal ellipsis
    /// where the verb belongs.
    #[dialog_common::test]
    async fn it_renders_a_runnable_usage_line() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let argv = vec!["--nope".to_string(), "x".to_string()];

        let mint = tonk_cli::data_ops::assert_op(&test.site, "task", None, &argv)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            mint.contains("Usage: tonk assert task "),
            "mint form should name the verb and the concept:\n{mint}"
        );
        assert!(
            mint.contains("--title <TEXT>"),
            "mint form should name the required flags:\n{mint}"
        );
        assert!(!mint.contains('…'), "no placeholder ellipsis:\n{mint}");

        // The supersede form takes the entity between the concept and
        // the flags, so its usage line has to show that too.
        test.eval_inline("(assert (task:chore :task/title \"Chore\" :task/done false))")
            .await?;
        let supersede =
            tonk_cli::data_ops::assert_op(&test.site, "task", Some("task:chore"), &argv)
                .await
                .unwrap_err()
                .to_string();
        assert!(
            supersede.contains("Usage: tonk assert task <ENTITY>"),
            "supersede form should show where the entity goes:\n{supersede}"
        );
        assert!(
            !supersede.contains('…'),
            "no placeholder ellipsis:\n{supersede}"
        );
        Ok(())
    }
}

mod when_superseding_and_retracting {
    use super::*;

    #[dialog_common::test]
    async fn it_overwrites_a_field_on_a_named_entity() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline("(assert (task:t1 :task/title \"old\" :task/done false))")
            .await?;
        let updated = tonk_cli::data_ops::assert_op(
            &test.site,
            "task",
            Some("task:t1"),
            &["--title".into(), "new".into()],
        )
        .await?;
        assert!(updated.contains("current state:"), "{updated}");
        assert!(updated.contains(":title \"new\""), "{updated}");
        assert!(!updated.contains(":title \"old\""), "{updated}");
        let out = tonk_cli::data_ops::get(&test.site, "task", "task:t1", false).await?;
        assert!(
            out.contains("new") && !out.contains("old"),
            "set should overwrite:\n{out}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_rejects_set_with_no_fields_supplied() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline("(assert (task:t1b :task/title \"old\" :task/done false))")
            .await?;
        let err = tonk_cli::data_ops::assert_op(&test.site, "task", Some("task:t1b"), &[])
            .await
            .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("at least one"),
            "empty set should be rejected:\n{msg}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_retracts_a_single_field() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline("(assert (task:t2 :task/title \"retract-me\" :task/done false))")
            .await?;
        tonk_cli::data_ops::retract(
            &test.site,
            "task",
            "task:t2",
            Some("title"),
            Default::default(),
        )
        .await?;
        // After retracting its only declared field, the concept
        // query no longer matches it (a concept query requires
        // every field present).
        let out = tonk_cli::data_ops::query(&test.site, "task", false).await?;
        assert!(
            !out.contains("retract-me"),
            "retracted field should drop the row from the concept query:\n{out}"
        );
        // The `list`/`get` check above can't tell a single-field
        // retraction apart from a whole-instance wipe — the
        // concept-completeness query drops the row either way.
        // Go around it and check the *other* field's raw claim
        // directly: it must survive a retraction of `title`.
        let title_claims = select_claims(&test, "xyz.tonk.task/title").await?;
        assert!(
            title_claims.is_empty(),
            "retracted `title` field should leave no claim: {title_claims:?}"
        );
        let done_claims = select_claims(&test, "xyz.tonk.task/done").await?;
        assert_eq!(
            done_claims.len(),
            1,
            "untouched `done` field's claim must survive a retraction of `title` alone, got: {done_claims:?}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_retracts_a_whole_instance() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline("(assert (task:t3 :task/title \"gone-entirely\" :task/done false))")
            .await?;
        tonk_cli::data_ops::retract(&test.site, "task", "task:t3", None, Default::default())
            .await?;
        let out = tonk_cli::data_ops::query(&test.site, "task", false).await?;
        assert!(
            !out.contains("gone-entirely"),
            "whole-instance rm should drop the row:\n{out}"
        );
        // Every field goes, not only the first.
        let title_claims = select_claims(&test, "xyz.tonk.task/title").await?;
        assert!(
            title_claims.is_empty(),
            "whole-instance rm should leave no `title` claim: {title_claims:?}"
        );
        let done_claims = select_claims(&test, "xyz.tonk.task/done").await?;
        assert!(
            done_claims.is_empty(),
            "whole-instance rm should leave no `done` claim: {done_claims:?}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_errors_enumerating_valid_fields_on_an_unknown_rm_field() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline("(assert (task:t4 :task/title \"x\" :task/done false))")
            .await?;
        let err = tonk_cli::data_ops::retract(
            &test.site,
            "task",
            "task:t4",
            Some("nope"),
            Default::default(),
        )
        .await
        .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("title"),
            "error should enumerate valid fields:\n{msg}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_rejects_superseding_a_nonexistent_entity() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        // No instance seeded: a typo'd (or missing) entity must not
        // silently mint a partial orphan — the validation-backdoor
        // test from the spec.
        let err = tonk_cli::data_ops::assert_op(
            &test.site,
            "task",
            Some("task:no-such"),
            &["--title".into(), "x".into()],
        )
        .await
        .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("no task instance at 'task:no-such'"),
            "supersede against a nonexistent entity must fail loudly:\n{msg}"
        );
        assert!(
            msg.contains("tonk query task"),
            "the error should point at `tonk query`:\n{msg}"
        );
        // And nothing landed: the branch has no task rows at all.
        let out = tonk_cli::data_ops::query(&test.site, "task", false).await?;
        assert!(
            !out.contains("\"x\""),
            "no partial orphan may be minted:\n{out}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_hints_the_supersede_form_on_missing_required_fields() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        // Mint form with a required field missing — the agent who
        // meant to supersede and forgot the entity lands here, so
        // the error must point at the right fix.
        let err = tonk_cli::data_ops::assert_op(
            &test.site,
            "task",
            None,
            &["--title".into(), "only-title".into()],
        )
        .await
        .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("pass the entity before the flags"),
            "missing-required error should hint the supersede form:\n{msg}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_reports_no_instance_before_no_fields_for_a_bad_entity() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        // A misplaced bare token with no flags at all: the entity
        // check must win, so the error names the real problem (no
        // such instance), not the missing flags.
        let err = tonk_cli::data_ops::assert_op(&test.site, "task", Some("task:ghost"), &[])
            .await
            .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("no task instance at 'task:ghost'"),
            "a nonexistent entity should surface NoInstance even with zero flags:\n{msg}"
        );
        Ok(())
    }
}

// A field that no record says holds many values, and an assert adds one to
// those there are.
mod when_asserting_many_cardinality_fields {
    use super::*;

    #[dialog_common::test]
    async fn it_appends_a_value_instead_of_superseding() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(NOTE_ATTRIBUTE_DECL).await?;
        test.eval_inline(NOTE_CONCEPT_DECL).await?;
        test.eval_inline("(assert (note:n1 :note/body \"hello\" :note/tag* \"a\"))")
            .await?;
        tonk_cli::data_ops::assert_op(
            &test.site,
            "note",
            Some("note:n1"),
            &["--tag".into(), "b".into()],
        )
        .await?;
        let tag_claims = select_claims(&test, "xyz.tonk.note/tag").await?;
        assert_eq!(
            tag_claims.len(),
            2,
            "asserting a second value on a many-cardinality field must append, got: {tag_claims:?}"
        );
        let body_claims = select_claims(&test, "xyz.tonk.note/body").await?;
        assert_eq!(
            body_claims.len(),
            1,
            "the untouched one-cardinality field must keep exactly one claim: {body_claims:?}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_retracts_every_value_of_a_many_field() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(NOTE_ATTRIBUTE_DECL).await?;
        test.eval_inline(NOTE_CONCEPT_DECL).await?;
        test.eval_inline(
            "(assert (note:n2 :note/body \"hello\" :note/tag* \"a\" :note/tag* \"b\"))",
        )
        .await?;
        tonk_cli::data_ops::retract(
            &test.site,
            "note",
            "note:n2",
            Some("tag"),
            Default::default(),
        )
        .await?;
        let tag_claims = select_claims(&test, "xyz.tonk.note/tag").await?;
        assert!(
            tag_claims.is_empty(),
            "retract --field on a many field must retract every value: {tag_claims:?}"
        );
        let body_claims = select_claims(&test, "xyz.tonk.note/body").await?;
        assert_eq!(
            body_claims.len(),
            1,
            "the sibling field must survive: {body_claims:?}"
        );
        Ok(())
    }

    #[dialog_common::test]
    async fn it_marks_many_fields_in_the_dynamic_help() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(NOTE_ATTRIBUTE_DECL).await?;
        test.eval_inline(NOTE_CONCEPT_DECL).await?;
        let help =
            tonk_cli::data_ops::assert_op(&test.site, "note", None, &["--help".into()]).await?;
        assert!(
            help.contains("one of many"),
            "many-cardinality fields should be marked in --help:\n{help}"
        );
        Ok(())
    }
}

mod when_previewing_a_write {
    use super::*;
    use tonk_cli::data_ops::WriteOptions;

    fn preview() -> WriteOptions {
        WriteOptions {
            notation: false,
            dry_run: true,
            ..Default::default()
        }
    }

    /// The whole promise of `--dry-run` is that the branch is where it was.
    /// Asserting on the revision rather than on a later read is what
    /// catches a write that landed and was then made invisible some other
    /// way.
    async fn revision(test: &TestSite) -> Result<String> {
        let session = test.site.branch().await?;
        Ok(format!("{:?}", session.handle().revision()))
    }

    #[dialog_common::test]
    async fn it_mints_nothing_when_asserting() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let before = revision(&test).await?;

        let out = tonk_cli::data_ops::assert_op(
            &test.site,
            "task",
            None,
            &[
                "--title".into(),
                "Never committed".into(),
                "--done".into(),
                "false".into(),
                "--dry-run".into(),
            ],
        )
        .await?;

        assert!(out.contains("dry run"), "{out}");
        assert_eq!(revision(&test).await?, before);
        let listed = tonk_cli::data_ops::query(&test.site, "task", false).await?;
        assert!(!listed.contains("Never committed"), "{listed}");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_keeps_the_instance_when_retracting() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline("(assert (task:t1 :task/title \"Still here\" :task/done false))")
            .await?;
        let before = revision(&test).await?;

        let out =
            tonk_cli::data_ops::retract(&test.site, "task", "task:t1", Some("title"), preview())
                .await?;

        assert!(out.contains("dry run"), "{out}");
        assert_eq!(revision(&test).await?, before);
        let listed = tonk_cli::data_ops::query(&test.site, "task", false).await?;
        assert!(listed.contains("Still here"), "{listed}");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_declares_no_concept() -> Result<()> {
        let test = TestSite::new().await?;
        let before = revision(&test).await?;

        let out = tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into()],
            None,
            preview(),
        )
        .await?;

        assert!(out.contains("dry run"), "{out}");
        assert_eq!(revision(&test).await?, before);
        // The name is still free, which is the observable consequence:
        // a previewed declaration that reserved it would make the real
        // command fail with "already exists".
        tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into()],
            None,
            Default::default(),
        )
        .await?;
        Ok(())
    }

    #[dialog_common::test]
    async fn it_authors_no_view_and_leaves_the_home_alone() -> Result<()> {
        let test = TestSite::new().await?;
        tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into()],
            None,
            Default::default(),
        )
        .await?;
        let before = revision(&test).await?;

        let out = tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            tonk_cli::authoring::ViewKind::Detail,
            "[:b ?name]",
            false,
            preview(),
        )
        .await?;

        assert!(out.contains("dry run"), "{out}");
        // `view_add` auto-surfaces onto an unset home, so a preview that
        // committed would show up here even if the view itself did not.
        assert_eq!(revision(&test).await?, before);
        Ok(())
    }

    #[dialog_common::test]
    async fn it_repoints_no_home() -> Result<()> {
        let test = TestSite::new().await?;
        tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into()],
            None,
            Default::default(),
        )
        .await?;
        let before = revision(&test).await?;

        let out = tonk_cli::data_ops::home(&test.site, &["habit".into()], preview()).await?;

        assert!(out.contains("dry run"), "{out}");
        assert_eq!(revision(&test).await?, before);
        Ok(())
    }

    /// A concept with a field named like one of the switches keeps its
    /// field: the schema is the thing that cannot be spelled another way.
    #[dialog_common::test]
    async fn it_lets_a_field_win_a_name_collision() -> Result<()> {
        let test = TestSite::new().await?;
        tonk_cli::data_ops::concept_add(
            &test.site,
            "run",
            &["quiet:text:one".into()],
            None,
            Default::default(),
        )
        .await?;

        tonk_cli::data_ops::assert_op(&test.site, "run", None, &["--quiet".into(), "yes".into()])
            .await?;

        let listed = tonk_cli::data_ops::query(&test.site, "run", false).await?;
        assert!(listed.contains("yes"), "{listed}");
        Ok(())
    }

    #[dialog_common::test]
    async fn a_field_beginning_with_q_does_not_steal_the_quiet_short_flag() -> Result<()> {
        let test = TestSite::new().await?;
        tonk_cli::data_ops::concept_add(
            &test.site,
            "survey",
            &["question:text:one".into()],
            None,
            Default::default(),
        )
        .await?;

        tonk_cli::data_ops::assert_op(
            &test.site,
            "survey",
            None,
            &[
                "--question".into(),
                "yes".into(),
                "--dry-run".into(),
                "--no-sync".into(),
                "-q".into(),
            ],
        )
        .await?;
        Ok(())
    }
}

mod when_printing_notation_for_a_write {
    use super::*;
    use tonk_cli::data_ops::WriteOptions;

    fn notation() -> WriteOptions {
        WriteOptions {
            notation: true,
            ..Default::default()
        }
    }

    async fn revision(test: &TestSite) -> Result<String> {
        let session = test.site.branch().await?;
        Ok(format!("{:?}", session.handle().revision()))
    }

    #[dialog_common::test]
    async fn every_macro_returns_its_document_without_changing_the_branch() -> Result<()> {
        let test = TestSite::new().await?;

        let before = revision(&test).await?;
        let concept = tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into()],
            None,
            notation(),
        )
        .await?;
        assert!(concept.contains("(concept :tonk/habit "), "{concept}");
        assert_eq!(revision(&test).await?, before);

        tonk_cli::data_ops::concept_add(
            &test.site,
            "habit",
            &["name:text:one".into()],
            None,
            Default::default(),
        )
        .await?;

        let before = revision(&test).await?;
        let asserted = tonk_cli::data_ops::assert_op(
            &test.site,
            "habit",
            None,
            &["--name".into(), "Read".into(), "--notation".into()],
        )
        .await?;
        assert!(asserted.contains("(assert (habit:"), "{asserted}");
        assert!(asserted.contains(":habit/name \"Read\""), "{asserted}");
        assert_eq!(revision(&test).await?, before);

        let view = tonk_cli::data_ops::view_add(
            &test.site,
            "habit",
            tonk_cli::authoring::ViewKind::Detail,
            "[:b ?name]",
            false,
            notation(),
        )
        .await?;
        assert!(view.contains("(?this :habit-view/ui ?markup)"), "{view}");
        assert_eq!(revision(&test).await?, before);

        let home = tonk_cli::data_ops::home(&test.site, &["habit".into()], notation()).await?;
        assert!(home.contains("tonk/space"), "{home}");
        assert_eq!(revision(&test).await?, before);

        test.eval_inline("(assert (habit:reading :habit/name \"Read\"))")
            .await?;
        let before = revision(&test).await?;
        let retracted =
            tonk_cli::data_ops::retract(&test.site, "habit", "habit:reading", None, notation())
                .await?;
        assert!(
            retracted.contains("(retract (habit:reading :habit/name* _))"),
            "{retracted}"
        );
        assert_eq!(revision(&test).await?, before);
        Ok(())
    }
}

mod when_filtering_queries {
    use super::*;
    use tonk_cli::data_ops::query_filtered;

    #[dialog_common::test]
    async fn typed_filters_match_all_constraints_without_mutating_or_hiding_fields() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        test.eval_inline("(assert (task:a :task/title \"Launch=ready\" :task/done false))(assert (task:b :task/title \"Launch=ready\" :task/done true))(assert (task:c :task/title \"Other\" :task/done false))").await?;
        let before = test.tree_root().await?;
        let rows: serde_json::Value = serde_json::from_str(
            &query_filtered(
                &test.site,
                "task",
                true,
                &["title=Launch=ready".into(), "done=false".into()],
            )
            .await?,
        )?;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["title"], "Launch=ready");
        assert_eq!(rows[0]["done"], false);
        assert!(rows[0]["this"].as_str().unwrap().starts_with("task:"));
        let ambiguous: serde_json::Value = serde_json::from_str(
            &query_filtered(&test.site, "task", true, &["title=Launch=ready".into()]).await?,
        )?;
        assert_eq!(ambiguous.as_array().unwrap().len(), 2);
        let empty = query_filtered(&test.site, "task", true, &["title=missing".into()]).await?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&empty)?,
            serde_json::json!([])
        );
        assert_eq!(before, test.tree_root().await?);
        Ok(())
    }

    #[dialog_common::test]
    async fn invalid_filters_fail_and_text_is_quoted_as_data() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let before = test.tree_root().await?;
        for filters in [
            vec!["done=maybe".into()],
            vec!["unknown=x".into()],
            vec!["title".into()],
            vec!["done=true".into(), "done=false".into()],
        ] {
            assert!(
                query_filtered(&test.site, "task", true, &filters)
                    .await
                    .is_err()
            );
        }
        let text = "quoted \" value\") (assert (task:in :task/title \"injected\"))";
        let result = query_filtered(&test.site, "task", true, &[format!("title={text}")]).await?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&result)?,
            serde_json::json!([])
        );
        assert_eq!(before, test.tree_root().await?);
        Ok(())
    }
}

mod when_reporting_assert_verification {
    use super::*;

    #[dialog_common::test]
    async fn json_receipts_distinguish_commits_verification_and_dry_runs() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let created: serde_json::Value = serde_json::from_str(
            &tonk_cli::data_ops::assert_op(
                &test.site,
                "task",
                None,
                &[
                    "--title".into(),
                    "Receipt task".into(),
                    "--done".into(),
                    "false".into(),
                    "--json".into(),
                ],
            )
            .await?,
        )?;
        assert_eq!(created["schemaVersion"], "tonk.assert.v1");
        assert_eq!(created["committed"], true);
        assert_eq!(created["changed"], true);
        assert_eq!(created["verification"]["status"], "verified");
        assert_eq!(created["sync"]["push"], "no-upstream");
        let entity = created["entity"].as_str().expect("canonical entity");
        let before = test.tree_root().await?;
        let dry: serde_json::Value = serde_json::from_str(
            &tonk_cli::data_ops::assert_op(
                &test.site,
                "task",
                Some(entity),
                &[
                    "--done".into(),
                    "true".into(),
                    "--dry-run".into(),
                    "--json".into(),
                ],
            )
            .await?,
        )?;
        assert_eq!(dry["committed"], false);
        assert_eq!(dry["dryRun"], true);
        assert_eq!(dry["verification"]["status"], "not-run");
        assert_eq!(dry["sync"]["push"], "not-committed");
        assert_eq!(before, test.tree_root().await?);
        let updated: serde_json::Value = serde_json::from_str(
            &tonk_cli::data_ops::assert_op(
                &test.site,
                "task",
                Some(entity),
                &[
                    "--done".into(),
                    "true".into(),
                    "--no-sync".into(),
                    "--json".into(),
                ],
            )
            .await?,
        )?;
        assert_eq!(updated["verification"]["status"], "verified");
        assert_eq!(updated["verification"]["scope"], "local");
        assert_eq!(updated["verification"]["rows"][0]["done"], true);
        assert_eq!(updated["verification"]["rows"][0]["title"], "Receipt task");
        assert_eq!(updated["sync"]["push"], "disabled");
        let repeated: serde_json::Value = serde_json::from_str(
            &tonk_cli::data_ops::assert_op(
                &test.site,
                "task",
                Some(entity),
                &["--done".into(), "true".into(), "--json".into()],
            )
            .await?,
        )?;
        assert_eq!(repeated["entity"], updated["entity"]);
        assert_eq!(
            repeated["verification"]["rows"],
            updated["verification"]["rows"]
        );
        assert_eq!(repeated["verification"]["status"], "verified");
        assert_eq!(updated["changed"], true);
        assert_eq!(repeated["changed"], false, "{repeated}");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_says_an_identical_assert_changed_nothing() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(ATTRIBUTE_DECL).await?;
        test.eval_inline(CONCEPT_DECL).await?;
        let args = |json: bool| {
            let mut args: Vec<String> = vec![
                "--title".into(),
                "Same task".into(),
                "--done".into(),
                "false".into(),
            ];
            if json {
                args.push("--json".into());
            }
            args
        };
        let first = tonk_cli::data_ops::assert_op(&test.site, "task", None, &args(false)).await?;
        assert!(first.starts_with("asserted task"), "{first}");
        assert!(!first.contains("unchanged"), "{first}");

        let second = tonk_cli::data_ops::assert_op(&test.site, "task", None, &args(false)).await?;
        assert!(
            second.starts_with("unchanged: an identical task already exists"),
            "{second}"
        );
        assert!(!second.contains("claims:"), "{second}");

        let again: serde_json::Value = serde_json::from_str(
            &tonk_cli::data_ops::assert_op(&test.site, "task", None, &args(true)).await?,
        )?;
        assert_eq!(again["committed"], true);
        assert_eq!(again["changed"], false, "{again}");
        assert_eq!(again["revisionBefore"], again["revisionAfter"]);
        assert_eq!(again["verification"]["status"], "verified");
        Ok(())
    }
}

#[dialog_common::test]
async fn many_value_filters_select_a_value_and_receipts_preserve_the_other_values() -> Result<()> {
    let test = TestSite::new().await?;
    test.eval_inline(NOTE_ATTRIBUTE_DECL).await?;
    test.eval_inline(NOTE_CONCEPT_DECL).await?;
    test.eval_inline("(assert (note:n :note/body \"Keep both tags\" :note/tag* \"first\"))")
        .await?;
    let receipt: serde_json::Value = serde_json::from_str(
        &tonk_cli::data_ops::assert_op(
            &test.site,
            "note",
            Some("note:n"),
            &["--tag".into(), "second".into(), "--json".into()],
        )
        .await?,
    )?;
    assert_eq!(receipt["verification"]["status"], "verified");
    assert_eq!(receipt["verification"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(
        receipt["verification"]["rows"][0]["tag"],
        serde_json::json!(["first", "second"]),
        "the receipt holds the tag there was"
    );
    let filtered: serde_json::Value = serde_json::from_str(
        &tonk_cli::data_ops::query_filtered(&test.site, "note", true, &["tag=second".into()])
            .await?,
    )?;
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    assert_eq!(filtered[0]["tag"], serde_json::json!(["first", "second"]));
    assert_eq!(filtered[0]["body"], "Keep both tags");
    Ok(())
}

#[dialog_common::test]
async fn failed_push_is_distinct_from_a_verified_local_commit() -> Result<()> {
    let test = TestSite::new().await?;
    test.eval_inline(ATTRIBUTE_DECL).await?;
    test.eval_inline(CONCEPT_DECL).await?;
    tonk_cli::remote::add(&test.site, "offline", "http://127.0.0.1:9/ucan/", None).await?;
    tonk_cli::remote::set_upstream(&test.site, "offline").await?;
    let receipt: serde_json::Value = serde_json::from_str(
        &tonk_cli::data_ops::assert_op(
            &test.site,
            "task",
            None,
            &[
                "--title".into(),
                "Local success".into(),
                "--done".into(),
                "false".into(),
                "--json".into(),
            ],
        )
        .await?,
    )?;
    assert_eq!(receipt["committed"], true);
    assert_eq!(receipt["verification"]["status"], "verified");
    assert_eq!(receipt["sync"]["push"], "failed");
    assert!(receipt["sync"]["pushError"].as_str().is_some());
    assert!(
        tonk_cli::data_ops::query(&test.site, "task", false)
            .await?
            .contains("Local success")
    );
    Ok(())
}

#[dialog_common::test]
async fn json_schema_fields_keep_their_meaning_and_receipt_notation_conflicts() -> Result<()> {
    let test = TestSite::new().await?;
    tonk_cli::data_ops::concept_add(
        &test.site,
        "document",
        &["json:text:one".into()],
        None,
        Default::default(),
    )
    .await?;
    let out = tonk_cli::data_ops::assert_op(
        &test.site,
        "document",
        None,
        &["--json".into(), "payload".into()],
    )
    .await?;
    assert!(out.contains(":json \"payload\""), "{out}");
    assert!(!out.contains("tonk.assert.v1"), "{out}");
    test.eval_inline(ATTRIBUTE_DECL).await?;
    test.eval_inline(CONCEPT_DECL).await?;
    let error = tonk_cli::data_ops::assert_op(
        &test.site,
        "task",
        None,
        &[
            "--title".into(),
            "x".into(),
            "--done".into(),
            "false".into(),
            "--json".into(),
            "--notation".into(),
        ],
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("cannot be used with"), "{error}");
    Ok(())
}

/// A concept of an earlier release as it is converted: its fields have names
/// that are not the record's, and it holds many of one of them.
mod when_a_concept_has_the_names_of_an_earlier_release {
    use super::*;
    use tonk_cli::data_ops::{DataOpError, WriteOptions, assert_op, query, retract};
    use tonk_cli::shape::ShapeError;

    const BOARD: &str = r#"(concept :boards/column :the acme.board/column :as entity)
(concept :board/name :the acme.board/name :as text)
(concept :tonk/board :the xyz.tonk/board :as {:name text})
(rule (deduce (?this :tonk/board {:name ?name}))
  (?this :board/name ?name :in _)
  (?this :boards/column _ :in _))
"#;

    fn argv(said: &[&str]) -> Vec<String> {
        said.iter().map(|said| said.to_string()).collect()
    }

    #[dialog_common::test]
    async fn it_names_the_field_that_is_missing() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(BOARD).await?;
        let argued = argv(&["--name", "Work"]);
        let refused = assert_op(&test.site, "tonk/board", None, &argued).await;
        let said = match refused {
            Err(error @ DataOpError::MissingRequired(_)) => error.to_string(),
            other => panic!("a board has a column: {other:?}"),
        };
        assert!(said.contains("--column"), "{said}");
        let claims = select_claims(&test, "acme.board/name").await?;
        assert!(claims.is_empty(), "nothing is written of it");
        Ok(())
    }

    #[dialog_common::test]
    async fn it_adds_edits_and_takes_back() -> Result<()> {
        let test = TestSite::new().await?;
        test.eval_inline(BOARD).await?;
        let argued = argv(&["--name", "Work", "--column", "column:1"]);
        let said = assert_op(&test.site, "tonk/board", None, &argued).await?;
        assert!(said.contains("verified"), "{said}");
        let claims = select_claims(&test, "acme.board/name").await?;
        let [name] = &claims[..] else {
            panic!("one name: {claims:?}");
        };
        let this = name.of.to_string();
        let edit = argv(&["--name", "Home"]);
        assert_op(&test.site, "tonk/board", Some(&this), &edit).await?;
        let rows = query(&test.site, "tonk/board", false).await?;
        assert!(rows.contains("Home") && !rows.contains("Work"), "{rows}");
        assert!(rows.contains("column:1"), "{rows}");

        let write = WriteOptions::default();
        retract(&test.site, "tonk/board", &this, None, write).await?;
        for the in ["acme.board/name", "acme.board/column"] {
            assert!(select_claims(&test, the).await?.is_empty(), "{the}");
        }
        Ok(())
    }

    /// One of the library's, whose fields are of a domain of their own.
    #[dialog_common::test]
    async fn it_writes_an_issue_of_the_library() -> Result<()> {
        let test = TestSite::new().await?;
        let issue = tonk_library::document("issue.clj").expect("it is in the library");
        test.eval_inline(issue).await?;
        let said = [
            ["--title", "Leak"],
            ["--description", "It drips"],
            ["--type", "type:bug"],
            ["--priority", "priority:high"],
            ["--status", "status:open"],
        ];
        let said = assert_op(&test.site, "issue/item", None, &argv(&said.concat())).await?;
        assert!(said.contains("verified"), "{said}");
        let rows = query(&test.site, "issue/item", false).await?;
        assert!(rows.contains("Leak"), "{rows}");
        Ok(())
    }

    /// A concept that only a rule's command reads is sent, and is no instance.
    #[dialog_common::test]
    async fn it_sends_a_command() -> Result<()> {
        let test = TestSite::new().await?;
        let declared = r#"(concept :task/title :the app.task/title :as text)
(concept :app/finish :the app.demo/finish :as {:job entity :note text})
(concept :app/archive :the app.demo/archive :as {:job entity})
(rule (retract (?job :task/title _))
  (_ :app/finish! {:job ?job :note _}))
(assert (task:a :task/title "Sow"))
(assert (task:b :task/title "Dig"))"#;
        test.eval_inline(declared).await?;
        let finish = argv(&["--job", "task:a", "--note", "done"]);
        let missing = assert_op(&test.site, "finish", None, &argv(&["--job", "task:a"])).await;
        assert!(matches!(missing, Err(DataOpError::MissingRequired(_))));
        let said = assert_op(&test.site, "finish", None, &finish).await?;
        assert!(said.contains("sent app/finish"), "{said}");
        assert!(!said.contains("not-matched"), "{said}");
        let left = test
            .eval_inline("(select (?task :task/title ?title))")
            .await?;
        assert!(!left.stdout.contains("Sow"), "{}", left.stdout);
        assert!(left.stdout.contains("Dig"), "{}", left.stdout);

        // Nothing here acts on this one, and nothing concludes it.
        let before = test.tree_root().await?;
        let refused = assert_op(&test.site, "archive", None, &argv(&["--job", "task:b"])).await;
        assert!(
            matches!(&refused, Err(DataOpError::Shape(ShapeError::Unmade { concept })) if concept == "app/archive"),
            "{refused:?}"
        );
        assert_eq!(test.tree_root().await?, before);
        Ok(())
    }
}
