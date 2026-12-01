//! Projecting an ordered set of blocks into one markdown document, and
//! recovering the blocks from an edited document.
//!
//! A notebook stores **blocks**, not one markdown string. Blocks rarely
//! change, so storing the document whole would make every keystroke supersede
//! every block: a one-character edit rewrites the lot, and each revision then
//! claims all of them changed. That is wrong on its own terms, and it guts the
//! checkpoint model, which rests on revisions saying what actually moved.
//!
//! So the document the editor shows is a *projection*:
//!
//! - [`project`] joins ordered blocks into the markdown one `<tonk-prose>`
//!   edits.
//! - [`split`] takes the edited markdown back apart into blocks.
//!
//! Round-tripping is what makes this safe: `split(project(blocks)) == blocks`
//! for any blocks this module produced, so a load-edit-save cycle cannot
//! silently reshape a document the user did not touch.
//!
//! # Why a line scan rather than a parser
//!
//! prosemirror-markdown separates top-level blocks with a blank line
//! (`state.closeBlock`, `tonk-prose/src-js/editor/markdown.ts:74`), so finding
//! block boundaries is a scan for blank lines, not a parse. The one thing a
//! naive scan gets wrong is a fenced code block: blank lines *inside* a fence
//! belong to the fence. Since a notebook's cells are exactly fenced blocks,
//! that case is the whole point, and [`split`] tracks fence state.
//!
//! Nothing here needs a markdown AST, which is fortunate: the document only
//! reaches Rust as a serialized string.

/// A fence delimiter is three or more backticks or tildes. Tracking both
/// matters because a ``` fence can legally contain ~~~ and vice versa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fence {
    Backtick(usize),
    Tilde(usize),
}

impl Fence {
    /// The fence a line opens, if it opens one. The delimiter run must be at
    /// the line's start (allowing up to three spaces of indent, per CommonMark).
    fn opening(line: &str) -> Option<Fence> {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            return None;
        }
        let run = |ch: char| trimmed.chars().take_while(|c| *c == ch).count();
        match trimmed.chars().next() {
            Some('`') if run('`') >= 3 => Some(Fence::Backtick(run('`'))),
            Some('~') if run('~') >= 3 => Some(Fence::Tilde(run('~'))),
            _ => None,
        }
    }

    /// Whether `line` closes this fence: the same delimiter, at least as long,
    /// and carrying nothing else.
    fn closes(self, line: &str) -> bool {
        let trimmed = line.trim_start_matches(' ').trim_end();
        let (ch, opened) = match self {
            Fence::Backtick(n) => ('`', n),
            Fence::Tilde(n) => ('~', n),
        };
        let run = trimmed.chars().take_while(|c| *c == ch).count();
        run >= opened && trimmed.len() == run
    }
}

/// Join ordered blocks into the markdown document the editor shows.
///
/// The separator is one blank line — what prosemirror-markdown emits between
/// top-level blocks, so the projection is the same text the editor would
/// serialize from an equivalent document.
pub fn project(blocks: &[String]) -> String {
    blocks
        .iter()
        .map(|block| block.trim_matches('\n'))
        .filter(|block| !block.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Whether a chunk is a heading (ATX `#` form — what the editor emits).
fn is_heading(chunk: &str) -> bool {
    let trimmed = chunk.trim_start_matches(' ');
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ')
}

/// Split an edited markdown document into blocks, grouping each heading with
/// the content it introduces.
///
/// A heading alone is not a unit of authorship: `## Results` followed by a
/// paragraph is one thought, and the heading exists to title what comes
/// after. Grouping them means moving a section moves its heading with it, and
/// editing under a heading does not make the heading look untouched while its
/// content churns.
///
/// A run of consecutive headings (`# Title` immediately above `## Subtitle`)
/// attaches to the same following content, so a title/subtitle pair plus a
/// code fence is one block.
///
/// The group ends at the first chunk after the content — the next heading
/// starts a new block.
pub fn split(document: &str) -> Vec<String> {
    let chunks = split_chunks(document);
    let mut blocks: Vec<String> = Vec::new();
    let mut pending: Vec<String> = Vec::new();

    for chunk in chunks {
        if is_heading(&chunk) {
            // A heading after content closes the previous group and opens a
            // new one; consecutive headings accumulate into the same group.
            if pending.iter().any(|held| !is_heading(held)) {
                blocks.push(pending.join("\n\n"));
                pending.clear();
            }
            pending.push(chunk);
        } else if pending.iter().any(|held| is_heading(held)) {
            // The content a pending heading was waiting for. Take it and
            // close the group.
            pending.push(chunk);
            blocks.push(pending.join("\n\n"));
            pending.clear();
        } else {
            blocks.push(chunk);
        }
    }

    if !pending.is_empty() {
        blocks.push(pending.join("\n\n"));
    }
    blocks
}

/// The document's title: the text of its first ATX heading.
///
/// A notebook's title is not a field the author maintains beside the
/// document. It IS the document's leading heading, so renaming a notebook
/// is editing that line and nothing has to stay in sync by hand.
///
/// Returns `None` when the document opens with something other than a
/// heading — an untitled notebook keeps whatever title it had rather than
/// being renamed to its first paragraph.
pub fn title_of(document: &str) -> Option<String> {
    let first = document.trim_start().lines().next()?;
    let trimmed = first.trim_start_matches(' ');
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let text = trimmed[hashes..].trim();
    // A closing run of `#` is decoration in ATX headings, not content.
    let text = text.trim_end_matches('#').trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Build the notation that inserts an edit's new blocks.
///
/// One `block/insert!` per created block, emitted in REVERSE document
/// order, each naming the block it precedes (`next: ?b0`). Reverse,
/// because a variable can only be referenced by an assertion that comes
/// AFTER the one binding it: chaining forward means the successor has to
/// already be named, so the successor is written first.
///
/// The chain ends at `next: case:none`, and that last-written block (the
/// FIRST in document order) also carries `prev`: the existing block the run
/// follows, or `tonk:notebook/edge` at the document head. Positions then
/// derive by recursion from that anchor without needing a second round.
///
/// Returns `None` when the edit creates nothing.
pub fn insert_notation(
    notebook: &str,
    order: &[Option<String>],
    created: &[String],
) -> Option<String> {
    if created.is_empty() {
        return None;
    }
    // The new blocks, paired with the slot they occupy, in document order.
    let mut fresh = created.iter();
    let mut slots: Vec<(usize, &String)> = Vec::new();
    for (index, slot) in order.iter().enumerate() {
        if slot.is_none()
            && let Some(source) = fresh.next()
        {
            slots.push((index, source));
        }
    }
    if slots.is_empty() {
        return None;
    }

    // Runs of ADJACENT new blocks chain together; a surviving block between
    // two new ones breaks the chain, because that block's stored position is
    // a better anchor than a chain reaching across it.
    let mut runs: Vec<Vec<(usize, &String)>> = Vec::new();
    for slot in slots {
        match runs.last_mut() {
            Some(run) if run.last().is_some_and(|(i, _)| i + 1 == slot.0) => run.push(slot),
            _ => runs.push(vec![slot]),
        }
    }

    let mut out = String::new();
    let mut nth = 0usize;
    for run in &runs {
        // Written last-to-first so each `next` is a backward reference.
        let base = nth;
        // What the whole run follows: the nearest surviving block before it.
        let run_prev = run
            .first()
            .and_then(|(index, _)| order[..*index].iter().rev().find_map(|s| s.clone()));
        let mut vars: Vec<String> = Vec::new();
        for offset in 0..run.len() {
            vars.push(format!("b{}", base + offset));
        }
        for (offset, (index, source)) in run.iter().enumerate().rev() {
            let var = &vars[offset];
            out.push_str("block/insert!:\n");
            out.push_str(&format!("  this: ?{var}\n"));
            out.push_str(&format!("  notebook: {notebook}\n"));
            out.push_str(&format!("  source: {}\n", quote(source)));
            // The successor: the next block in this run by variable, else
            // the nearest surviving block after the run, else the tail.
            if offset + 1 < run.len() {
                out.push_str(&format!("  next: ?{}\n", vars[offset + 1]));
            } else if let Some(next) = order[index + 1..].iter().find_map(|s| s.clone()) {
                out.push_str(&format!("  next: {next}\n"));
            } else {
                out.push_str("  next: case:none\n");
            }
            // The EXISTING block this run follows, carried on every block
            // in the run and so the same entity for all of them. Only the
            // run's last block (`next: case:none`) consults it, and that
            // block's own predecessors are new, with no stored position —
            // so the anchor has to reach past them to something placed.
            match &run_prev {
                Some(prev) => out.push_str(&format!("  prev: {prev}\n")),
                None => out.push_str("  prev: tonk:notebook/edge\n"),
            }
            out.push('\n');
            nth += 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The notation for one commit: every write an edit makes, as ONE document.
///
/// One document is one transaction, so a commit lands whole or not at all.
/// Dispatching a command event per block instead raced: each event became
/// its own claim, and a commit that edited one block and inserted another
/// could land half of itself.
///
/// `stored` is what the edit was diffed against; it supplies the keys a
/// move keeps and a removal names. `title` is the notebook's new title, when
/// the edit changed its heading.
#[cfg(test)]
fn commit_notation(
    notebook: &str,
    stored: &[Block],
    edit: &Edit,
    title: Option<&str>,
) -> Option<String> {
    commit_at(notebook, stored, edit, title, "", 0)
}

/// Build the structural commands and versioned text edits for one gesture.
pub fn commit_at(
    notebook: &str,
    stored: &[Block],
    edit: &Edit,
    title: Option<&str>,
    gesture: &str,
    time: i64,
) -> Option<String> {
    let key_of = |entity: &str| {
        stored
            .iter()
            .find(|block| block.entity == entity)
            .and_then(|block| block.key.clone())
    };
    let mut out = edits_notation(notebook, stored, &edit.changed, gesture, time);
    for (entity, key) in moves(stored, edit) {
        // A block that already has an entry MOVES: its old entry has to go
        // in the same commit, or the block sits in the sequence twice and
        // the old key puts it back where it was. One that never had an
        // entry is simply placed.
        match key_of(&entity) {
            Some(from) => {
                out.push_str("block/move!:\n");
                out.push_str(&format!("  subject: {entity}\n"));
                out.push_str(&format!("  notebook: {notebook}\n"));
                out.push_str(&format!("  from: {}\n", quote(&from)));
            }
            None => {
                out.push_str("block/place!:\n");
                out.push_str(&format!("  subject: {entity}\n"));
                out.push_str(&format!("  notebook: {notebook}\n"));
            }
        }
        out.push_str(&format!("  key: {}\n\n", quote(&key)));
    }
    for entity in &edit.removed {
        // A block whose entry never landed has no key. Its own facts must
        // still go, or it comes back on the next projection; retracting
        // the entry under `""` matches nothing and is harmless.
        let key = key_of(entity).unwrap_or_default();
        out.push_str("block/remove!:\n");
        out.push_str(&format!("  subject: {entity}\n"));
        out.push_str(&format!("  notebook: {notebook}\n"));
        out.push_str(&format!("  key: {}\n\n", quote(&key)));
    }
    if let Some(title) = title {
        out.push_str("notebook/retitle!:\n");
        out.push_str(&format!("  subject: {notebook}\n"));
        out.push_str(&format!("  title: {}\n\n", quote(title)));
    }
    if let Some(inserts) = insert_notation(notebook, &edit.order, &edit.created) {
        out.push_str(&inserts);
    }
    (!out.is_empty()).then_some(out)
}

/// The notation that writes each `(block, source)`.
fn edits_notation(
    notebook: &str,
    stored: &[Block],
    edits: &[(String, String)],
    gesture: &str,
    time: i64,
) -> String {
    let mut out = String::new();
    for (index, (entity, source)) in edits.iter().enumerate() {
        if let Some(base) = stored
            .iter()
            .find(|b| b.entity == *entity)
            .and_then(|b| b.version.as_ref())
        {
            let (at, delete, insert) = text_splice(&base.source, source);
            out.push_str(&format!("document/splice!:\n  this: cmd:{gesture}-{index}\n  document: {entity}\n  heads: {}\n  at: {at}\n  delete: {delete}\n  text: {}\n  time: {time}\n\n", quote(&base.heads), quote(insert)));
            continue;
        }
        out.push_str("block/edit!:\n");
        out.push_str(&format!("  subject: {entity}\n"));
        out.push_str(&format!("  notebook: {notebook}\n"));
        out.push_str(&format!("  source: {}\n\n", quote(source)));
    }
    out
}

/// A contiguous Markdown edit, with offsets measured in Automerge's UTF-16 units.
fn text_splice<'a>(before: &str, after: &'a str) -> (usize, usize, &'a str) {
    let prefix: usize = before
        .chars()
        .zip(after.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let suffix: usize = before[prefix..]
        .chars()
        .rev()
        .zip(after[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    (
        before[..prefix].encode_utf16().count(),
        before[prefix..before.len() - suffix].encode_utf16().count(),
        &after[prefix..after.len() - suffix],
    )
}

/// The surviving blocks of an edit that need a new key, with the key.
///
/// Placement is for blocks that MOVED, or never had a key. A created block
/// is placed by the insert rules, so re-keying it here would place it twice.
pub fn moves(stored: &[Block], edit: &Edit) -> Vec<(String, String)> {
    let order: Vec<(String, Option<String>)> = edit
        .order
        .iter()
        .flatten()
        .map(|entity| {
            let key = stored
                .iter()
                .find(|block| &block.entity == entity)
                .and_then(|block| block.key.clone());
            (entity.clone(), key)
        })
        .collect();
    assign_keys(&order)
}

/// A text value as a double-quoted scalar.
///
/// JSON's string syntax is YAML's double-quoted scalar, so every character
/// survives exactly: leading indentation, trailing spaces and blank lines,
/// tabs, a leading `?` that would otherwise read as a variable. The block
/// scalar this replaced (`|-`) took its indentation from the FIRST line, so
/// a block opening with an indented line (indented code, a nested list)
/// failed to parse or lost its indentation, and `|-` chomped trailing
/// newlines.
fn quote(text: &str) -> String {
    serde_json::to_string(text).expect("a string serializes")
}

/// The chunk range each block covers, as `(first, count)` over the
/// document's top-level nodes.
///
/// [`split`] returns block TEXT; this returns the same grouping as spans,
/// so a caret sitting in the n-th top-level node can be traced back to the
/// block that contains it. A block is a contiguous run — a heading with the
/// content it introduces — which is why the caret's own node index is not
/// enough on its own.
pub fn block_spans(document: &str) -> Vec<(usize, usize)> {
    let chunks = split_chunks(document);
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut start = 0usize;

    for (index, chunk) in chunks.into_iter().enumerate() {
        if is_heading(&chunk) {
            if pending.iter().any(|held| !is_heading(held)) {
                spans.push((start, pending.len()));
                pending.clear();
                start = index;
            }
            if pending.is_empty() {
                start = index;
            }
            pending.push(chunk);
        } else if pending.iter().any(|held| is_heading(held)) {
            pending.push(chunk);
            spans.push((start, pending.len()));
            pending.clear();
        } else {
            spans.push((index, 1));
        }
    }

    if !pending.is_empty() {
        spans.push((start, pending.len()));
    }
    spans
}

/// The span covering the top-level node at `index`, if any.
pub fn span_at(document: &str, index: usize) -> Option<(usize, usize)> {
    block_spans(document)
        .into_iter()
        .find(|(start, len)| index >= *start && index < start + len)
}

/// Split a document at blank lines outside fenced regions — the raw
/// markdown block boundaries, before headings are grouped with their content.
fn split_chunks(document: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut fence: Option<Fence> = None;

    for line in document.lines() {
        match fence {
            // Inside a fence: every line belongs to this block, and only a
            // matching closer ends the fenced region.
            Some(open) => {
                current.push(line);
                if open.closes(line) {
                    fence = None;
                }
            }
            None => {
                if line.trim().is_empty() {
                    // A blank line closes the current block (and runs of
                    // blank lines collapse, since an empty block is dropped).
                    if !current.is_empty() {
                        blocks.push(current.join("\n"));
                        current.clear();
                    }
                } else {
                    fence = Fence::opening(line);
                    current.push(line);
                }
            }
        }
    }

    if !current.is_empty() {
        blocks.push(current.join("\n"));
    }
    blocks
}

/// The literal Markdown and edit base returned together by the document mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextVersion {
    /// Heads joined by spaces, as consumed by document/splice.
    pub heads: String,
    /// Original bytes, before editor normalization.
    pub source: String,
}

/// A stored block: its entity and the source it currently holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Present for blocks opened through the collaborative notebook library.
    pub version: Option<TextVersion>,
    /// The block entity.
    pub entity: String,
    /// The block's markdown source.
    pub source: String,
    /// The block's position in its notebook's `block` sequence: the key
    /// of its entry, a fractional position that sorts in byte order.
    /// `None` for a block that has a source but no entry yet.
    pub key: Option<String>,
}

/// Order blocks by key. Keys are positions that sort in byte order;
/// blocks without one stay at the end, in the order they came.
pub fn sort_by_key(blocks: &mut [Block]) {
    blocks.sort_by(|a, b| match (&a.key, &b.key) {
        (Some(a), Some(b)) => a.cmp(b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
}

/// Give each row that shows no entry the key its block had last time.
///
/// The rows are two renders the element reads side by side: the block
/// rows and the notebook's order entries. They do not update together,
/// so a block can show its source while its entry is momentarily
/// missing. Reading that as "this block has no key" put the block at the
/// end of the document, and the next commit PLACED it there, writing a
/// second entry beside the one it already had. A block that was keyed
/// before keeps that key until its entry renders again; only a block
/// that never had one reads as unplaced.
pub fn carry_keys(rows: &mut [Block], base: &[Block]) {
    for row in rows.iter_mut().filter(|row| row.key.is_none()) {
        row.key = base
            .iter()
            .find(|block| block.entity == row.entity)
            .and_then(|block| block.key.clone());
    }
}

/// The rows a commit's inserted blocks became, matched by source among
/// the rows `base` does not hold, in the order of `inserts`.
///
/// An inserted block has landed once its row AND its entry show. Taking
/// it on its row alone put it at the end (it had no key yet), and an edit
/// typed meanwhile placed it there for good. `keyless` accepts a row with
/// no entry: for when the wait is over and an insert whose position never
/// derived should still show somewhere.
pub fn landed_inserts<'a>(
    rows: &'a [Block],
    base: &[Block],
    inserts: &[String],
    keyless: bool,
) -> Vec<&'a Block> {
    let mut fresh: Vec<&Block> = rows
        .iter()
        .filter(|row| !base.iter().any(|block| block.entity == row.entity))
        .filter(|row| keyless || row.key.is_some())
        .collect();
    let mut landed = Vec::new();
    for source in inserts {
        if let Some(at) = fresh.iter().position(|row| &row.source == source) {
            landed.push(fresh.remove(at));
        }
    }
    landed
}

/// Positions for the blocks of a document, in the order given. Each
/// item is a block entity and its current key, `None` when it has
/// none (a block just created, or one whose entry never landed).
///
/// The longest run of keys already in ascending order is kept — so a
/// block moved across its neighbours is the one re-keyed, not the
/// neighbours — and every other block gets a fresh position between
/// its nearest kept neighbours, derived from the block's own entity so
/// the same insert converges to the same key on every replica. Returns
/// only the blocks that need a new key.
pub fn assign_keys(order: &[(String, Option<String>)]) -> Vec<(String, String)> {
    use dialog_corpus::position::{Bias, Position, insert};

    let current: Vec<Option<Position>> = order
        .iter()
        .map(|(_, key)| key.as_deref().and_then(|key| Position::try_from(key).ok()))
        .collect();
    let mut kept: Vec<Option<Position>> = vec![None; order.len()];
    for index in longest_increasing_run(&current) {
        kept[index] = current[index].clone();
    }

    let mut placed = Vec::new();
    let mut prev: Option<Position> = None;
    for (index, (entity, _)) in order.iter().enumerate() {
        if let Some(position) = &kept[index] {
            prev = Some(position.clone());
            continue;
        }
        let next = kept[index + 1..].iter().find_map(|kept| kept.clone());
        let bias = Bias::derive(entity.as_bytes());
        let position = match (&prev, &next) {
            (Some(after), Some(before)) => insert(&bias, after.clone()..before.clone()),
            (Some(after), None) => insert(&bias, after.clone()..),
            (None, Some(before)) => insert(&bias, ..before.clone()),
            (None, None) => insert(&bias, ..),
        };
        // An exhausted range cannot happen between two positions that
        // sort apart; the neighbours were kept precisely because they
        // do. Leave the block unplaced rather than misplace it.
        let Ok(position) = position else {
            continue;
        };
        placed.push((entity.clone(), position.as_str().to_owned()));
        prev = Some(position);
    }
    placed
}

/// Indices of the longest subsequence of present keys in ascending
/// order. Quadratic, which is nothing at notebook sizes.
fn longest_increasing_run(keys: &[Option<dialog_corpus::position::Position>]) -> Vec<usize> {
    let n = keys.len();
    let mut best = vec![0usize; n];
    let mut prev = vec![usize::MAX; n];
    let mut end: Option<usize> = None;
    for i in 0..n {
        let Some(key) = &keys[i] else {
            continue;
        };
        best[i] = 1;
        for j in 0..i {
            if let Some(earlier) = &keys[j]
                && earlier.as_str() < key.as_str()
                && best[j] + 1 > best[i]
            {
                best[i] = best[j] + 1;
                prev[i] = j;
            }
        }
        if end.is_none_or(|end| best[i] > best[end]) {
            end = Some(i);
        }
    }
    let mut run = Vec::new();
    let mut cursor = end;
    while let Some(index) = cursor {
        run.push(index);
        cursor = (prev[index] != usize::MAX).then_some(prev[index]);
    }
    run.reverse();
    run
}

/// Keep the editor's spelling of every block whose row has not changed.
///
/// The editor normalizes what it is given (a trailing space goes, `~~~`
/// becomes backticks), so a stored source can differ from the editor's text
/// for the same block indefinitely. Projecting the stored spelling made the
/// document differ from the editor's on every projection, so each one wrote
/// it into the editor again, and that write rebuilt the document from
/// markdown: an empty paragraph the author had just opened with Enter has no
/// markdown, so it was deleted, and what they typed next joined the block
/// above it.
///
/// `seen` is each block's row source as of the last projection and `base`
/// the blocks as the editor spells them. A block whose row still says what
/// it said then has not changed in the store, so its editor spelling stands.
pub fn respell(
    stored: &mut [Block],
    seen: &std::collections::HashMap<String, String>,
    base: &[Block],
) {
    for block in stored {
        if seen.get(&block.entity) != Some(&block.source) {
            continue;
        }
        if let Some(ours) = base.iter().find(|b| b.entity == block.entity) {
            block.source = ours.source.clone();
        }
    }
}

/// What an edit did to a notebook's blocks.
///
/// Separating these is the point: a paragraph cut from one place and pasted
/// into another is a *move*, and writing its source again would be a lie —
/// the text never changed, only where it sits. Only `order` moved, and the
/// revision should say so.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Edit {
    /// Blocks whose source changed: `(entity, new source)`. One write each.
    pub changed: Vec<(String, String)>,
    /// Sources with no stored block to attribute them to. The caller mints
    /// an entity per created block.
    pub created: Vec<String>,
    /// Blocks no longer in the document.
    pub removed: Vec<String>,
    /// The new order, as stored entities and placeholders for the created
    /// blocks (`None` marks the n-th entry of `created`, in order).
    pub order: Vec<Option<String>>,
    /// Whether the order differs from the one that was projected.
    pub reordered: bool,
}

/// How much of `a` survives in `b`: the characters they share at the start
/// plus those they share at the end, never counting one twice. Zero for two
/// blocks with nothing in common at either edge.
fn likeness(a: &str, b: &str) -> usize {
    let prefix = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let room = a.chars().count().min(b.chars().count()) - prefix;
    let suffix = a
        .chars()
        .rev()
        .zip(b.chars().rev())
        .take(room)
        .take_while(|(x, y)| x == y)
        .count();
    prefix + suffix
}

/// Diff an edited document's blocks against the stored ones.
///
/// Matching is by content, not by position: an unchanged source keeps its
/// entity wherever it moved to, so cut-and-paste reads as a reorder. Blocks
/// are matched in one pass so duplicates (two identical paragraphs) each
/// claim a distinct stored block rather than both claiming the first.
///
/// What is left over after content matching is paired up positionally —
/// an edited block usually sits where it always did, so an unmatched new
/// source and an unmatched stored block at the same index are the same
/// block, edited. That is what keeps a typo fix from reading as
/// delete-plus-create and orphaning the block's identity.
pub fn reconcile(stored: &[Block], next: &[String]) -> Edit {
    // Content -> stored blocks with that exact source, in order. A repeated
    // source keeps every candidate so identical paragraphs stay distinct.
    let mut by_source: std::collections::HashMap<&str, std::collections::VecDeque<usize>> =
        std::collections::HashMap::new();
    for (index, block) in stored.iter().enumerate() {
        by_source
            .entry(block.source.as_str())
            .or_default()
            .push_back(index);
    }

    // Pass one: claim an untouched stored block for every source that still
    // appears verbatim.
    let mut claimed: Vec<Option<usize>> = vec![None; next.len()];
    let mut taken = vec![false; stored.len()];
    for (slot, source) in next.iter().enumerate() {
        if let Some(candidates) = by_source.get_mut(source.as_str())
            && let Some(index) = candidates.pop_front()
        {
            claimed[slot] = Some(index);
            taken[index] = true;
        }
    }

    // Pass two: pair the leftovers that sit in the SAME PLACE. The blocks
    // matched verbatim are anchors; a leftover source and a leftover stored
    // block are the same block, edited, only when they fall between the
    // same two anchors. Pairing leftovers by order alone reached across the
    // document: a paragraph typed at the top while another was deleted at
    // the bottom was written onto the deleted block's identity.
    let anchors: Vec<(usize, usize)> = claimed
        .iter()
        .enumerate()
        .filter_map(|(slot, index)| index.map(|index| (slot, index)))
        .collect();
    let mut gaps: Vec<(std::ops::Range<usize>, Option<usize>, Option<usize>)> = Vec::new();
    let mut from = 0;
    let mut after: Option<usize> = None;
    for &(slot, index) in &anchors {
        gaps.push((from..slot, after, Some(index)));
        from = slot + 1;
        after = Some(index);
    }
    gaps.push((from..next.len(), after, None));

    for (slots, after, before) in gaps {
        let fresh: Vec<usize> = slots.collect();
        if fresh.is_empty() {
            continue;
        }
        // The stored blocks that sat between the same anchors. When the
        // anchors themselves moved past each other there is no "between",
        // and any leftover may be the one that moved with them.
        let spare: Vec<usize> = (0..stored.len())
            .filter(|index| !taken[*index])
            .filter(|index| match (after, before) {
                (Some(after), Some(before)) if after > before => true,
                (Some(after), Some(before)) => after < *index && *index < before,
                (Some(after), None) => after < *index,
                (None, Some(before)) => *index < before,
                (None, None) => true,
            })
            .collect();
        if spare.is_empty() {
            continue;
        }
        if let ([slot], [index]) = (fresh.as_slice(), spare.as_slice()) {
            // One block where one block was: the common case of editing a
            // block in place, however much of it was retyped.
            claimed[*slot] = Some(*index);
            taken[*index] = true;
            continue;
        }
        // A split, a merge, or an insert beside an edit: pair by likeness,
        // best first, and leave what resembles nothing as created/removed.
        let mut pairs: Vec<(usize, usize, usize)> = Vec::new();
        for &slot in &fresh {
            for &index in &spare {
                let score = likeness(&stored[index].source, &next[slot]);
                if score > 0 {
                    pairs.push((score, slot, index));
                }
            }
        }
        pairs.sort_by_key(|pair| std::cmp::Reverse(pair.0));
        for (_, slot, index) in pairs {
            if claimed[slot].is_none() && !taken[index] {
                claimed[slot] = Some(index);
                taken[index] = true;
            }
        }
    }

    let mut edit = Edit::default();
    for (slot, source) in next.iter().enumerate() {
        match claimed[slot] {
            Some(index) => {
                let block = &stored[index];
                if &block.source != source {
                    edit.changed.push((block.entity.clone(), source.clone()));
                }
                edit.order.push(Some(block.entity.clone()));
            }
            None => {
                edit.created.push(source.clone());
                edit.order.push(None);
            }
        }
    }
    for (index, block) in stored.iter().enumerate() {
        if !taken[index] {
            edit.removed.push(block.entity.clone());
        }
    }

    // The order changed unless every surviving block sits where it did and
    // nothing was added or removed.
    let previous: Vec<&str> = stored.iter().map(|b| b.entity.as_str()).collect();
    let settled: Vec<Option<&str>> = edit
        .order
        .iter()
        .map(|slot| slot.as_deref())
        .collect::<Vec<_>>();
    edit.reordered = settled.len() != previous.len()
        || settled
            .iter()
            .zip(previous.iter())
            .any(|(now, before)| *now != Some(*before));

    edit
}

#[cfg(test)]
mod tests {
    // These tests run in the browser: the wasm test runner
    // otherwise looks for Node.js, which CI's web leg has not
    // got. The directive is crate-global, but declaring it per
    // module keeps it from vanishing when one module goes.
    #[cfg(target_arch = "wasm32")]
    use wasm_bindgen_test::wasm_bindgen_test_configure;
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_test_configure!(run_in_browser);

    /// Spans cover the same grouping `split` does: one entry per block,
    /// each naming the run of top-level nodes it occupies. The highlight
    /// reads these to light a whole block rather than one paragraph of it.
    #[dialog_common::test]
    fn it_spans_the_nodes_each_block_covers() {
        let doc = "intro\n\n# Heading\n\nunder it\n\ntrailing";
        assert_eq!(
            split(doc),
            vec![
                "intro".to_owned(),
                "# Heading\n\nunder it".to_owned(),
                "trailing".to_owned(),
            ]
        );
        assert_eq!(
            block_spans(doc),
            vec![(0, 1), (1, 2), (3, 1)],
            "the heading block covers two nodes; its neighbours one each"
        );
    }

    /// Consecutive headings ride with the same content, so the span covers
    /// all three nodes.
    #[dialog_common::test]
    fn it_spans_a_heading_run_with_its_content() {
        let doc = "# Title\n\n## Subtitle\n\nbody";
        assert_eq!(split(doc).len(), 1, "one block");
        assert_eq!(block_spans(doc), vec![(0, 3)]);
    }

    /// Every node maps back to the block containing it — that is the
    /// lookup the caret uses.
    #[dialog_common::test]
    fn it_finds_the_span_containing_a_node() {
        let doc = "intro\n\n# Heading\n\nunder it\n\ntrailing";
        assert_eq!(span_at(doc, 0), Some((0, 1)));
        assert_eq!(span_at(doc, 1), Some((1, 2)), "the heading itself");
        assert_eq!(span_at(doc, 2), Some((1, 2)), "its content, same block");
        assert_eq!(span_at(doc, 3), Some((3, 1)));
        assert_eq!(span_at(doc, 9), None, "past the end");
    }

    /// A span per block, always — whatever the document.
    #[dialog_common::test]
    fn it_spans_every_block_exactly_once() {
        for doc in [
            "one",
            "one\n\ntwo",
            "# a\n\nb\n\n# c\n\nd",
            "```dialog\nconcept:\n```\n\nafter",
            "# only a heading",
        ] {
            assert_eq!(
                block_spans(doc).len(),
                split(doc).len(),
                "span count matches block count for {doc:?}"
            );
        }
    }

    use super::*;
    #[test]
    fn splices_use_utf16_units_and_preserve_scalar_boundaries() {
        assert_eq!(text_splice("a\u{1d11e}bc", "a\u{1d11e}xyc"), (3, 1, "xy"));
        assert_eq!(text_splice("\u{1d11e}", "\u{20000}"), (0, 2, "\u{20000}"));
        assert_eq!(text_splice("", "abc"), (0, 0, "abc"));
    }

    #[dialog_common::test]
    fn it_splits_paragraphs_on_blank_lines() {
        let blocks = split("first\n\nsecond\n\nthird");
        assert_eq!(blocks, vec!["first", "second", "third"]);
    }

    /// The case the whole module exists for: a `dialog` cell's body is full of
    /// blank lines, and every one of them belongs to the cell.
    #[dialog_common::test]
    fn it_keeps_a_fenced_block_whole_despite_inner_blank_lines() {
        let document = "intro\n\n```dialog\nperson:\n\n  name: ?name\n```\n\nafter";
        let blocks = split(document);
        assert_eq!(
            blocks,
            vec!["intro", "```dialog\nperson:\n\n  name: ?name\n```", "after",]
        );
    }

    /// A multi-line block that is not fenced (a list, a quote) stays one block:
    /// its lines are adjacent, so no blank line separates them.
    #[dialog_common::test]
    fn it_keeps_adjacent_lines_in_one_block() {
        let blocks = split("- one\n- two\n- three\n\nafter");
        assert_eq!(blocks, vec!["- one\n- two\n- three", "after"]);
    }

    #[dialog_common::test]
    fn it_collapses_runs_of_blank_lines() {
        let blocks = split("first\n\n\n\nsecond");
        assert_eq!(blocks, vec!["first", "second"]);
    }

    /// A tilde fence containing backticks must not end early, and vice versa.
    #[dialog_common::test]
    fn it_does_not_close_a_fence_on_a_different_delimiter() {
        let document = "~~~\n```\n\nstill inside\n~~~\n\nafter";
        let blocks = split(document);
        assert_eq!(blocks, vec!["~~~\n```\n\nstill inside\n~~~", "after"]);
    }

    /// A closer must be at least as long as its opener, so a shorter run
    /// inside the fence is content.
    #[dialog_common::test]
    fn it_requires_the_closer_to_match_the_opener_length() {
        let document = "````\n```\n\ninside\n````\n\nafter";
        let blocks = split(document);
        assert_eq!(blocks, vec!["````\n```\n\ninside\n````", "after"]);
    }

    /// An unterminated fence runs to the end rather than splitting — a
    /// document mid-typing must not fragment into blocks.
    #[dialog_common::test]
    fn it_carries_an_unclosed_fence_to_the_end() {
        let blocks = split("intro\n\n```dialog\nperson:\n\nstill typing");
        assert_eq!(blocks, vec!["intro", "```dialog\nperson:\n\nstill typing"]);
    }

    #[dialog_common::test]
    fn it_projects_blocks_with_one_blank_line_between() {
        let blocks = vec!["first".to_owned(), "second".to_owned()];
        assert_eq!(project(&blocks), "first\n\nsecond");
    }

    /// The invariant the projection rests on: splitting a projection recovers
    /// exactly the blocks it was built from.
    /// Blank lines inside a paragraph-ish block: does a soft line break
    /// survive? (`a\nb` is ONE block with a line break, not two.)
    #[dialog_common::test]
    fn it_preserves_a_line_break_within_a_block() {
        let doc = "first line\nsecond line";
        let blocks = split(doc);
        assert_eq!(blocks.len(), 1, "one block: {blocks:#?}");
        assert_eq!(project(&blocks), doc, "the break inside survives");
    }

    /// Trailing blank lines inside a fence.
    #[dialog_common::test]
    fn it_preserves_trailing_blank_lines_inside_a_fence() {
        let doc = "```dialog-yaml\ncounter/model!:\n  this: id:counter/1\n\n\n```";
        assert_eq!(project(&split(doc)), doc);
    }

    /// A single new block names its surviving neighbours by entity.
    #[dialog_common::test]
    fn it_writes_notation_for_one_inserted_block() {
        let order = vec![Some("id:a".into()), None, Some("id:b".into())];
        let created = vec!["hello".to_owned()];
        let text = insert_notation("id:nb", &order, &created).expect("notation");
        assert!(text.contains("this: ?b0"), "{text}");
        assert!(text.contains("next: id:b"), "{text}");
        assert!(text.contains("prev: id:a"), "{text}");
    }

    /// A RUN of new blocks chains FORWARD, and so is emitted back to front:
    /// the earlier block names the later one by variable, which only
    /// analyzes if the later one was bound first.
    #[dialog_common::test]
    fn it_chains_a_run_of_inserted_blocks_by_variable() {
        let order = vec![Some("id:a".into()), None, None, Some("id:b".into())];
        let created = vec!["one".to_owned(), "two".to_owned()];
        let text = insert_notation("id:nb", &order, &created).expect("notation");
        assert!(text.contains("this: ?b0"), "{text}");
        assert!(text.contains("this: ?b1"), "{text}");
        assert!(
            text.contains("next: ?b1"),
            "the first precedes the second: {text}"
        );
        assert!(
            text.contains("next: id:b"),
            "the last precedes the stored block: {text}"
        );
        // `?b1` must be BOUND before `?b0` names it.
        let bind = text.find("this: ?b1").expect("b1 bound");
        let use_ = text.find("next: ?b1").expect("b1 used");
        assert!(bind < use_, "backward reference only: {text}");
    }

    /// A run appended at the end of a document terminates its chain at the
    /// sentinel rather than at a following block.
    #[dialog_common::test]
    fn it_ends_the_chain_at_the_document_tail() {
        let order = vec![Some("id:a".into()), None];
        let created = vec!["last".to_owned()];
        let text = insert_notation("id:nb", &order, &created).expect("notation");
        assert!(text.contains("next: case:none"), "{text}");
        assert!(text.contains("prev: id:a"), "{text}");
    }

    /// A block at the document head follows the edge sentinel, so the
    /// anchoring rule still matches.
    #[dialog_common::test]
    fn it_anchors_on_the_edge_at_the_start_of_a_document() {
        let order = vec![None, Some("id:b".into())];
        let created = vec!["first".to_owned()];
        let text = insert_notation("id:nb", &order, &created).expect("notation");
        assert!(text.contains("prev: tonk:notebook/edge"), "{text}");
        assert!(text.contains("next: id:b"), "{text}");
    }

    /// The text literals a parsed notation document carries, in order.
    fn literals(text: &str) -> Vec<String> {
        let parsed = tonk_notation::parse(text);
        assert!(
            parsed.diagnostics.is_empty(),
            "notation parses cleanly: {:?}\n{text}",
            parsed.diagnostics
        );
        let debug = format!("{:?}", parsed.syntax.expect("syntax"));
        let mut found = Vec::new();
        let mut rest = debug.as_str();
        while let Some(at) = rest.find("String(\"") {
            rest = &rest[at + "String(".len()..];
            // The Debug form of a string is exactly what `{:?}` prints,
            // so scan to the closing quote that is not escaped.
            let mut end = 1;
            let bytes = rest.as_bytes();
            while bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            found.push(rest[..=end].to_owned());
            rest = &rest[end + 1..];
        }
        found
    }

    /// Markdown survives byte for byte, whatever it opens or ends with.
    ///
    /// Each of these was mangled by the `|-` block scalar the notation
    /// used to carry sources in: an indented first line set the block's
    /// indentation (failing the parse or eating spaces), and chomping
    /// dropped trailing newlines.
    #[dialog_common::test]
    fn it_carries_markdown_verbatim() {
        for source in [
            "```dialog\nnotebook:\n  title: ?t\n```",
            "    indented code\nnot indented",
            "  - nested item\n- top item",
            "?looks-like-a-variable",
            "trailing spaces   ",
            "```dialog-yaml\nconcept:\n\n\n```",
            "tab\tand \"quotes\" and \\ backslash",
            "# Heading: with a colon",
        ] {
            let text = insert_notation("id:nb", &[None], &[source.to_owned()]).expect("notation");
            assert!(
                literals(&text).contains(&format!("{source:?}")),
                "{source:?} survives: {text}"
            );
        }
    }

    /// One commit is one document: the edit, the move, the removal, the
    /// rename and the insert all land in the same transaction.
    #[dialog_common::test]
    fn it_writes_a_whole_commit_as_one_document() {
        let a = assign_keys(&[("id:a".to_owned(), None)])[0].1.clone();
        let b = assign_keys(&[
            ("id:a".to_owned(), Some(a.clone())),
            ("id:b".to_owned(), None),
        ])[0]
            .1
            .clone();
        let c = assign_keys(&[
            ("id:b".to_owned(), Some(b.clone())),
            ("id:c".to_owned(), None),
        ])[0]
            .1
            .clone();
        let block = |entity: &str, source: &str, key: Option<&String>| Block {
            version: None,
            entity: entity.into(),
            source: source.into(),
            key: key.cloned(),
        };
        let stored = vec![
            block("id:a", "first", Some(&a)),
            block("id:b", "second", Some(&b)),
            block("id:c", "third", Some(&c)),
            block("id:d", "fourth", None),
        ];
        // c moves to the top, b is edited, d is deleted, a block is added.
        let edit = reconcile(
            &stored,
            &sources(&["third", "first", "second edited", "new"]),
        );
        let text = commit_notation("id:nb", &stored, &edit, Some("Renamed")).expect("notation");

        assert!(text.contains("block/edit!:\n  subject: id:b\n"), "{text}");
        assert!(text.contains("block/remove!:\n  subject: id:d\n"), "{text}");
        assert!(text.contains("key: \"\""), "an unkeyed removal: {text}");
        assert!(
            text.contains(&format!(
                "block/move!:\n  subject: id:c\n  notebook: id:nb\n  from: {c:?}\n"
            )),
            "a keyed block moves from its old key: {text}"
        );
        assert_eq!(
            text.matches("block/move!:").count() + text.matches("block/place!:").count(),
            1,
            "only the block that moved is re-keyed: {text}"
        );
        assert!(text.contains("block/insert!:"), "{text}");
        assert!(text.contains("prev: id:b"), "{text}");
        assert!(text.contains("notebook/retitle!:"), "{text}");
        let literals = literals(&text);
        for value in ["second edited", "new", "Renamed"] {
            assert!(literals.contains(&format!("{value:?}")), "{value}: {text}");
        }
    }

    /// An edit that changes nothing writes nothing.
    #[dialog_common::test]
    fn it_writes_no_commit_for_an_unchanged_document() {
        let key = assign_keys(&[("id:a".to_owned(), None)])[0].1.clone();
        let stored = vec![Block {
            version: None,
            entity: "id:a".into(),
            source: "first".into(),
            key: Some(key),
        }];
        let edit = reconcile(&stored, &sources(&["first"]));
        assert_eq!(commit_notation("id:nb", &stored, &edit, None), None);
    }

    /// The title is the leading heading's text.
    #[dialog_common::test]
    fn it_reads_the_title_from_the_leading_heading() {
        assert_eq!(title_of("# Notes\n\nbody"), Some("Notes".to_owned()));
    }

    /// Any ATX level titles the document; a notebook titled with `##` is
    /// still titled.
    #[dialog_common::test]
    fn it_reads_a_deeper_heading_as_the_title() {
        assert_eq!(title_of("### Deep\n\nbody"), Some("Deep".to_owned()));
    }

    /// A closing `#` run is decoration, not part of the name.
    #[dialog_common::test]
    fn it_strips_a_closing_hash_run() {
        assert_eq!(title_of("# Notes #\n"), Some("Notes".to_owned()));
    }

    /// A document that does not open with a heading has no title, so the
    /// notebook keeps the one it has rather than being renamed to a
    /// paragraph.
    #[dialog_common::test]
    fn it_reads_no_title_from_a_headingless_document() {
        assert_eq!(title_of("just a paragraph\n\n# Later"), None);
    }

    /// `#hashtag` is not a heading (no space), and an empty heading names
    /// nothing.
    #[dialog_common::test]
    fn it_reads_no_title_from_a_bare_hash() {
        assert_eq!(title_of("#\n"), None);
        assert_eq!(title_of("####### seven\n"), None);
    }

    /// Nothing created, nothing to send.
    #[dialog_common::test]
    fn it_writes_no_notation_when_nothing_was_created() {
        assert!(insert_notation("id:nb", &[Some("id:a".into())], &[]).is_none());
    }

    #[dialog_common::test]
    fn it_round_trips_blocks_through_a_document() {
        // Blocks as `split` itself would produce them: the heading is
        // already grouped with the paragraph it introduces.
        let blocks = vec![
            "# Title\n\nA paragraph.".to_owned(),
            "```dialog\nperson:\n\n  name: ?name\n```".to_owned(),
            "- a\n- b".to_owned(),
        ];
        assert_eq!(split(&project(&blocks)), blocks);
    }

    /// A heading titles what follows it, so the two are one unit of
    /// authorship: moving the section moves its heading with it.
    #[dialog_common::test]
    fn it_groups_a_heading_with_the_content_it_introduces() {
        let blocks = split("# Title\n\nA paragraph.\n\n# Next\n\nMore.");
        assert_eq!(blocks, vec!["# Title\n\nA paragraph.", "# Next\n\nMore."]);
    }

    /// A title/subtitle pair introduces the same content, so all three are
    /// one block.
    #[dialog_common::test]
    fn it_groups_consecutive_headings_with_one_body() {
        let blocks = split("# Title\n\n## Subtitle\n\nA paragraph.");
        assert_eq!(blocks, vec!["# Title\n\n## Subtitle\n\nA paragraph."]);
    }

    /// The cell case: a heading above a `dialog` fence is one block, so the
    /// heading travels with the cell it names.
    #[dialog_common::test]
    fn it_groups_a_heading_with_a_following_fence() {
        let document = "## Query\n\n```dialog\nconcept:\n```\n\nAfter.";
        let blocks = split(document);
        assert_eq!(
            blocks,
            vec!["## Query\n\n```dialog\nconcept:\n```", "After."]
        );
    }

    /// Only the FIRST chunk after a heading joins it — the rest of the
    /// section stands alone, so editing a later paragraph does not rewrite
    /// the heading.
    #[dialog_common::test]
    fn it_takes_only_the_first_chunk_under_a_heading() {
        let blocks = split("# Title\n\nFirst.\n\nSecond.");
        assert_eq!(blocks, vec!["# Title\n\nFirst.", "Second."]);
    }

    /// A trailing heading with nothing under it yet — the state right after
    /// typing one — is its own block rather than vanishing.
    #[dialog_common::test]
    fn it_keeps_a_trailing_heading_with_no_content() {
        let blocks = split("A paragraph.\n\n# Just typed");
        assert_eq!(blocks, vec!["A paragraph.", "# Just typed"]);
    }

    /// `#hashtag` and `#` without a space are not headings.
    #[dialog_common::test]
    fn it_does_not_read_a_bare_hash_as_a_heading() {
        let blocks = split("#hashtag\n\nA paragraph.");
        assert_eq!(blocks, vec!["#hashtag", "A paragraph."]);
    }

    fn stored(pairs: &[(&str, &str)]) -> Vec<Block> {
        pairs
            .iter()
            .map(|(entity, source)| Block {
                version: None,
                entity: (*entity).to_owned(),
                source: (*source).to_owned(),
                key: None,
            })
            .collect()
    }

    /// Keys already in order are kept; a block without one is placed
    /// between its neighbours, and one out of order is re-keyed.
    #[dialog_common::test]
    fn it_assigns_keys_between_kept_neighbours() {
        let first = assign_keys(&[("id:a".to_owned(), None)]);
        assert_eq!(first.len(), 1, "an only block gets a key");
        let a = first[0].1.clone();

        let appended = assign_keys(&[
            ("id:a".to_owned(), Some(a.clone())),
            ("id:b".to_owned(), None),
        ]);
        assert_eq!(appended.len(), 1, "only the new block is keyed");
        let b = appended[0].1.clone();
        assert!(a < b, "appended after: {a} < {b}");

        let between = assign_keys(&[
            ("id:a".to_owned(), Some(a.clone())),
            ("id:c".to_owned(), None),
            ("id:b".to_owned(), Some(b.clone())),
        ]);
        assert_eq!(between.len(), 1);
        let c = between[0].1.clone();
        assert!(a < c && c < b, "inserted between: {a} < {c} < {b}");

        let moved = assign_keys(&[
            ("id:b".to_owned(), Some(b.clone())),
            ("id:a".to_owned(), Some(a.clone())),
            ("id:c".to_owned(), Some(c.clone())),
        ]);
        assert_eq!(moved.len(), 1, "the block that moved is the one re-keyed");
        assert_eq!(moved[0].0, "id:b");
        assert!(moved[0].1 < a, "moved to the front: {} < {a}", moved[0].1);

        assert!(
            assign_keys(&[
                ("id:a".to_owned(), Some(a.clone())),
                ("id:b".to_owned(), Some(b.clone()))
            ])
            .is_empty(),
            "nothing to do when every key is in order"
        );
        // The keys `notebook.yaml` seeds its scratch blocks under.
        for seed in ["N1", "N5", "N9"] {
            assert!(
                dialog_corpus::position::Position::try_from(seed).is_ok(),
                "{seed} is a position"
            );
        }
    }

    fn keyed(entity: &str, source: &str, key: Option<&str>) -> Block {
        Block {
            entity: entity.to_owned(),
            source: source.to_owned(),
            key: key.map(str::to_owned),
            version: None,
        }
    }

    /// A block whose entry is missing from one read keeps the key it had,
    /// so it stays where it was instead of reading as unplaced.
    #[dialog_common::test]
    fn it_carries_a_key_across_a_missing_entry() {
        let base = vec![
            keyed("id:a", "A", Some("N1")),
            keyed("id:b", "B", Some("N5")),
            keyed("id:c", "C", Some("N9")),
        ];
        // `b`'s row rendered, its entry did not: `read_rows` puts it last.
        let mut rows = vec![
            keyed("id:a", "A", Some("N1")),
            keyed("id:c", "C", Some("N9")),
            keyed("id:b", "B", None),
        ];
        carry_keys(&mut rows, &base);
        sort_by_key(&mut rows);
        let order: Vec<&str> = rows.iter().map(|b| b.entity.as_str()).collect();
        assert_eq!(order, ["id:a", "id:b", "id:c"]);
        assert_eq!(rows[1].key.as_deref(), Some("N5"));

        // Nothing for a commit to re-place: every key is where it was.
        let order: Vec<(String, Option<String>)> = rows
            .iter()
            .map(|b| (b.entity.clone(), b.key.clone()))
            .collect();
        assert!(assign_keys(&order).is_empty());
    }

    /// A block that never had a key is still unplaced: carrying only
    /// fills in what was known.
    #[dialog_common::test]
    fn it_leaves_a_never_keyed_block_unplaced() {
        let base = vec![keyed("id:a", "A", Some("N1")), keyed("id:b", "B", None)];
        let mut rows = vec![keyed("id:a", "A", Some("N1")), keyed("id:b", "B", None)];
        carry_keys(&mut rows, &base);
        assert_eq!(rows[1].key, None);
    }

    /// An entry that renders with a different key wins over the one
    /// carried: carrying fills gaps, it never overrides what shows.
    #[dialog_common::test]
    fn it_takes_a_rendered_key_over_a_carried_one() {
        let base = vec![keyed("id:a", "A", Some("N1"))];
        let mut rows = vec![keyed("id:a", "A", Some("N7"))];
        carry_keys(&mut rows, &base);
        assert_eq!(rows[0].key.as_deref(), Some("N7"));
    }

    /// An inserted block counts as landed once its entry shows, not as
    /// soon as its row does.
    #[dialog_common::test]
    fn it_waits_for_an_inserted_blocks_entry() {
        let base = vec![keyed("id:a", "A", Some("N1"))];
        let inserts = vec!["Hello world".to_owned()];
        let rows = vec![
            keyed("id:a", "A", Some("N1")),
            keyed("id:new", "Hello world", None),
        ];
        assert!(landed_inserts(&rows, &base, &inserts, false).is_empty());
        assert_eq!(landed_inserts(&rows, &base, &inserts, true).len(), 1);

        let rows = vec![
            keyed("id:a", "A", Some("N1")),
            keyed("id:new", "Hello world", Some("N3")),
        ];
        let landed = landed_inserts(&rows, &base, &inserts, false);
        assert_eq!(landed.len(), 1);
        assert_eq!(landed[0].entity, "id:new");
    }

    fn sources(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).to_owned()).collect()
    }

    /// The point of content matching: a paragraph cut and pasted elsewhere
    /// keeps its entity and writes NO source. Only the order moved.
    #[dialog_common::test]
    fn it_reads_a_moved_block_as_a_reorder_not_a_rewrite() {
        let before = stored(&[("a", "first"), ("b", "second"), ("c", "third")]);
        let edit = reconcile(&before, &sources(&["third", "first", "second"]));

        assert!(edit.changed.is_empty(), "a move rewrites nothing");
        assert!(edit.created.is_empty());
        assert!(edit.removed.is_empty());
        assert!(edit.reordered);
        assert_eq!(
            edit.order,
            vec![
                Some("c".to_owned()),
                Some("a".to_owned()),
                Some("b".to_owned())
            ]
        );
    }

    /// Editing a block in place writes that one block and leaves the order
    /// alone — the common case, and the one write amplification would ruin.
    #[dialog_common::test]
    fn it_writes_only_the_edited_block() {
        let before = stored(&[("a", "first"), ("b", "second"), ("c", "third")]);
        let edit = reconcile(&before, &sources(&["first", "second edited", "third"]));

        assert_eq!(
            edit.changed,
            vec![("b".to_owned(), "second edited".to_owned())]
        );
        assert!(edit.created.is_empty());
        assert!(edit.removed.is_empty());
        assert!(!edit.reordered, "an in-place edit is not a reorder");
    }

    #[dialog_common::test]
    fn it_reports_an_inserted_block_as_created() {
        let before = stored(&[("a", "first"), ("b", "second")]);
        let edit = reconcile(&before, &sources(&["first", "middle", "second"]));

        assert_eq!(edit.created, vec!["middle".to_owned()]);
        assert!(edit.changed.is_empty(), "neighbours are untouched");
        assert_eq!(
            edit.order,
            vec![Some("a".to_owned()), None, Some("b".to_owned())]
        );
        assert!(edit.reordered);
    }

    #[dialog_common::test]
    fn it_reports_a_deleted_block_as_removed() {
        let before = stored(&[("a", "first"), ("b", "second"), ("c", "third")]);
        let edit = reconcile(&before, &sources(&["first", "third"]));

        assert_eq!(edit.removed, vec!["b".to_owned()]);
        assert!(edit.changed.is_empty());
        assert_eq!(edit.order, vec![Some("a".to_owned()), Some("c".to_owned())]);
    }

    /// Two identical paragraphs must claim two different stored blocks, not
    /// both claim the first — otherwise one is spuriously reported removed.
    #[dialog_common::test]
    fn it_keeps_duplicate_sources_distinct() {
        let before = stored(&[("a", "same"), ("b", "same")]);
        let edit = reconcile(&before, &sources(&["same", "same"]));

        assert!(edit.changed.is_empty());
        assert!(edit.removed.is_empty());
        assert!(edit.created.is_empty());
        assert!(!edit.reordered);
    }

    /// A move AND an edit in one pass: the moved block keeps its identity,
    /// and only the genuinely edited one is written.
    #[dialog_common::test]
    fn it_separates_a_move_from_an_edit_in_the_same_pass() {
        let before = stored(&[("a", "first"), ("b", "second"), ("c", "third")]);
        let edit = reconcile(&before, &sources(&["third", "first edited", "second"]));

        assert_eq!(
            edit.changed,
            vec![("a".to_owned(), "first edited".to_owned())],
            "only the edited block is written"
        );
        assert_eq!(
            edit.order,
            vec![
                Some("c".to_owned()),
                Some("a".to_owned()),
                Some("b".to_owned())
            ]
        );
    }

    /// A block typed at the top while one at the bottom is deleted is a
    /// creation and a removal, never the deleted block rewritten with the
    /// new text. Pairing leftovers by order alone did exactly that.
    #[dialog_common::test]
    fn it_does_not_pair_an_insert_with_a_distant_deletion() {
        let before = stored(&[("a", "first"), ("b", "second"), ("c", "third")]);
        let edit = reconcile(&before, &sources(&["new", "first", "second"]));

        assert!(edit.changed.is_empty(), "nothing is rewritten: {edit:?}");
        assert_eq!(edit.created, vec!["new".to_owned()]);
        assert_eq!(edit.removed, vec!["c".to_owned()]);
    }

    /// Typing a new block above an edited one keeps the edited block's
    /// identity: the edit is written to it, and the new block is created.
    #[dialog_common::test]
    fn it_keeps_an_edited_block_when_a_block_is_added_beside_it() {
        let before = stored(&[("a", "first"), ("b", "second")]);
        let edit = reconcile(&before, &sources(&["first", "inserted", "second, edited"]));

        assert_eq!(
            edit.changed,
            vec![("b".to_owned(), "second, edited".to_owned())]
        );
        assert_eq!(edit.created, vec!["inserted".to_owned()]);
        assert!(edit.removed.is_empty());
        assert_eq!(
            edit.order,
            vec![Some("a".to_owned()), None, Some("b".to_owned())]
        );
    }

    /// Splitting a paragraph keeps its identity on the half that resembles
    /// it most and creates the other.
    #[dialog_common::test]
    fn it_keeps_identity_across_a_split() {
        let before = stored(&[("a", "hello there, world")]);
        let edit = reconcile(&before, &sources(&["hello there,", "world"]));

        assert_eq!(
            edit.changed,
            vec![("a".to_owned(), "hello there,".to_owned())]
        );
        assert_eq!(edit.created, vec!["world".to_owned()]);
        assert!(edit.removed.is_empty());
    }

    /// Nothing changed at all: no writes, no reorder. Leaving a block you
    /// only read must be free.
    #[dialog_common::test]
    fn it_reports_no_edit_when_nothing_changed() {
        let before = stored(&[("a", "first"), ("b", "second")]);
        let edit = reconcile(&before, &sources(&["first", "second"]));

        assert_eq!(
            edit,
            Edit {
                changed: Vec::new(),
                created: Vec::new(),
                removed: Vec::new(),
                order: vec![Some("a".to_owned()), Some("b".to_owned())],
                reordered: false,
            }
        );
    }

    /// The invariant a seed must satisfy: blocks written into the store have
    /// to be exactly what `split` produces from their own projection.
    /// Otherwise the first edit re-partitions the document — a heading seeded
    /// apart from its paragraph merges on parse, every later block shifts by
    /// one, and the writes land on the wrong entities.
    #[dialog_common::test]
    fn it_leaves_correctly_partitioned_blocks_alone() {
        // As `notebook.yaml` seeds them: the heading already grouped with the
        // paragraph it introduces.
        let seeded = vec![
            "# Scratch\n\nA `dialog-yaml` fence is a live cell.".to_owned(),
            "```dialog-yaml\nconcept:\n```".to_owned(),
            "Query cells run on their own.".to_owned(),
        ];
        assert_eq!(split(&project(&seeded)), seeded);

        // And the failure it guards: a heading seeded on its own merges with
        // the next block, so three stored blocks parse back as two.
        let ungrouped = vec![
            "# Scratch".to_owned(),
            "A `dialog-yaml` fence is a live cell.".to_owned(),
            "Query cells run on their own.".to_owned(),
        ];
        assert_ne!(split(&project(&ungrouped)), ungrouped);
    }

    /// A block the editor normalized keeps the editor's spelling while its
    /// row is unchanged, so the projection equals the editor's text and is
    /// not written back into it. A row that changed is projected as stored.
    #[dialog_common::test]
    fn it_keeps_the_editors_spelling_of_an_unchanged_row() {
        let rows = stored(&[("a", "ends with a space "), ("b", "remote edit")]);
        let seen: std::collections::HashMap<String, String> = [
            ("a".to_owned(), "ends with a space ".to_owned()),
            ("b".to_owned(), "before".to_owned()),
        ]
        .into_iter()
        .collect();
        let base = stored(&[("a", "ends with a space"), ("b", "before")]);

        let mut projected = rows.clone();
        respell(&mut projected, &seen, &base);
        assert_eq!(projected[0].source, "ends with a space", "unchanged row");
        assert_eq!(projected[1].source, "remote edit", "changed row");

        // The first projection has seen nothing, so it projects the rows.
        let mut first = rows.clone();
        respell(&mut first, &std::collections::HashMap::new(), &base);
        assert_eq!(first, rows);
    }

    #[dialog_common::test]
    fn it_round_trips_an_empty_document() {
        let blocks: Vec<String> = Vec::new();
        assert_eq!(project(&blocks), "");
        assert_eq!(split(""), blocks);
    }
}
