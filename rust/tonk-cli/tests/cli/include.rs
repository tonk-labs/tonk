//! A text that begins with `@include` stands for a file in the notation tonk
//! ships. Until this tool reads the file it refuses the document, since the
//! words would otherwise be stored as the value.

use anyhow::Result;
use tonk_cli::eval::{self, EvalError, Source};

use crate::common::TestSite;

const NOTE: &str = "(concept :note/body :the xyz.tonk.note/body :as text)\n\
                    (assert (id:note :note/body \"@include ./body.md\"))\n";

#[dialog_common::test]
async fn it_refuses_an_include_and_stores_nothing() -> Result<()> {
    let test = TestSite::new().await?;
    let before = test.tree_root().await?;
    let path = test.parent.join("note.clj");
    std::fs::write(&path, NOTE)?;
    std::fs::write(test.parent.join("body.md"), "From a sibling file.")?;
    for source in [Source::File(path), Source::Inline(NOTE.into())] {
        let error = eval::run_against_site(&test.site, source, eval::Options::default())
            .await
            .unwrap_err();
        assert!(matches!(error, EvalError::Analyze(_)), "{error:?}");
        assert!(error.to_string().contains(":2:"), "says where: {error}");
    }
    assert_eq!(test.tree_root().await?, before);
    Ok(())
}
