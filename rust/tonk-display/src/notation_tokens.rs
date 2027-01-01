//! Tokenizer for `<tonk-notation>`: the words of Dialog notation, each
//! told by its spelling, as the editor's pack tells them
//! (`tonk-code/src-js/lang/dialog-words.ts`), and tagged with the class
//! names it uses. Kept out of the wasm-only `notation.rs` so native tests
//! can exercise it without spinning up the DOM glue.

/// Editor decoration class names. The `class()` method returns
/// `None` for the `Plain` variant so the renderer can fall through
/// to an unstyled span for the gaps between marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decoration {
    /// No decoration — plain text between marks.
    Plain,
    /// The word of a form that defines, asks or conditions: `rule`.
    Keyword,
    /// The word of a form that writes, `assert`, or a command sent,
    /// `:todo/create!`.
    Effect,
    /// A formula, an attribute in full or a bare name.
    Name,
    /// An entity.
    Entity,
    /// A `?variable`, or the blank `_`.
    Variable,
    /// A relation, or the name of a member.
    Key,
    /// A type a concept is written with.
    Type,
    /// A text.
    String,
    /// A number, `true` or `false`.
    Number,
    /// A `;` comment.
    Comment,
    /// A bracket, or the mark of a quoted form.
    Punctuation,
}

impl Decoration {
    /// The CSS class name to apply to a `<span>` for this
    /// decoration, or `None` for plain text.
    #[cfg(target_arch = "wasm32")]
    pub fn class(self) -> Option<&'static str> {
        Some(match self {
            Decoration::Plain => return None,
            Decoration::Keyword => "tonk-cm-keyword",
            Decoration::Effect => "tonk-cm-effect",
            Decoration::Name => "tonk-cm-name",
            Decoration::Entity => "tonk-cm-entity",
            Decoration::Variable => "tonk-cm-variable",
            Decoration::Key => "tonk-cm-key",
            Decoration::Type => "tonk-cm-type",
            Decoration::String => "tonk-cm-string",
            Decoration::Number => "tonk-cm-number",
            Decoration::Comment => "tonk-cm-comment",
            Decoration::Punctuation => "tonk-cm-punctuation",
        })
    }
}

/// One byte-range decoration applied to the rendered source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// Inclusive UTF-8 byte offset where the mark begins.
    pub from: usize,
    /// Exclusive UTF-8 byte offset where the mark ends.
    pub to: usize,
    /// What to render.
    pub decoration: Decoration,
}

/// The heads that define something or ask.
const DEFINITIONS: &[&str] = &[
    "concept",
    "command",
    "rule",
    "deduce",
    "deduce*",
    "induce",
    "select",
    "syntax",
    "view/html",
    "expand",
    "refusal",
    "quote",
    "quasiquote",
];

/// The heads that change the branch.
const WRITES: &[&str] = &["assert", "assert*", "retract", "retract*", "uninstall"];

/// The heads that say how a condition or a value is read.
const OPERATORS: &[&str] = &[
    "unless",
    "option",
    "distinct",
    "count",
    "count-distinct",
    "sum",
    "min",
    "max",
    "avg",
    "list",
    "last",
    "all",
];

const TYPES: &[&str] = &[
    "text", "natural", "integer", "float", "boolean", "entity", "bytes", "symbol", "keyword",
    "any", "position",
];

/// What the name of a formula starts with: `math-sum`.
const FORMULAS: &[&str] = &[
    "boolean",
    "claim",
    "collection",
    "entity",
    "float",
    "key",
    "layer",
    "math",
    "separator",
    "syntax",
    "text",
    "tree",
];

const CONSTRAINTS: &[&str] = &["=", "<", "<=", ">", ">=", "starts-with", "coalesce"];

/// The sorted, non-overlapping decoration marks of `text`, whether or not
/// its forms close.
pub fn collect_marks(text: &str) -> Vec<Mark> {
    let mut marks = Vec::new();
    // Whether the next word is the first of a list.
    let mut head = false;
    let mut from = 0;
    while let Some(first) = text[from..].chars().next() {
        let rest = &text[from..];
        let (length, decoration) = match first {
            _ if first.is_whitespace() || first == ',' => (first.len_utf8(), None),
            ';' => (
                rest.find('\n').unwrap_or(rest.len()),
                Some(Decoration::Comment),
            ),
            '"' => (quoted(rest), Some(Decoration::String)),
            '#' if rest.starts_with("#{") || rest.starts_with("#[") => {
                (2, Some(Decoration::Punctuation))
            }
            '(' | ')' | '[' | ']' | '{' | '}' | '\'' | '`' => (1, Some(Decoration::Punctuation)),
            _ => {
                let length = rest.find(ends_word).unwrap_or(rest.len());
                (length, Some(classify(&rest[..length], head)))
            }
        };
        if let Some(decoration) = decoration {
            if decoration != Decoration::Comment {
                head = first == '(';
            }
            marks.push(Mark {
                from,
                to: from + length,
                decoration,
            });
        }
        from += length;
    }
    marks
}

/// How long the text that opens `rest` is: to its closing quote, or to the
/// end where it has none.
fn quoted(rest: &str) -> usize {
    let mut escaped = false;
    for (at, c) in rest.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return at + 1,
            _ => {}
        }
    }
    rest.len()
}

fn ends_word(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ';' | ',' | '"')
}

/// What `word` is, by its spelling. `head` says it opens a list.
fn classify(word: &str, head: bool) -> Decoration {
    if head {
        if WRITES.contains(&word) {
            return Decoration::Effect;
        }
        if DEFINITIONS.contains(&word) || OPERATORS.contains(&word) {
            return Decoration::Keyword;
        }
    }
    if word.starts_with('?') || word == "_" {
        return Decoration::Variable;
    }
    if word == "true" || word == "false" || is_number(word) {
        return Decoration::Number;
    }
    if word == "..." {
        return Decoration::Punctuation;
    }
    if word.starts_with('@') {
        return Decoration::Keyword;
    }
    if word.starts_with(':') {
        return match word.ends_with('!') {
            true => Decoration::Effect,
            false => Decoration::Key,
        };
    }
    if is_type(word) {
        return Decoration::Type;
    }
    let formula = word.strip_prefix("dialog/").unwrap_or(word);
    let formula = formula.split_once('-');
    if !CONSTRAINTS.contains(&word)
        && !formula.is_some_and(|(kind, _)| FORMULAS.contains(&kind))
        && word.contains(':')
    {
        return Decoration::Entity;
    }
    Decoration::Name
}

/// Whether `word` is a type, sized or not: `text`, `natural8`.
fn is_type(word: &str) -> bool {
    let bare = word.trim_end_matches(|c: char| c.is_ascii_digit());
    let sized = matches!(bare, "natural" | "integer")
        && matches!(&word[bare.len()..], "8" | "16" | "32" | "64" | "128");
    sized || TYPES.contains(&word)
}

/// Digits, a fraction, an exponent.
fn is_number(word: &str) -> bool {
    let digits = word.strip_prefix('-').unwrap_or(word);
    digits.starts_with(|c: char| c.is_ascii_digit())
        && digits.ends_with(|c: char| c.is_ascii_digit())
        && word.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each word of `text` with what it is, brackets left out.
    fn words(text: &str) -> Vec<(&str, Decoration)> {
        let marks = collect_marks(text).into_iter();
        marks
            .filter(|mark| mark.decoration != Decoration::Punctuation)
            .map(|mark| (&text[mark.from..mark.to], mark.decoration))
            .collect()
    }

    #[test]
    fn it_tells_the_words_of_a_concept() {
        assert_eq!(
            words("; A title.\n(concept :todo/title :the app.todo/title :as text)"),
            [
                ("; A title.", Decoration::Comment),
                ("concept", Decoration::Keyword),
                (":todo/title", Decoration::Key),
                (":the", Decoration::Key),
                ("app.todo/title", Decoration::Name),
                (":as", Decoration::Key),
                ("text", Decoration::Type),
            ]
        );
    }

    #[test]
    fn it_tells_the_words_of_a_write_and_its_values() {
        assert_eq!(
            words(
                "(assert (did:key:zX :todo/title \"a \\\" (b\" :todo/rank -1.5 :todo/done true))"
            ),
            [
                ("assert", Decoration::Effect),
                ("did:key:zX", Decoration::Entity),
                (":todo/title", Decoration::Key),
                ("\"a \\\" (b\"", Decoration::String),
                (":todo/rank", Decoration::Key),
                ("-1.5", Decoration::Number),
                (":todo/done", Decoration::Key),
                ("true", Decoration::Number),
            ]
        );
    }

    #[test]
    fn it_tells_the_words_of_a_rule() {
        assert_eq!(
            words("(rule (_ :todo/toggle! ?t) (?t math-sum natural8))"),
            [
                ("rule", Decoration::Keyword),
                ("_", Decoration::Variable),
                (":todo/toggle!", Decoration::Effect),
                ("?t", Decoration::Variable),
                ("?t", Decoration::Variable),
                ("math-sum", Decoration::Name),
                ("natural8", Decoration::Type),
            ]
        );
    }

    /// A word that heads a form is one only there.
    #[test]
    fn it_tells_a_head_by_its_place() {
        assert_eq!(words("select"), [("select", Decoration::Name)]);
        assert_eq!(words("(select"), [("select", Decoration::Keyword)]);
    }

    /// The renderer slices the text by the marks in order.
    #[test]
    fn it_yields_sorted_non_overlapping_marks() {
        let text = "#{ '(é :a/b) , \"🍞\n;x\" } ; é\n[:li ... ?x] \"open";
        let mut end = 0;
        for mark in collect_marks(text) {
            assert!(mark.from >= end && mark.to > mark.from, "{mark:?}");
            assert!(text.get(mark.from..mark.to).is_some(), "{mark:?}");
            end = mark.to;
        }
        assert_eq!(end, text.len());
        assert!(collect_marks("").is_empty());
    }
}
