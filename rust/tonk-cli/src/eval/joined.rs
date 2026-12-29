//! Several documents taken as one, each place in it said by the document it
//! is in.
//!
//! Each is read alone before they are joined, so a bracket left open in one
//! is not closed by the next.

use dialog_notation::{Point, Syntax, parse_document};
use tonk_document::{Place, Said};
use tonk_library::{Included, Missing};

/// Documents joined in the order given.
#[derive(Debug)]
pub struct Joined {
    /// The whole text.
    pub text: String,
    /// Whether it holds a form that isn't a question.
    pub writes: bool,
    /// Each document's name, with the line of the whole it starts at.
    starts: Vec<(String, u32)>,
    /// Each document as it was written, what it includes aside.
    documents: Vec<Included>,
}

/// Why documents can't be taken as one.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum Unread {
    /// A document that doesn't read, with each fault at its place.
    #[error("{0}")]
    Parse(String),
    /// A document that holds no form, by its name.
    #[error("{0}: empty document")]
    Empty(String),
}

impl Unread {
    /// The includes of `name` that name nothing that can be read.
    pub fn missing(name: &str, missing: &[Missing]) -> Unread {
        let missing = missing.iter();
        let missing = missing.map(|missing| said(name, missing.span.start, &missing.message));
        Unread::Parse(missing.collect::<Vec<_>>().join("\n"))
    }
}

impl Joined {
    /// `documents`, each a name and what it holds.
    pub fn of(documents: &[(String, Included)]) -> Result<Joined, Unread> {
        let mut joined = Joined {
            text: String::new(),
            writes: false,
            starts: Vec::new(),
            documents: documents.iter().map(|(_, held)| held.clone()).collect(),
        };
        let mut faults = Vec::new();
        for (name, held) in documents {
            let text = &held.text;
            let read = parse_document(text);
            faults.extend(read.diagnostics.iter().map(|fault| {
                let at = fault.place(&read.written).map(|span| span.start);
                let at = at.map(|at| held.written_at(at)).unwrap_or_default();
                said(name, at, &fault.message)
            }));
            if read.diagnostics.is_empty() && read.trees.is_empty() {
                return Err(Unread::Empty(name.clone()));
            }
            joined.writes |= !read.trees.iter().all(asks);
            let line = joined.text.matches('\n').count();
            joined.starts.push((name.clone(), line as u32));
            joined.text += text;
            if !text.ends_with('\n') {
                joined.text.push('\n');
            }
        }
        match faults.is_empty() {
            true => Ok(joined),
            false => Err(Unread::Parse(faults.join("\n"))),
        }
    }

    /// What was `said`, by the document it is said of: `a.clj:3:1: …`.
    pub fn told(&self, said_of: &Said) -> String {
        let Some(range) = &said_of.range else {
            return match &self.starts[..] {
                [(name, _)] => format!("{name}: {}", said_of.message),
                _ => said_of.message.clone(),
            };
        };
        let Place { line, character } = range.start;
        let documents = self.starts.iter().zip(&self.documents);
        let within = documents.rev().find(|((_, start), _)| *start <= line);
        match within {
            Some(((name, start), held)) => {
                let line = line - start;
                let column = characters(&held.text, line, character);
                let at = held.written_at(Point { line, column });
                said(name, at, &said_of.message)
            }
            None => said_of.message.clone(),
        }
    }
}

/// `message` at a line and a column counted from 0, written as counted from
/// 1, which is how a compiler and an editor say it.
fn said(name: &str, at: Point, message: &str) -> String {
    format!("{name}:{}:{}: {message}", at.line + 1, at.column + 1)
}

/// How many characters of `line` of `text` the first `units` of UTF-16 are.
fn characters(text: &str, line: u32, units: u32) -> u32 {
    let line = text.split('\n').nth(line as usize).unwrap_or_default();
    let mut left = units as usize;
    let before = line.chars().take_while(|character| {
        let whole = left > 0;
        left = left.saturating_sub(character.len_utf16());
        whole
    });
    before.count() as u32
}

/// Whether `form` is a question, which writes nothing.
fn asks(form: &Syntax) -> bool {
    matches!(form, Syntax::Application(head, _)
        if matches!(&**head, Syntax::Reference(word) if word == "select"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonk_document::{Range, Severity};
    use tonk_library::{Load, include};
    use url::Url;

    /// Serves one file, whatever is asked for.
    struct Note(&'static str);

    impl Load for Note {
        async fn load(&self, _: &Url) -> Result<Vec<u8>, String> {
            Ok(self.0.into())
        }
    }

    async fn documents(documents: &[(&str, &str)]) -> Vec<(String, Included)> {
        let base = Url::parse("file:///").unwrap();
        let mut held = Vec::new();
        for (name, text) in documents {
            let note = Note("two\nlines");
            let included = include(text, &base, &note).await.unwrap();
            held.push((name.to_string(), included));
        }
        held
    }

    fn at(line: u32, character: u32) -> Said {
        let start = Place { line, character };
        Said {
            severity: Severity::Error,
            message: "wrong".into(),
            form: None,
            range: Some(Range { start, end: start }),
        }
    }

    #[dialog_common::test]
    async fn it_says_a_place_by_the_document_it_is_in() {
        let one = "(select (?a :x/y ?b))\n; more";
        let two = "\n(assert (a:1 :x/y 1))\n";
        let joined = Joined::of(&documents(&[("a.clj", one), ("b.clj", two)]).await).unwrap();
        assert!(joined.writes);
        assert_eq!(joined.told(&at(0, 8)), "a.clj:1:9: wrong");
        assert_eq!(joined.told(&at(3, 0)), "b.clj:2:1: wrong");
        let whole = Said {
            range: None,
            ..at(0, 0)
        };
        assert_eq!(joined.told(&whole), "wrong");
        let alone = Joined::of(&documents(&[("a.clj", one)]).await).unwrap();
        assert!(!alone.writes);
        assert_eq!(alone.told(&whole), "a.clj: wrong");
    }

    #[dialog_common::test]
    async fn it_reads_each_document_alone() {
        // Together the two are one sound form.
        let split =
            Joined::of(&documents(&[("a.clj", "(select (?a"), ("b.clj", ":x/y ?b))")]).await);
        let Err(Unread::Parse(faults)) = split else {
            panic!("{split:?}")
        };
        assert!(
            faults.contains("a.clj:") && faults.contains("b.clj:"),
            "{faults}"
        );
        let empty = Joined::of(&documents(&[("a.clj", "; nothing\n")]).await);
        assert_eq!(empty.unwrap_err(), Unread::Empty("a.clj".into()));
    }

    /// What is wrong after an include is said at its place in the file, and
    /// what is wrong with what it put in, at the include.
    #[dialog_common::test]
    async fn it_says_a_place_of_a_document_that_includes() {
        let one = "(assert (a:1 :x/y \"\u{1f600}\" :x/z \"@include ./b.md\" :x/w 1))\n";
        let joined = Joined::of(&documents(&[("a.clj", one)]).await).unwrap();
        let units = |found: &str| {
            let before = &joined.text[..joined.text.find(found).unwrap()];
            before.encode_utf16().count() as u32
        };
        let written = |found: &str| {
            let before = &one[..one.find(found).unwrap()];
            format!("a.clj:1:{}: wrong", before.chars().count() + 1)
        };
        assert_eq!(joined.told(&at(0, units(":x/z"))), written(":x/z"));
        assert_eq!(joined.told(&at(0, units("\"two"))), written("\"@include"));
        assert_eq!(joined.told(&at(0, units("lines"))), written("\"@include"));
    }
}
