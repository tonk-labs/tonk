//! A text that begins with `@include` stands for a file beside the document
//! that holds it: what the file holds is stored as the value. A document that
//! was typed or piped is in no place, so an include in it is refused.

use anyhow::Result;
use tonk_cli::eval::{self, EvalError, Source};

use crate::common::TestSite;

const NOTE: &str = "(concept :note/body :the xyz.tonk.note/body :as text)\n\
                    (assert (id:note :note/body \"@include ./body.md\"))\n";

const BODY: &str = "# Included\n\nFrom a \"sibling\" file.\n";

#[dialog_common::test]
async fn it_stores_what_a_file_beside_the_document_holds() -> Result<()> {
    let test = TestSite::new().await?;
    let dir = test.parent.join("notes");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("body.md"), BODY)?;
    std::fs::write(dir.join("note.clj"), NOTE)?;
    let document = Source::File(dir.join("note.clj"));
    eval::run_against_site(&test.site, document, eval::Options::default()).await?;

    let facts = tonk_cli::views::facts_for_entity(&test.site, "id:note").await?;
    let (_, facts) = facts.expect("the note is stored");
    let values: Vec<_> = facts.iter().map(|fact| &*fact.value).collect();
    assert_eq!(values, ["\"# Included\n\nFrom a \\\"sibling\\\" file.\n\""]);
    Ok(())
}

#[dialog_common::test]
async fn it_refuses_an_include_it_cannot_read_and_stores_nothing() -> Result<()> {
    let test = TestSite::new().await?;
    let before = test.tree_root().await?;
    let path = test.parent.join("note.clj");
    std::fs::write(&path, NOTE)?;
    // Named in full it is refused as well, though the file is there.
    let full = url::Url::from_file_path(&path).expect("a full path");
    let full = NOTE.replace("./body.md", full.as_str());
    let inline = "only a document in a file can include one";
    for (source, why) in [
        (Source::File(path), "cannot include `./body.md`"),
        (Source::Inline(NOTE.into()), inline),
        (Source::Inline(full), inline),
    ] {
        let error = eval::run_against_site(&test.site, source, eval::Options::default())
            .await
            .unwrap_err();
        assert!(matches!(error, EvalError::Parse(_)), "{error:?}");
        let said = error.to_string();
        assert!(said.contains(":2:29: ") && said.contains(why), "{said}");
    }
    assert_eq!(test.tree_root().await?, before);
    Ok(())
}
