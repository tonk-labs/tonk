//! `tonk export` / `tonk import` — CSV round-trip of a branch's
//! artifacts.

use std::path::PathBuf;

use anyhow::Result;
use dialog_corpus::{Relation, Selector};
use dialog_reactor::ExportRefused;
use dialog_reactor::trial::{Build, helpers::as_of};
use futures_util::TryStreamExt as _;
use tonk_cli::eval::{self, Source};
use tonk_cli::site::TonkSite;
use tonk_cli::transfer::{self, Destination, TransferError};
use tonk_cli::trial::converting;

use crate::common::{ATTRIBUTE_DECL, TestSite};

/// Read a site's CSV export back as a String via a temp file.
async fn export_to_string(test: &TestSite) -> Result<String> {
    let path = test.parent.join("export.csv");
    transfer::export(&test.site, Destination::File(path.clone())).await?;
    Ok(tokio::fs::read_to_string(&path).await?)
}

#[tokio::test]
async fn it_exports_seeded_artifacts_as_csv() -> Result<()> {
    let test = TestSite::new().await?;
    test.eval_inline(ATTRIBUTE_DECL).await?;

    let csv = export_to_string(&test).await?;
    assert!(
        csv.starts_with("the,of,as,is\n"),
        "export missing CSV header: {csv}",
    );
    assert!(
        csv.lines().count() > 1,
        "export should have at least one data row: {csv}",
    );
    Ok(())
}

#[tokio::test]
async fn it_round_trips_export_then_import() -> Result<()> {
    // Seed a site with extra attributes on top of the standard-library
    // baseline site init provides, and export the whole branch.
    let source = TestSite::new().await?;
    source.eval_inline(ATTRIBUTE_DECL).await?;
    let source_csv = export_to_string(&source).await?;
    let csv_path = source.parent.join("export.csv");

    // Import that full export into another fresh site and re-export.
    let dest = TestSite::new().await?;
    let imported = transfer::import(&dest.site, &csv_path).await?;
    assert_eq!(transfer::left_out(&imported), Vec::<String>::new());
    let dest_csv = export_to_string(&dest).await?;

    // The `ATTRIBUTE_DECL` facts (single-line CSV rows, no embedded
    // newlines) must survive the round-trip identically. We assert on
    // those specific rows rather than diffing the whole export, which
    // also carries the large multi-line standard-library `display`
    // values that a naive line split would mangle.
    let attribute_rows = |csv: &str| -> Vec<String> {
        let mut rows: Vec<String> = csv
            .lines()
            .filter(|r| r.contains("xyz.tonk.task/"))
            .map(str::to_owned)
            .collect();
        rows.sort_unstable();
        rows
    };
    let source_rows = attribute_rows(&source_csv);
    assert!(
        !source_rows.is_empty(),
        "source export should contain the seeded task attributes"
    );
    assert_eq!(
        attribute_rows(&dest_csv),
        source_rows,
        "the seeded attributes must round-trip identically",
    );
    Ok(())
}

#[tokio::test]
async fn it_imports_an_empty_csv_without_error() -> Result<()> {
    let test = TestSite::new().await?;
    let path = test.parent.join("empty.csv");
    tokio::fs::write(&path, "the,of,as,is\n").await?;

    // An empty import succeeds, and commits nothing.
    let before = test.tree_root().await?;
    let imported = transfer::import(&test.site, &path).await?;
    assert!(imported.facts.revision.is_none());
    assert!(imported.facts.left_out.is_empty());
    assert_eq!(test.tree_root().await?, before);
    Ok(())
}

#[tokio::test]
async fn it_exports_to_stdout_destination() -> Result<()> {
    // Smoke-test the stdout path: export should report a non-zero
    // byte count for a seeded branch even when writing to stdout.
    let test = TestSite::new().await?;
    test.eval_inline(ATTRIBUTE_DECL).await?;
    let bytes = transfer::export(&test.site, Destination::Stdout).await?;
    assert!(bytes > 0, "stdout export wrote nothing");
    Ok(())
}

/// What `tonk export` of 0.9.5 writes of a space with concepts, rules, views
/// and pets of a person's own.
const GARDEN: &[u8] = include_bytes!("../../../tonk-migration/tests/stores/garden.csv.zst");

/// Write [`GARDEN`] beside the site.
fn garden(test: &TestSite) -> Result<PathBuf> {
    let mut rows = Vec::new();
    let mut packed = ruzstd::decoding::StreamingDecoder::new(GARDEN)?;
    std::io::copy(&mut packed, &mut rows)?;
    let path = test.parent.join("garden.csv");
    std::fs::write(&path, rows)?;
    Ok(path)
}

/// A build that is tried takes no export of 0.5 its person did not ask it to
/// convert: neither the import nor its dry run writes anything, and both say how
/// to ask.
#[dialog_common::test]
async fn it_holds_an_export_of_0_5_until_it_is_asked() -> Result<()> {
    let _trial = as_of(Build::Trial);
    let test = TestSite::new().await?;
    let path = garden(&test)?;
    let before = test.tree_root().await?;
    let refused = [
        transfer::import(&test.site, &path).await.err(),
        transfer::plan_import(&test.site, "main", &path).await.err(),
    ];
    for refused in refused {
        let refused = refused.expect("it is held");
        assert!(
            matches!(refused, TransferError::EarlierRelease(ExportRefused::Held)),
            "{refused:?}"
        );
        assert!(refused.to_string().contains("TONK_CONVERT_SPACES=1"));
    }
    assert_eq!(test.tree_root().await?, before);
    Ok(())
}

/// Asked to, it converts the file in a new space: its pets answer by the
/// concept, its rules stand, and what could not be converted is named.
#[dialog_common::test]
async fn it_converts_an_export_of_0_5_into_a_new_space() -> Result<()> {
    let test = TestSite::new().await?;
    let path = garden(&test)?;
    let plan = converting(transfer::plan_import(&test.site, "main", &path)).await?;
    assert!(plan.converts && plan.artifacts > 1000, "{plan:?}");
    // Made by one run of the tool, and filled by the next.
    let site = TonkSite::open_with(&test.site.root, test.config.clone()).await?;
    let imported = converting(transfer::import(&site, &path)).await?;
    // What a migration of the space itself keeps, too.
    let kept = transfer::left_out(&imported);
    assert_eq!(kept.len(), 2, "{kept:#?}");
    assert!(kept[0].contains("the view wide of"), "{}", kept[0]);
    assert!(kept[1].contains("the cell id:note/2"), "{}", kept[1]);
    let site = TonkSite::open_with(&test.site.root, test.config.clone()).await?;
    let session = site.branch().await?;
    let rules = Selector::new().the("dialog.rule/derives".parse::<Relation>()?);
    let rules = session.handle().claims().select(rules).to_owned();
    let rules: Vec<_> = rules.perform(&site.operator).await?.try_collect().await?;
    let concludes = |what: &str| {
        rules
            .iter()
            .any(|rule| format!("{:?}", rule.is).contains(what))
    };
    assert!(
        concludes("on:xyz.pets/bowl") && concludes("on:xyz.pets.pet/mood"),
        "{rules:?}"
    );
    let asked = "(select (?pet :pet/name ?name :pet/age ?age))".to_owned();
    let asked = Source::Inline(asked);
    let rows = eval::run_against_site(&site, asked, eval::Options::default()).await?;
    assert!(rows.stdout.contains("Ann"), "{}", rows.stdout);
    Ok(())
}

/// Into a space that somebody wrote to it does not go, asked for or not:
/// nothing is written, and the refusal names a new space.
#[dialog_common::test]
async fn it_takes_no_export_of_0_5_where_something_is() -> Result<()> {
    for wrote in [
        ATTRIBUTE_DECL,
        "(concept :pear/name :the com.example.pear/name :as text)",
        "(assert (id:mine :repo/description \"Mine\"))",
    ] {
        let test = TestSite::new().await?;
        let path = garden(&test)?;
        let made = test.tree_root().await?;
        test.eval_inline(wrote).await?;
        let before = test.tree_root().await?;
        assert_ne!(before, made, "{wrote}");
        let refused = [
            converting(transfer::import(&test.site, &path)).await.err(),
            converting(transfer::plan_import(&test.site, "main", &path))
                .await
                .err(),
        ];
        for refused in refused {
            let refused = refused.expect("it is refused");
            assert!(
                matches!(
                    refused,
                    TransferError::EarlierRelease(ExportRefused::Occupied)
                ),
                "{wrote}: {refused:?}"
            );
            assert!(refused.to_string().contains("tonk space new"));
        }
        assert_eq!(test.tree_root().await?, before, "{wrote}");
    }
    Ok(())
}

/// Nor into a branch that got no library by being made: it may be a space that
/// has still to be fetched, or hold a whole one that was imported.
#[dialog_common::test]
async fn it_takes_no_export_of_0_5_where_no_space_was_made() -> Result<()> {
    let test = TestSite::new().await?;
    let path = garden(&test)?;
    let whole = test.parent.join("whole.csv");
    transfer::export(&test.site, Destination::File(whole.clone())).await?;
    for import in [None, Some(&whole)] {
        if let Some(whole) = import {
            transfer::import_branch(&test.site, "back", whole).await?;
        }
        let head = async || -> Result<_> {
            let back = test.site.named_branch("back").await?;
            Ok(back.handle().revision())
        };
        let before = head().await?;
        assert_eq!(before.is_some(), import.is_some());
        let refused = converting(transfer::import_branch(&test.site, "back", &path)).await;
        assert!(
            matches!(
                refused,
                Err(TransferError::EarlierRelease(ExportRefused::Occupied))
            ),
            "{refused:?}"
        );
        assert_eq!(head().await?, before);
    }
    Ok(())
}

/// A file of a space that was converted has rows of 0.5 too. It is one of this
/// release, and is taken as it stands.
#[dialog_common::test]
async fn it_takes_an_export_of_a_converted_space() -> Result<()> {
    let _trial = as_of(Build::Trial);
    let test = TestSite::new().await?;
    let field = "the:1ZfMCHYrHP1bYBS5y5VFdekM9hxhH4ZzXiGJ4cKxgXB";
    let rows = format!(
        "the,of,as,is,cause\n\
         db.attribute/id,{field},text,xyz.tonk.agent-connection/status,\n\
         db.attribute/pick,{field},entity,last:,\n\
         xyz.tonk.migration/ran,tonk:migration,text,0.6,\n"
    );
    let path = test.parent.join("converted.csv");
    tokio::fs::write(&path, &rows).await?;
    test.eval_inline(ATTRIBUTE_DECL).await?;
    let before = test.tree_root().await?;
    transfer::import(&test.site, &path).await?;
    assert_ne!(test.tree_root().await?, before);
    test.site.branch().await?;
    Ok(())
}
