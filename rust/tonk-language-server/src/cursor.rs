//! Where in a document the cursor is, read off the text as it stands: a
//! form someone is typing is mostly one that does not close yet, so this
//! reads the reader's words and brackets and nothing of what they mean.

use dialog_notation::Point;
use lsp_types::{Position, Range};

/// A list, record or set the cursor is inside of.
#[derive(Debug)]
pub(crate) struct Frame<'a> {
    /// `(`, `[` or `{`; a set's `#{` is a `{` with [`set`](Self::set).
    pub open: char,
    /// Whether it is a set.
    pub set: bool,
    /// What it holds before the cursor's word, each as written, a list
    /// among them whole.
    pub items: Vec<&'a str>,
    start: usize,
}

/// The word at the cursor, and what it is in.
#[derive(Debug)]
pub(crate) struct Cursor<'a> {
    /// What the cursor is inside of, outermost first.
    pub frames: Vec<Frame<'a>>,
    /// The word up to the cursor, empty between words.
    pub prefix: &'a str,
    /// The whole word.
    pub word: &'a str,
    /// The first thing after the innermost frame closes: the formula of
    /// `({:text ?x} text-suffix ?y)`, from inside its record.
    pub follows: Option<&'a str>,
    start: usize,
    at: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Open(char),
    Close,
    Word,
    Text { closed: bool },
    Comment,
}

/// Whether `c` is part of a word, as dialog's reader has it.
fn in_word(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '"')
}

/// The first token of `text` at or after `from`: its kind and where it is.
fn token(text: &str, from: usize) -> Option<(Kind, usize, usize)> {
    let rest = &text[from..];
    let (skip, first) = rest
        .char_indices()
        .find(|(_, c)| !c.is_whitespace() && *c != ',')?;
    let start = from + skip;
    let rest = &text[start..];
    let one = |kind| Some((kind, start, start + first.len_utf8()));
    match first {
        '(' | '[' | '{' => one(Kind::Open(first)),
        ')' | ']' | '}' => one(Kind::Close),
        '#' if rest.starts_with("#{") => Some((Kind::Open('#'), start, start + 2)),
        // The mark of a quoted form is no part of the word it is before.
        '\'' | '`' => one(Kind::Open(first)),
        ';' => {
            let end = rest.find('\n').map_or(text.len(), |end| start + end);
            Some((Kind::Comment, start, end))
        }
        '"' => {
            let mut escaped = false;
            for (at, c) in rest.char_indices().skip(1) {
                match c {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => return Some((Kind::Text { closed: true }, start, start + at + 1)),
                    _ => {}
                }
            }
            Some((Kind::Text { closed: false }, start, text.len()))
        }
        _ => {
            let end = rest.find(|c| !in_word(c)).unwrap_or(rest.len());
            Some((Kind::Word, start, start + end))
        }
    }
}

impl<'a> Cursor<'a> {
    /// The cursor at `position` of `text`. `None` past the end of the text
    /// or its line, and in a text or a comment, which name nothing.
    pub fn at(text: &'a str, position: Position) -> Option<Self> {
        let at = offset(text, position)?;
        let mut frames: Vec<Frame<'a>> = Vec::new();
        let (mut start, mut end) = (at, at);
        let mut from = 0;
        while let Some((kind, begin, finish)) = token(text, from) {
            if begin >= at && !(kind == Kind::Word && begin == at) {
                break;
            }
            from = finish;
            match kind {
                Kind::Comment if at <= finish => return None,
                Kind::Text { closed } if at < finish || !closed => return None,
                Kind::Word if at <= finish => {
                    (start, end) = (begin, finish);
                    break;
                }
                Kind::Comment | Kind::Open('\'' | '`') => {}
                Kind::Open(open) => frames.push(Frame {
                    open: if open == '#' { '{' } else { open },
                    set: open == '#',
                    items: Vec::new(),
                    start: begin,
                }),
                Kind::Close => {
                    if let Some(closed) = frames.pop()
                        && let Some(outer) = frames.last_mut()
                    {
                        outer.items.push(&text[closed.start..finish]);
                    }
                }
                Kind::Text { .. } | Kind::Word => {
                    if let Some(frame) = frames.last_mut() {
                        frame.items.push(&text[begin..finish]);
                    }
                }
            }
        }
        Some(Cursor {
            frames,
            prefix: &text[start..at],
            word: &text[start..end],
            follows: follows(text, end),
            start,
            at,
        })
    }

    /// The list, record or set the cursor is directly in.
    pub fn frame(&self) -> Option<&Frame<'a>> {
        self.frames.last()
    }

    /// What a completion replaces: the word up to the cursor.
    pub fn typed(&self, text: &str) -> Range {
        Range::new(place(text, self.start), place(text, self.at))
    }

    /// Where the whole word is.
    pub fn range(&self, text: &str) -> Range {
        Range::new(
            place(text, self.start),
            place(text, self.start + self.word.len()),
        )
    }
}

/// The word right after the bracket that closes around `from`.
fn follows(text: &str, mut from: usize) -> Option<&str> {
    let mut depth = 0usize;
    let mut closed = false;
    while let Some((kind, begin, end)) = token(text, from) {
        from = end;
        match kind {
            Kind::Comment => {}
            Kind::Word if closed => return Some(&text[begin..end]),
            _ if closed => return None,
            Kind::Open('\'' | '`') => {}
            Kind::Open(_) => depth += 1,
            Kind::Close if depth == 0 => closed = true,
            Kind::Close => depth -= 1,
            Kind::Word | Kind::Text { .. } => {}
        }
    }
    None
}

/// Each variable `text` names, `?item`, but for the word at `cursor`.
pub(crate) fn variables<'a>(text: &'a str, cursor: &Cursor<'_>) -> Vec<&'a str> {
    let mut found = std::collections::BTreeSet::new();
    let mut from = 0;
    while let Some((kind, begin, end)) = token(text, from) {
        from = end;
        let word = &text[begin..end];
        if kind == Kind::Word && begin != cursor.start && word.len() > 1 && word.starts_with('?') {
            found.insert(word);
        }
    }
    found.into_iter().collect()
}

/// The keys among `items`, which a record holds, key and value by turns.
pub(crate) fn keys<'a>(items: &[&'a str]) -> Vec<&'a str> {
    let keys = items.iter().step_by(2);
    keys.filter_map(|key| key.strip_prefix(':')).collect()
}

/// Where `point` of `text` is as the protocol counts: columns of UTF-16
/// units, where dialog counts characters. A point past the text is its end.
pub(crate) fn position(text: &str, point: Point) -> Position {
    let Some(line) = text.split('\n').nth(point.line as usize) else {
        return place(text, text.len());
    };
    let before = line.chars().take(point.column as usize);
    Position::new(
        point.line,
        before.map(char::len_utf16).sum::<usize>() as u32,
    )
}

/// Where the byte `at` of `text` is.
fn place(text: &str, at: usize) -> Position {
    let before = &text[..at];
    let line = before.rfind('\n').map_or(0, |end| end + 1);
    Position::new(
        before.matches('\n').count() as u32,
        before[line..].encode_utf16().count() as u32,
    )
}

/// The byte of `text` at `position`.
fn offset(text: &str, position: Position) -> Option<usize> {
    let mut start = 0;
    for _ in 0..position.line {
        start += text[start..].find('\n')? + 1;
    }
    let line = text[start..].split('\n').next()?;
    let mut units = position.character as usize;
    for (at, c) in line.char_indices() {
        if units == 0 {
            return Some(start + at);
        }
        units = units.checked_sub(c.len_utf16())?;
    }
    (units == 0).then_some(start + line.len())
}
