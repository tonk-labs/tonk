//! The documents the inspector's elements evaluate, and what they read of
//! one before they do: text alone, no DOM, so it compiles and tests on every
//! target while the elements that submit it stay wasm-only.

use dialog_notation::{Syntax, parse_document};

use crate::blocks::{insert_notation, quote};

/// The notation document one create evaluates: the notebook's title plus the
/// draft's blocks, in a single commit.
///
/// The title is data, and goes in as a quoted text so nothing in a
/// notebook's name can change the document's shape.
pub fn create_notation(entity: &str, title: &str, body: &str) -> Result<String, String> {
    let blocks = created_blocks(body);
    let inserts = insert_notation(entity, &vec![None; blocks.len()], &blocks)
        .ok_or_else(|| format!("{entity} is no entity a notebook can have"))?;
    let title = quote(title);
    Ok(format!(
        "(assert ({entity} :notebook/title {title}))\n\n{inserts}"
    ))
}

/// The blocks a notebook created from the draft `body` starts with.
///
/// Everything under the heading is content the author already typed, so the
/// notebook they land in has to open with it: otherwise naming a draft
/// silently discards the writing that prompted the name. Always at least one
/// block: a notebook with none has nowhere to start typing.
pub fn created_blocks(body: &str) -> Vec<String> {
    let mut blocks = draft_blocks(body);
    if blocks.is_empty() {
        blocks.push(String::new());
    }
    blocks
}

/// Whether `text` is sound notation that writes: anything but a `select`,
/// which alone has no effect. One that does not read yet writes nothing.
pub fn writes(text: &str) -> bool {
    let parsed = parse_document(text);
    parsed.diagnostics.is_empty()
        && parsed.trees.iter().any(|form| match form {
            Syntax::Application(word, _) => **word != Syntax::Reference("select".into()),
            _ => true,
        })
}

/// The draft's blocks, heading and all.
///
/// The heading is KEPT. It also becomes the notebook's title, but a
/// title is metadata: a notebook's document IS its blocks projected, so
/// dropping the heading opens the new notebook without the line the
/// author just wrote — they typed `# Counter` and land on an empty page.
///
/// Blocks are separated by a blank line, which is what
/// prosemirror-markdown emits between top-level blocks.
fn draft_blocks(body: &str) -> Vec<String> {
    body.split("\n\n")
        .map(str::trim)
        .filter(|chunk| !chunk.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod create_notation_tests {
    use super::*;

    #[test]
    fn it_splits_a_draft_on_blank_lines_and_keeps_the_heading() {
        assert_eq!(
            draft_blocks("# Counter\n\nfirst\nstill first\n\nsecond"),
            vec!["# Counter", "first\nstill first", "second"],
        );
        assert!(
            draft_blocks("\n\n  \n").is_empty(),
            "whitespace is no block"
        );
    }

    #[test]
    fn it_quotes_a_title_as_data() {
        let notation = create_notation("notebook:n1", "a\")) (b \\", "").unwrap();
        assert!(
            notation.starts_with(r#"(assert (notebook:n1 :notebook/title "a\")) (b \\"))"#),
            "{notation}",
        );
        assert_eq!(parse_document(&notation).trees.len(), 2, "{notation}");
    }

    #[test]
    fn it_inserts_every_block_and_seeds_one_for_an_empty_draft() {
        let notation = create_notation("notebook:n1", "T", "one\n\ntwo").unwrap();
        assert_eq!(parse_document(&notation).trees.len(), 3, "{notation}");
        assert_eq!(notation.matches(":next case:none").count(), 1);

        let empty = create_notation("notebook:n1", "T", "").unwrap();
        assert_eq!(
            empty.matches(":block/insert!").count(),
            1,
            "a title-only create still seeds one (empty) block",
        );
    }

    #[test]
    fn it_tells_what_writes_from_what_only_reads() {
        assert!(!writes("; Every one.\n(select (?t :todo/title ?title))"));
        for text in [
            r#"(assert (todo:1 :todo/title "Buy milk"))"#,
            "(concept :todo/title :the app.todo/title :as text)",
            r#"(:todo/add! {:title "Buy milk"})"#,
            "(select (?t :todo/title ?x))\n(retract (todo:1 :todo/title \"a\"))",
        ] {
            assert!(writes(text), "{text}");
        }
        assert!(!writes("(assert (todo:1 :todo/title"), "half typed");
        assert!(!writes(""));
    }
}
