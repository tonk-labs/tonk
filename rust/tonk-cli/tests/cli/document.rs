//! Automerge documents from the CLI: the same commands and queries the
//! web uses, with the same result.

use crate::common;

use anyhow::Result;
use dialog_corpus::Entity;
use tonk_document::engine::{Content, Edit, Format, Stamp};
use tonk_document::session;

const DOCUMENT_LIBRARY: &str = include_str!("../../../tonk-core/assets/library/document.yaml");

fn text(snapshot: &session::Snapshot) -> String {
    match &snapshot.content {
        Content::Text(text) => text.clone(),
        Content::Table(_) => panic!("expected a text document"),
    }
}

#[dialog_common::test]
async fn notebook_install_converts_existing_blocks_and_edits_them_from_notation() -> Result<()> {
    let site = common::TestSite::new().await?;
    site.eval_inline(include_str!("../../../tonk-core/assets/library/core.yaml"))
        .await?;
    site.eval_inline(include_str!(
        "../../../tonk-core/assets/library/notebook.yaml"
    ))
    .await?;
    let query = "notebook/document-block:\n  this: id:notebook/scratch/2\n  source: ?source\n  heads: ?heads\n  notebook: ?owner\n";
    let before = site.eval_inline(query).await?;
    let fields = &before.response.matches_after[0].results[0].fields;
    assert_eq!(fields["notebook"], "id:notebook/scratch");
    let original = fields["source"].as_str().unwrap();
    let heads = fields["heads"].as_str().unwrap();
    let splice = format!(
        "document/splice!:\n  this: cmd:notebook-edit\n  document: id:notebook/scratch/2\n  heads: \"{heads}\"\n  at: 0\n  delete: 0\n  text: \"new \"\n  time: 123\n"
    );
    for _ in 0..2 {
        let result = site.eval_inline(&splice).await?;
        assert!(matches!(
            &result.response.document_edits[..],
            [tonk_document::command::EditReceipt::Saved { .. }]
        ));
    }
    let after = site.eval_inline(query).await?;
    assert_eq!(
        after.response.matches_after[0].results[0].fields["source"],
        format!("new {original}")
    );
    Ok(())
}

#[dialog_common::test]
async fn a_transaction_splice_keeps_a_concurrent_edit_and_replays_once() -> Result<()> {
    let site = common::TestSite::new().await?;
    site.eval_inline(DOCUMENT_LIBRARY).await?;
    let entity: Entity = "id:block/paragraph".parse()?;
    let session = site.site.branch().await?;
    let branch = session.handle();
    let env = &site.site.operator;
    let first = session::write(
        branch,
        &entity,
        Some(Format::Text),
        None,
        &[Edit::SetText {
            text: "one two".into(),
        }],
        &Stamp::default(),
        env,
    )
    .await?;
    let heads = first.snapshot.heads.join(" ");
    let version = site
        .eval_inline(
            "document/text-version:\n  this: id:block/paragraph\n  text: ?text\n  heads: ?heads\n",
        )
        .await?;
    let row = &version.response.matches_after[0].results[0];
    assert_eq!(row.fields["text"], "one two");
    assert_eq!(row.fields["heads"], heads);

    session::write(
        branch,
        &entity,
        None,
        Some(&first.snapshot.heads),
        &[Edit::SetText {
            text: "one two three".into(),
        }],
        &Stamp::default(),
        env,
    )
    .await?;
    let splice = format!(
        "document/splice!:\n  this: cmd:agent-edit\n  document: {entity}\n  heads: \"{heads}\"\n  at: 0\n  delete: 0\n  text: \"zero \"\n  time: 42\n"
    );
    site.eval_inline(&splice).await?;
    let saved = session::read(branch, &entity, None, env).await?;
    assert_eq!(text(&saved), "zero one two three");
    site.eval_inline(&splice).await?;
    let replay = session::read(branch, &entity, None, env).await?;
    assert_eq!(saved, replay);
    Ok(())
}

#[dialog_common::test]
async fn it_runs_a_document_command_asserted_from_the_cli() -> Result<()> {
    let test = common::TestSite::new().await?;
    test.eval_inline(DOCUMENT_LIBRARY).await?;

    // An element created the document and typed into it.
    let doc: Entity = "id:prose/doc".parse().unwrap();
    {
        let session = test.site.branch().await?;
        session::write(
            session.handle(),
            &doc,
            Some(Format::Text),
            None,
            &[Edit::SetText {
                text: "hello world".into(),
            }],
            &Stamp::default(),
            &test.site.operator,
        )
        .await?;
    }

    // An agent edits it the way it edits anything: by asserting a
    // command. The CLI has no command registry; its write path
    // dispatches the document commands itself after the commit.
    let outcome = test
        .eval_inline(
            "document/replace!:\n  document: id:prose/doc\n  find: \"world\"\n  with: \"there\"\n",
        )
        .await?;
    assert!(outcome.committed);

    let session = test.site.branch().await?;
    assert_eq!(outcome.response.revision_after, session.handle().revision());
    let after = session::read(session.handle(), &doc, None, &test.site.operator).await?;
    assert_eq!(
        text(&after),
        "hello there",
        "the command edited the document"
    );

    // A refused command changes nothing.
    test.eval_inline(
        "document/replace!:\n  document: id:prose/doc\n  find: \"absent\"\n  with: \"x\"\n",
    )
    .await?;
    let still = session::read(session.handle(), &doc, None, &test.site.operator).await?;
    assert_eq!(text(&still), "hello there");
    Ok(())
}

#[dialog_common::test]
async fn it_reads_document_text_and_history_with_queries() -> Result<()> {
    let test = common::TestSite::new().await?;
    test.eval_inline(DOCUMENT_LIBRARY).await?;
    let doc: Entity = "id:prose/doc".parse().unwrap();
    let first = {
        let session = test.site.branch().await?;
        let first = session::write(
            session.handle(),
            &doc,
            Some(Format::Text),
            None,
            &[Edit::SetText { text: "one".into() }],
            &Stamp::default(),
            &test.site.operator,
        )
        .await?;
        session::write(
            session.handle(),
            &doc,
            None,
            None,
            &[Edit::SetText {
                text: "one two".into(),
            }],
            &Stamp::default(),
            &test.site.operator,
        )
        .await?;
        first
    };

    // The mirror: a plain concept query reads the document's text.
    let query = test
        .eval_inline("document/content:\n  this: ?doc\n  text: ?text\n")
        .await?;
    let rendered = format!("{:?}", query.response.matches_after);
    assert!(
        rendered.contains("one two"),
        "the mirror is queryable: {rendered}"
    );

    // History: the same formulas the worker's /query route resolves.
    let versions = tonk_cli::document::query_formula(
        &test.site,
        "document/versions",
        &[("document".into(), "id:prose/doc".into())],
    )
    .await
    .map_err(anyhow::Error::msg)?;
    let versions: serde_json::Value = serde_json::from_str(&versions)?;
    assert_eq!(
        versions.as_array().map(Vec::len),
        Some(2),
        "one version per save"
    );

    let old = tonk_cli::document::query_formula(
        &test.site,
        "document/content",
        &[
            ("document".into(), "id:prose/doc".into()),
            ("heads".into(), first.snapshot.heads.join(" ")),
        ],
    )
    .await
    .map_err(anyhow::Error::msg)?;
    assert!(old.contains("\"one\""), "content at old heads: {old}");
    Ok(())
}

#[dialog_common::test]
async fn it_keeps_a_document_across_an_export_and_an_import() -> Result<()> {
    use tonk_cli::transfer::{self, Destination};

    let source = common::TestSite::new().await?;
    let doc: Entity = "id:prose/doc".parse().unwrap();
    {
        let session = source.site.branch().await?;
        session::write(
            session.handle(),
            &doc,
            Some(Format::Text),
            None,
            &[Edit::SetText {
                text: "a prose body".into(),
            }],
            &Stamp::default(),
            &source.site.operator,
        )
        .await?;
    }
    let path = source.parent.join("export.csv");
    transfer::export(&source.site, Destination::File(path.clone())).await?;

    let target = common::TestSite::new().await?;
    transfer::import(&target.site, &path).await?;

    let session = target.site.branch().await?;
    let restored = session::read(session.handle(), &doc, None, &target.site.operator).await?;
    assert_eq!(text(&restored), "a prose body");
    // The bytes are restored to the cell and never become a claim.
    transfer::export(&target.site, Destination::File(path.clone())).await?;
    let again = tokio::fs::read_to_string(&path).await?;
    assert_eq!(
        again
            .lines()
            .filter(|row| row.starts_with("xyz.tonk.document/bytes"))
            .count(),
        1,
        "one row from the cell, none from the tree"
    );
    Ok(())
}

/// DATA-14: explicit push/pull must carry the body, even when the branch
/// pointer is already synced and a replica has no local document cell.
#[dialog_common::test]
async fn explicit_push_and_pull_transfer_document_cells() -> Result<()> {
    let s3 =
        dialog_remote_s3::helpers::LocalS3::start_with_auth("test", "test", &["documents"]).await?;
    let server = tonk_access_service::helpers::AccessServer::start(
        s3,
        "documents",
        "test",
        "test",
        None,
        None,
        None,
    )
    .await?;
    let test = common::TestSite::new().await?;
    let address = tonk_access_service::helpers::AccessServiceAddress {
        access_service_url: server.endpoint.clone(),
        s3_endpoint: server.s3_server.endpoint.clone(),
        bucket: "documents".into(),
        access_key_id: "test".into(),
        secret_access_key: "test".into(),
        service_did: server.service_did.clone(),
        service_seed: server.service_seed.clone(),
    };
    address
        .provision_subject(test.site.repository.did().as_ref())
        .await?;
    tonk_cli::remote::add(
        &test.site,
        "origin",
        &format!("{}/ucan/", server.endpoint),
        None,
    )
    .await?;
    tonk_cli::remote::set_upstream(&test.site, "origin").await?;
    let branch = test.site.branch().await?;
    let entity: Entity = "id:review/explicit-sync".parse()?;
    session::write(
        branch.handle(),
        &entity,
        Some(Format::Text),
        None,
        &[Edit::SetText {
            text: "saved offline".into(),
        }],
        &Stamp::default(),
        &test.site.operator,
    )
    .await?;
    tonk_cli::sync::push(&test.site).await?;
    let local = tonk_document::cell::cell(&branch.handle().subject(), &entity);
    let stored = local.resolve().perform(&test.site.operator).await?.unwrap();
    local
        .retract(stored.version)
        .perform(&test.site.operator)
        .await?;
    assert!(
        local
            .resolve()
            .perform(&test.site.operator)
            .await?
            .is_none()
    );
    tonk_cli::sync::pull(&test.site).await?;
    let recovered = session::read(branch.handle(), &entity, None, &test.site.operator).await?;
    assert_eq!(text(&recovered), "saved offline");
    Ok(())
}
