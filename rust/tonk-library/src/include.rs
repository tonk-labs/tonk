use std::future::Future;

use dialog_common::ConditionalSend;
use dialog_corpus::Value;
use dialog_notation::{Point, Span, Syntax, parse_document};
use url::Url;

/// What a text starts with that stands for a file's.
const INCLUDE: &str = "@include ";

/// Reads what a document includes.
///
/// A host implements this for the locations it can reach and refuses the
/// rest. The error is a reason for a person, told at the include that asked.
pub trait Load {
    /// The content at `uri`.
    fn load(&self, uri: &Url) -> impl Future<Output = Result<Vec<u8>, String>> + ConditionalSend;
}

/// A document with the texts it includes put in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Included {
    /// The document to check.
    pub text: String,
    /// Where each include was written, and where its text is now.
    moved: Vec<(Span, Span)>,
}

impl Included {
    /// The place in the document as written that `point` of [`Self::text`]
    /// comes from: the include itself for a place inside what it put in.
    pub fn written_at(&self, point: Point) -> Point {
        let before = self.moved.iter().rev().find(|(_, now)| now.start <= point);
        let Some((written, now)) = before else {
            return point;
        };
        if point < now.end {
            written.start
        } else if point.line == now.end.line {
            Point {
                line: written.end.line,
                column: written.end.column + (point.column - now.end.column),
            }
        } else {
            Point {
                line: written.end.line + (point.line - now.end.line),
                column: point.column,
            }
        }
    }
}

/// An include whose file could not be put in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// Where it is written.
    pub span: Span,
    /// What it names, and why that could not be read.
    pub message: String,
}

/// `text` with every `"@include ./path"` the text of the file it names,
/// resolved against `base` and read by `loader`.
///
/// What cannot be read of the document itself is left as it is, for its
/// check to refuse. Every include that fails is told of.
pub async fn include<L: Load>(
    text: &str,
    base: &Url,
    loader: &L,
) -> Result<Included, Vec<Missing>> {
    let mut included = Included {
        text: String::with_capacity(text.len()),
        moved: Vec::new(),
    };
    let mut missing = Vec::new();
    let mut taken = 0;
    for (span, reference) in includes(text) {
        let content = match read(&reference, base, loader).await {
            Ok(content) => content,
            Err(message) => {
                missing.push(Missing { span, message });
                continue;
            }
        };
        let (start, end) = (offset(text, span.start), offset(text, span.end));
        included.text.push_str(&text[taken..start]);
        let from = end_of(&included.text);
        let content = Syntax::Constant(Value::String(content)).to_string();
        included.text.push_str(&content);
        let now = Span {
            start: from,
            end: end_of(&included.text),
        };
        included.moved.push((span, now));
        taken = end;
    }
    included.text.push_str(&text[taken..]);
    if missing.is_empty() {
        Ok(included)
    } else {
        Err(missing)
    }
}

/// Each include of `text`, in the order written, with what it names.
fn includes(text: &str) -> Vec<(Span, String)> {
    // Most documents include nothing.
    if !text.contains(INCLUDE) {
        return Vec::new();
    }
    let written = parse_document(text).written;
    let mut found: Vec<(Span, String)> = (written.notes.values())
        .filter_map(|note| {
            let literal = note.span.text(text)?;
            let inside = literal.strip_prefix('"')?.strip_suffix('"')?;
            let reference = inside.strip_prefix(INCLUDE)?.trim();
            Some((note.span, reference.to_owned()))
        })
        .collect();
    found.sort_by_key(|(span, _)| span.start);
    found.dedup_by_key(|(span, _)| span.start);
    found
}

async fn read<L: Load>(reference: &str, base: &Url, loader: &L) -> Result<String, String> {
    let uri = base
        .join(reference)
        .map_err(|error| format!("cannot include `{reference}`: {error}"))?;
    let bytes = loader
        .load(&uri)
        .await
        .map_err(|error| format!("cannot include `{reference}`: {error}"))?;
    String::from_utf8(bytes).map_err(|_| format!("cannot include `{reference}`: it is not text"))
}

/// Where in `text` the character at `point` starts, in bytes.
fn offset(text: &str, point: Point) -> usize {
    let line = (text.split_inclusive('\n'))
        .take(point.line as usize)
        .map(str::len)
        .sum::<usize>();
    let rest = &text[line..];
    let mut characters = rest.char_indices().map(|(at, _)| at);
    line + characters.nth(point.column as usize).unwrap_or(rest.len())
}

/// The place just past the last character of `text`.
fn end_of(text: &str) -> Point {
    let last = text.rsplit('\n').next().unwrap_or_default();
    Point {
        line: text.matches('\n').count() as u32,
        column: last.chars().count() as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    /// Two files, one with all that a text has to be escaped for.
    struct Files;

    const CODE: &str = "const s = \"a\\n\";\n// ; \"@include ./b.js\"\n\tö(`${s}`)\n";

    impl Load for Files {
        async fn load(&self, uri: &Url) -> Result<Vec<u8>, String> {
            match uri.as_str() {
                "test:///dir/a.js" => Ok(CODE.into()),
                "test:///dir/raw" => Ok(vec![0xff]),
                _ => Err("no such file".into()),
            }
        }
    }

    fn base() -> Url {
        Url::parse("test:///dir/").unwrap()
    }

    #[dialog_common::test]
    async fn it_puts_in_the_text_of_the_file() -> anyhow::Result<()> {
        let text = "; \"@include ./no.js\"\n(assert (x:1 :e/m {\"é\" \"@include ./a.js\"})) (oops)\n(next)";
        let included = include(text, &base(), &Files).await.unwrap();
        // Read back, the member holds the file as it is.
        let parsed = parse_document(&included.text);
        assert_eq!(parsed.trees.len(), 3);
        let written = parsed.trees[0].to_string();
        let held = Syntax::Constant(Value::String(CODE.into())).to_string();
        assert!(written.contains(&held), "{written}");

        // A place after it is told where it was written.
        let at = |needle: &str, text: &str| end_of(&text[..text.find(needle).unwrap()]);
        for needle in ["(assert", "(oops)", "(next)"] {
            let point = included.written_at(at(needle, &included.text));
            assert_eq!(point, at(needle, text), "{needle}");
        }
        let inside = at("const s", &included.text);
        assert_eq!(included.written_at(inside), at("\"@include ./a", text));
        Ok(())
    }

    #[dialog_common::test]
    async fn it_tells_of_every_include_that_fails() {
        let text = "(a \"@include ./no.js\")\n(b \"@include ./raw\")\n(c \"@include ./a.js\")";
        let missing = include(text, &base(), &Files).await.unwrap_err();
        let told: Vec<_> = (missing.iter())
            .map(|missing| (missing.span.start.line, missing.message.as_str()))
            .collect();
        assert_eq!(
            told,
            [
                (0, "cannot include `./no.js`: no such file"),
                (1, "cannot include `./raw`: it is not text"),
            ]
        );
    }

    #[dialog_common::test]
    async fn it_leaves_a_document_that_includes_nothing() {
        let text = "(note \"write @include ./a.js here\")\n(broken";
        let included = include(text, &base(), &Files).await.unwrap();
        assert_eq!(included.text, text);
    }
}
