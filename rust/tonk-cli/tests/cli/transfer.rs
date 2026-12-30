//! `tonk export` / `tonk import` — CSV round-trip of a branch's
//! artifacts.

use anyhow::Result;
use tonk_cli::transfer::{self, Destination, TransferError};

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
    assert!(imported.revision.is_none());
    assert!(imported.left_out.is_empty());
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

/// A file that defines a field as 0.5 did is refused before anything of it is
/// written. One of a space that was converted has such rows too, and is taken.
#[dialog_common::test]
async fn it_imports_no_unconverted_export_of_0_5() -> Result<()> {
    let test = TestSite::new().await?;
    let field = "the:1ZfMCHYrHP1bYBS5y5VFdekM9hxhH4ZzXiGJ4cKxgXB";
    let rows = format!(
        "the,of,as,is,cause\n\
         db.attribute/id,{field},text,xyz.tonk.agent-connection/status,\n\
         db.attribute/pick,{field},entity,last:,\n"
    );
    let path = test.parent.join("from-0.5.csv");
    tokio::fs::write(&path, &rows).await?;
    let before = test.tree_root().await?;
    let refused = transfer::import(&test.site, &path).await;
    assert!(
        matches!(refused, Err(TransferError::EarlierRelease)),
        "{refused:?}"
    );
    let planned = transfer::plan_import(&path).await;
    assert!(
        matches!(planned, Err(TransferError::EarlierRelease)),
        "{planned:?}"
    );
    assert_eq!(test.tree_root().await?, before);

    let converted = rows + "xyz.tonk.migration/ran,tonk:migration,text,0.6,\n";
    tokio::fs::write(&path, converted).await?;
    transfer::import(&test.site, &path).await?;
    assert_ne!(test.tree_root().await?, before);
    test.site.branch().await?;
    Ok(())
}
