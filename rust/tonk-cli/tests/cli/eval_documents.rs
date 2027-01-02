//! `tonk eval` with several files: they are evaluated in the order given
//! as one commit, a set of unchanged files commits nothing, and the push
//! after the write pulls and pushes again when another writer moved the
//! upstream.

use std::path::{Path, PathBuf};

use anyhow::Result;
use dialog_query::the;
use dialog_repository::Revision;
use tonk_cli::auto_sync::WriteSession;
use tonk_cli::eval::{self, EvalError, Options, Outcome, Source};
use tonk_cli::sync;

use crate::common::TestSite;

const SCHEMA: &str = r#"
(concept :page/title :the xyz.example.page/title :as text @description "page title")
(concept :page/hero :the xyz.example.page/hero :as text @description "what the page opens with")
(concept :example/page :the xyz.example/page :as {:title text :hero text} @description "a page")
(rule (deduce (?this :example/page {:title ?title :hero ?hero}))
  (?this :page/title ?title)
  (?this :page/hero ?hero))
"#;

const PAGE: &str = r#"
(assert (id:page-home :page/title "Home" :page/hero "A house"))
"#;

/// The question whose answers are the pages.
const PAGES: &str = "(select (id:page-home :example/page {:title ?title :hero ?hero}))";

/// Lay out `site/00-schema.clj` and `site/pages/home.clj`, and return the
/// directory to evaluate.
fn site(test: &TestSite) -> Result<PathBuf> {
    let root = test.parent.join("site");
    std::fs::create_dir_all(root.join("pages"))?;
    std::fs::write(root.join("00-schema.clj"), SCHEMA)?;
    std::fs::write(root.join("pages/home.clj"), PAGE)?;
    Ok(root)
}

/// The site's documents, schema first, then every page by name: the
/// order a caller such as `tonk eval 00-schema.clj pages/*.clj` gives.
fn documents(root: &Path) -> Result<Vec<Source>> {
    let mut pages: Vec<_> = std::fs::read_dir(root.join("pages"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<_, _>>()?;
    pages.sort();
    Ok(std::iter::once(root.join("00-schema.clj"))
        .chain(pages)
        .map(Source::File)
        .collect())
}

/// Evaluate the site's documents the way `tonk eval` does with several
/// paths, syncing around the commit.
async fn publish(test: &TestSite, root: &Path) -> Result<Outcome> {
    let session = WriteSession::begin(&test.site, true).await;
    let outcome = eval::run_documents(&test.site, documents(root)?, Options::default()).await?;
    session.finish(outcome.committed).await;
    Ok(outcome)
}

/// Wire `main`'s upstream to a sibling branch in the same repo, the
/// in-process stand-in for a remote.
async fn wire_sibling_upstream(test: &TestSite) -> Result<()> {
    let upstream = upstream(test).await?;
    test.site
        .branch()
        .await?
        .handle()
        .set_upstream(&upstream)
        .perform(&test.site.operator)
        .await?;
    Ok(())
}

async fn upstream(test: &TestSite) -> Result<dialog_repository::Branch> {
    Ok(test
        .site
        .repository
        .branch("upstream")
        .open()
        .perform(&test.site.operator)
        .await?)
}

async fn upstream_revision(test: &TestSite) -> Result<Option<Revision>> {
    Ok(upstream(test).await?.revision())
}

async fn local_revision(test: &TestSite) -> Result<Option<Revision>> {
    Ok(test.site.branch().await?.handle().revision())
}

mod when_evaluating_several_documents {
    use super::*;

    /// The page uses a concept the schema document declares, which only
    /// resolves because both are evaluated in one transaction.
    #[dialog_common::test]
    async fn it_commits_every_document_once_and_pushes() -> Result<()> {
        let test = TestSite::new().await?;
        wire_sibling_upstream(&test).await?;
        let root = site(&test)?;

        let outcome = publish(&test, &root).await?;
        assert!(outcome.committed);
        let after = local_revision(&test).await?.expect("committed");
        assert_eq!(
            after.edition,
            outcome.response.revision_after.unwrap().edition
        );
        assert_eq!(
            upstream_revision(&test).await?.map(|r| r.tree),
            Some(after.tree),
            "the upstream holds exactly what was evaluated"
        );

        let found = test.eval_inline(PAGES).await?;
        assert!(found.stdout.contains("Home"), "{}", found.stdout);
        Ok(())
    }

    /// The documents are one text, and a name stands in all of it: a page
    /// given before the schema that declares its concept is taken too.
    #[dialog_common::test]
    async fn it_takes_the_documents_in_any_order() -> Result<()> {
        let test = TestSite::new().await?;
        let root = site(&test)?;
        let mut reversed = documents(&root)?;
        reversed.reverse();
        eval::run_documents(&test.site, reversed, Options::default()).await?;
        let found = test.eval_inline(PAGES).await?;
        assert!(found.stdout.contains("Home"), "{}", found.stdout);
        Ok(())
    }

    /// What is wrong is said by the document it is in.
    #[dialog_common::test]
    async fn it_says_which_document_is_wrong_and_commits_none() -> Result<()> {
        let test = TestSite::new().await?;
        let root = site(&test)?;
        let before = local_revision(&test).await?;
        std::fs::write(
            root.join("pages/broken.clj"),
            "\n(assert (id:x :page/none 1))\n",
        )?;
        let error = eval::run_documents(&test.site, documents(&root)?, Options::default())
            .await
            .unwrap_err();
        assert!(matches!(error, EvalError::Analyze(_)), "{error}");
        assert!(error.to_string().contains("broken.clj:2:"), "{error}");
        assert_eq!(local_revision(&test).await?, before);
        Ok(())
    }

    #[dialog_common::test]
    async fn it_commits_nothing_when_the_documents_are_unchanged() -> Result<()> {
        let test = TestSite::new().await?;
        wire_sibling_upstream(&test).await?;
        let root = site(&test)?;
        publish(&test, &root).await?;
        let local = local_revision(&test).await?;
        let pushed = upstream_revision(&test).await?;

        let again = publish(&test, &root).await?;
        assert_eq!(
            again.response.revision_after, again.response.revision_before,
            "re-asserting held facts mints no revision"
        );
        assert_eq!(local_revision(&test).await?, local);
        assert_eq!(upstream_revision(&test).await?, pushed);
        Ok(())
    }

    #[dialog_common::test]
    async fn it_supersedes_an_edited_field() -> Result<()> {
        let test = TestSite::new().await?;
        let root = site(&test)?;
        publish(&test, &root).await?;

        std::fs::write(root.join("pages/home.clj"), PAGE.replace("Home", "Welcome"))?;
        publish(&test, &root).await?;

        let found = test.eval_inline(PAGES).await?;
        assert!(found.stdout.contains("Welcome"), "{}", found.stdout);
        assert!(
            !found.stdout.contains("Home\""),
            "a one-cardinality field is superseded: {}",
            found.stdout
        );
        Ok(())
    }

    /// A dry run spans documents like a real one (the page resolves the
    /// schema's concept) and stores nothing.
    #[dialog_common::test]
    async fn it_commits_nothing_on_a_dry_run() -> Result<()> {
        let test = TestSite::new().await?;
        let root = site(&test)?;
        let before = local_revision(&test).await?;

        let outcome = eval::run_documents(
            &test.site,
            documents(&root)?,
            Options {
                dry_run: true,
                ..Options::default()
            },
        )
        .await?;
        assert!(!outcome.committed);
        assert_eq!(local_revision(&test).await?, before);
        Ok(())
    }
}

mod when_a_document_is_rejected {
    use super::*;

    #[dialog_common::test]
    async fn it_names_the_document_and_commits_nothing() -> Result<()> {
        let test = TestSite::new().await?;
        wire_sibling_upstream(&test).await?;
        let root = site(&test)?;
        std::fs::write(
            root.join("pages/broken.clj"),
            "(assert (id:broken :page/title \"Broken\"",
        )?;
        let before = local_revision(&test).await?;

        let error = publish(&test, &root)
            .await
            .unwrap_err()
            .downcast::<EvalError>()?;
        assert!(matches!(error, EvalError::Parse(_)), "{error}");
        assert!(error.to_string().contains("broken.clj"), "{error}");
        assert_eq!(
            local_revision(&test).await?,
            before,
            "the documents before it are not committed either"
        );
        assert!(upstream_revision(&test).await?.is_none());
        Ok(())
    }

    #[dialog_common::test]
    async fn it_names_the_document_an_analysis_error_is_in() -> Result<()> {
        let test = TestSite::new().await?;
        let root = site(&test)?;
        std::fs::write(
            root.join("pages/unknown.clj"),
            "(assert (id:x :none/such \"X\"))",
        )?;

        let error = publish(&test, &root)
            .await
            .unwrap_err()
            .downcast::<EvalError>()?;
        assert!(matches!(error, EvalError::Analyze(_)), "{error}");
        assert!(error.to_string().contains("unknown.clj"), "{error}");
        Ok(())
    }
}

mod when_the_upstream_moves_during_a_write {
    use super::*;

    /// Another writer advances the upstream after the write's pull: the
    /// first push is refused as a non-fast-forward, so the push after the
    /// write pulls, merging both writers' facts, and pushes again.
    #[dialog_common::test]
    async fn it_pulls_and_pushes_again() -> Result<()> {
        let test = TestSite::new().await?;
        wire_sibling_upstream(&test).await?;
        let root = site(&test)?;
        publish(&test, &root).await?;

        let session = WriteSession::begin(&test.site, true).await;
        let entity: dialog_corpus::Entity = "id:page-elsewhere".parse()?;
        upstream(&test)
            .await?
            .transaction()
            .assert(
                the!("xyz.example.page/title")
                    .of(entity)
                    .is("Written elsewhere".to_owned()),
            )
            .commit()
            .publish()
            .perform(&test.site.operator)
            .await?;
        std::fs::write(root.join("pages/home.clj"), PAGE.replace("Home", "Welcome"))?;
        let outcome =
            eval::run_documents(&test.site, documents(&root)?, Options::default()).await?;
        assert!(
            matches!(
                sync::push(&test.site).await,
                Err(sync::SyncError::NonFastForward)
            ),
            "the moved upstream refuses a plain push"
        );

        let report = session.finish(outcome.committed).await;
        assert_eq!(report.receipt()["push"], "pushed", "{:?}", report.receipt());
        assert_eq!(
            upstream_revision(&test).await?.map(|r| r.tree),
            local_revision(&test).await?.map(|r| r.tree)
        );
        let found = test
            .eval_inline("(select (?page :page/title ?title))")
            .await?;
        assert!(found.stdout.contains("Welcome"), "{}", found.stdout);
        assert!(
            found.stdout.contains("Written elsewhere"),
            "{}",
            found.stdout
        );
        Ok(())
    }
}
