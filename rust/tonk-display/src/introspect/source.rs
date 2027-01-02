//! A view's notation, cut into what a reader needs to see in it: the
//! variables it draws and the commands its handlers send.

use crate::notation_tokens::{Decoration, collect_marks};

/// A run of a view's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// What it is.
    pub decoration: Decoration,
    /// The text, verbatim.
    pub text: String,
    /// What a variable or a command is highlighted by: the variable without
    /// its `?`, the command without its colon and its `!`.
    pub name: Option<String>,
}

/// `source` in runs that cover all of it, in order.
pub fn pieces(source: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut at = 0;
    for mark in collect_marks(source) {
        plain(&mut pieces, &source[at..mark.from]);
        let text = &source[mark.from..mark.to];
        pieces.push(Piece {
            decoration: mark.decoration,
            text: text.to_owned(),
            name: name(text, mark.decoration),
        });
        at = mark.to;
    }
    plain(&mut pieces, &source[at..]);
    pieces
}

fn plain(pieces: &mut Vec<Piece>, text: &str) {
    if !text.is_empty() {
        pieces.push(Piece {
            decoration: Decoration::Plain,
            text: text.to_owned(),
            name: None,
        });
    }
}

fn name(text: &str, decoration: Decoration) -> Option<String> {
    let name = match decoration {
        Decoration::Variable => text.strip_prefix('?')?,
        Decoration::Effect => text.strip_prefix(':')?.strip_suffix('!')?,
        _ => return None,
    };
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: &str = r#"(view/html (?this :todo-view/ui ?view)
  ; ?title is what it is called
  (?this :todo/title ?title)
  (?view = [:li {:onclick (:todo/finish! {:item ?this})} ?title " — caf\u{e9}"]))"#;

    #[test]
    fn it_loses_nothing() {
        for source in [VIEW, "", "[:p \"half", "(:todo/finish! {:item"] {
            let whole: String = pieces(source).into_iter().map(|piece| piece.text).collect();
            assert_eq!(whole, source);
        }
    }

    #[test]
    fn it_names_each_variable_and_command() {
        let names: Vec<_> = pieces(VIEW)
            .into_iter()
            .filter_map(|piece| piece.name)
            .collect();
        let expected = "this view this title view todo/finish this title";
        assert_eq!(names, expected.split(' ').collect::<Vec<_>>());
    }
}
