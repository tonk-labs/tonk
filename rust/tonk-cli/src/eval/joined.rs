//! Several documents taken as one, each place in it said by the document it
//! is in.
//!
//! Each is read alone before they are joined, so a bracket left open in one
//! is not closed by the next.

use dialog_notation::{Syntax, parse_document};
use tonk_document::{Place, Said};

/// Documents joined in the order given.
#[derive(Debug)]
pub struct Joined {
    /// The whole text.
    pub text: String,
    /// Whether it holds a form that isn't a question.
    pub writes: bool,
    /// Each document's name, with the line of the whole it starts at.
    starts: Vec<(String, u32)>,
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
    /// A text that stands for a file, which this tool doesn't read yet. The
    /// words would be stored as the value.
    #[error("{0} `@include` is not supported by this tool yet; write the text itself")]
    Includes(String),
}

impl Joined {
    /// `documents`, each a name and a text.
    pub fn of(documents: &[(String, String)]) -> Result<Joined, Unread> {
        let mut joined = Joined {
            text: String::new(),
            writes: false,
            starts: Vec::new(),
        };
        let mut faults = Vec::new();
        for (name, text) in documents {
            let read = parse_document(text);
            faults.extend(read.diagnostics.iter().map(|fault| {
                let at = fault.place(&read.written).map(|span| span.start);
                let at = at.map_or((0, 0), |at| (at.line, at.column));
                said(name, at, &fault.message)
            }));
            if read.diagnostics.is_empty() && read.trees.is_empty() {
                return Err(Unread::Empty(name.clone()));
            }
            if let Some(at) = text.find("\"@include ") {
                let line = text[..at].matches('\n').count();
                return Err(Unread::Includes(format!("{name}:{}:", line + 1)));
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
        let within = self.starts.iter().rev().find(|(_, start)| *start <= line);
        match within {
            Some((name, start)) => said(name, (line - start, character), &said_of.message),
            None => said_of.message.clone(),
        }
    }
}

/// `message` at a line and a column counted from 0, written as counted from
/// 1, which is how a compiler and an editor say it.
fn said(name: &str, (line, column): (u32, u32), message: &str) -> String {
    format!("{name}:{}:{}: {message}", line + 1, column + 1)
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

    fn documents(documents: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = |(name, text): &(&str, &str)| (name.to_string(), text.to_string());
        documents.iter().map(owned).collect()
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
    fn it_says_a_place_by_the_document_it_is_in() {
        let one = "(select (?a :x/y ?b))\n; more";
        let two = "\n(assert (a:1 :x/y 1))\n";
        let joined = Joined::of(&documents(&[("a.clj", one), ("b.clj", two)])).unwrap();
        assert!(joined.writes);
        assert_eq!(joined.told(&at(0, 8)), "a.clj:1:9: wrong");
        assert_eq!(joined.told(&at(3, 0)), "b.clj:2:1: wrong");
        let whole = Said {
            range: None,
            ..at(0, 0)
        };
        assert_eq!(joined.told(&whole), "wrong");
        let alone = Joined::of(&documents(&[("a.clj", one)])).unwrap();
        assert!(!alone.writes);
        assert_eq!(alone.told(&whole), "a.clj: wrong");
    }

    #[dialog_common::test]
    fn it_reads_each_document_alone() {
        // Together the two are one sound form.
        let split = Joined::of(&documents(&[
            ("a.clj", "(select (?a"),
            ("b.clj", ":x/y ?b))"),
        ]));
        let Err(Unread::Parse(faults)) = split else {
            panic!("{split:?}")
        };
        assert!(
            faults.contains("a.clj:") && faults.contains("b.clj:"),
            "{faults}"
        );
        let empty = Joined::of(&documents(&[("a.clj", "; nothing\n")]));
        assert_eq!(empty.unwrap_err(), Unread::Empty("a.clj".into()));
    }
}
