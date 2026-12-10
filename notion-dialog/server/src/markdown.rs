//! Pages as markdown, the form an agent reads and writes most easily.
//!
//! Block text is already inline markdown (`**bold**`, `*italic*`,
//! `~~strike~~`, `` `code` ``, `[link](url)`, `<u>underline</u>`,
//! `<span color="red">color</span>`, page mentions as
//! `[Title](page:<id>)`). Blocks map to lines:
//!
//! | block | markdown |
//! |---|---|
//! | heading_1..3 | `#`, `##`, `###` |
//! | bulleted_list | `- item` |
//! | numbered_list | `1. item` |
//! | to_do | `- [ ] task` / `- [x] done` |
//! | toggle | `> [!toggle] summary`, children indented |
//! | quote | `> text` |
//! | callout | `<aside>💡 text</aside>` |
//! | divider | `---` |
//! | code | fenced block with language |
//! | image | `![caption](url)` |
//! | bookmark | `<bookmark>url</bookmark>` |
//! | equation | `$$ tex $$` |
//! | table_of_contents | `[TOC]` |
//! | table, its table_row children | `\| a \| b \|` rows, the first a header, then `\| --- \| --- \|` |
//! | child page / database | `[📄 Title](page:<id>)` (read-only) |
//!
//! Children of any block are indented four spaces under it.
//!
//! A `table_row`'s text is its own markdown row, `| a | b |`, so search,
//! history and export read it like any other text; a `|` inside a cell is
//! written `\|`. [`table_cells`] and [`table_row`] convert between the row
//! and its cells.

use serde_json::Value as Json;

use crate::model::BlockSpec;

/// The cells of a markdown table row, `| a | b |`, unescaping `\|`.
pub fn table_cells(row: &str) -> Vec<String> {
    let t = row.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = match t.strip_suffix('|') {
        Some(rest) if !rest.ends_with('\\') => rest,
        _ => t,
    };
    let mut cells = vec![String::new()];
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cells.last_mut().unwrap().push('|');
                chars.next();
            }
            '|' => cells.push(String::new()),
            _ => cells.last_mut().unwrap().push(c),
        }
    }
    cells.into_iter().map(|c| c.trim().to_string()).collect()
}

/// The markdown row for `cells`, escaping `|`.
pub fn table_row(cells: &[String]) -> String {
    let inner: Vec<String> = cells
        .iter()
        .map(|c| c.replace('\n', " ").replace('|', "\\|"))
        .collect();
    format!("| {} |", inner.join(" | "))
}

/// A table row line: it starts and ends with an unescaped `|`.
fn is_table_line(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 2 && t.starts_with('|') && t.ends_with('|') && !t.ends_with("\\|")
}

/// The line under a table's header: `| --- | :---: |`.
fn is_separator(line: &str) -> bool {
    is_table_line(line)
        && table_cells(line).iter().all(|c| {
            let c = c.trim_matches(':');
            !c.is_empty() && c.chars().all(|ch| ch == '-')
        })
}

pub fn export(blocks: &[Json]) -> String {
    let mut out = String::new();
    write_blocks(blocks, 0, &mut out);
    out.trim_end().to_string() + "\n"
}

fn write_blocks(blocks: &[Json], depth: usize, out: &mut String) {
    let pad = "    ".repeat(depth);
    let mut number = 0;
    for block in blocks {
        let kind = block["type"].as_str().unwrap_or("paragraph");
        let text = block["text"].as_str().unwrap_or("");
        if kind == "numbered_list" {
            number += 1;
        } else {
            number = 0;
        }
        let line = match kind {
            "heading_1" => format!("# {text}"),
            "heading_2" => format!("## {text}"),
            "heading_3" => format!("### {text}"),
            "bulleted_list" => format!("- {text}"),
            "numbered_list" => format!("{number}. {text}"),
            "to_do" => format!(
                "- [{}] {text}",
                if block["checked"].as_bool().unwrap_or(false) {
                    "x"
                } else {
                    " "
                }
            ),
            "toggle" => format!("> [!toggle] {text}"),
            "quote" => text
                .lines()
                .map(|l| format!("> {l}"))
                .collect::<Vec<_>>()
                .join(&format!("\n{pad}")),
            "callout" => format!(
                "<aside>{} {text}</aside>",
                block["icon"].as_str().unwrap_or("💡")
            ),
            "divider" => "---".into(),
            "code" => {
                let body = text
                    .lines()
                    .map(|l| format!("{pad}{l}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!(
                    "```{}\n{body}\n{pad}```",
                    block["language"].as_str().unwrap_or("")
                )
            }
            "image" => format!(
                "![{}]({})",
                block["caption"].as_str().unwrap_or(""),
                block["url"].as_str().unwrap_or("")
            ),
            "bookmark" => format!(
                "<bookmark>{}</bookmark>",
                block["url"].as_str().unwrap_or("")
            ),
            "equation" => format!("$$ {text} $$"),
            "table_of_contents" => "[TOC]".into(),
            "table" => {
                let rows: Vec<&str> = block["children"]
                    .as_array()
                    .map(|rows| rows.iter().filter_map(|r| r["text"].as_str()).collect())
                    .unwrap_or_default();
                let columns = rows.first().map_or(1, |r| table_cells(r).len());
                let separator = table_row(&vec!["---".to_string(); columns]);
                let mut lines = vec![rows.first().copied().unwrap_or("|  |"), &separator];
                lines.extend(rows.iter().skip(1));
                out.push_str(&pad);
                out.push_str(&lines.join(&format!("\n{pad}")));
                out.push_str("\n\n");
                continue;
            }
            "page" | "database" => {
                let icon = block["icon"].as_str().unwrap_or(if kind == "page" {
                    "📄"
                } else {
                    "🗃️"
                });
                let title = if text.is_empty() { "Untitled" } else { text };
                format!(
                    "[{icon} {title}](page:{})",
                    block["id"].as_str().unwrap_or("")
                )
            }
            _ => text.replace('\n', &format!("  \n{pad}")),
        };
        out.push_str(&pad);
        out.push_str(&line);
        out.push('\n');
        if let Some(children) = block["children"].as_array()
            && !children.is_empty()
        {
            write_blocks(children, depth + 1, out);
        }
        if depth == 0 && !matches!(kind, "bulleted_list" | "numbered_list" | "to_do") {
            out.push('\n');
        }
    }
}

fn indent_of(line: &str) -> usize {
    let mut n = 0;
    for c in line.chars() {
        match c {
            ' ' => n += 1,
            '\t' => n += 4,
            _ => break,
        }
    }
    n
}

fn spec(kind: &str, text: &str) -> BlockSpec {
    BlockSpec {
        kind: kind.into(),
        text: Some(text.into()),
        ..BlockSpec::default()
    }
}

/// Parse one line (indentation already removed) into a block.
fn parse_line(line: &str) -> BlockSpec {
    let t = line.trim_end();
    // Markdown goes to six levels and blocks to three: a deeper heading
    // is the smallest one.
    for deeper in ["###### ", "##### ", "#### "] {
        if let Some(r) = t.strip_prefix(deeper) {
            return spec("heading_3", r);
        }
    }
    if let Some(r) = t.strip_prefix("### ") {
        return spec("heading_3", r);
    }
    if let Some(r) = t.strip_prefix("## ") {
        return spec("heading_2", r);
    }
    if let Some(r) = t.strip_prefix("# ") {
        return spec("heading_1", r);
    }
    for (prefix, checked) in [
        ("- [ ] ", false),
        ("- [x] ", true),
        ("- [X] ", true),
        ("* [ ] ", false),
        ("* [x] ", true),
    ] {
        if let Some(r) = t.strip_prefix(prefix) {
            let mut s = spec("to_do", r);
            s.checked = Some(checked);
            return s;
        }
    }
    if let Some(r) = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("+ "))
    {
        return spec("bulleted_list", r);
    }
    if let Some(dot) = t.find(". ")
        && dot > 0
        && dot <= 4
        && t[..dot].chars().all(|c| c.is_ascii_digit())
    {
        return spec("numbered_list", &t[dot + 2..]);
    }
    if let Some(r) = t
        .strip_prefix("> [!toggle] ")
        .or_else(|| t.strip_prefix("▸ "))
    {
        return spec("toggle", r);
    }
    if let Some(r) = t.strip_prefix("> ").or_else(|| (t == ">").then_some("")) {
        return spec("quote", r);
    }
    if t == "---" || t == "***" || t == "___" {
        return spec("divider", "");
    }
    if t == "[TOC]" {
        return spec("table_of_contents", "");
    }
    if let Some(r) = t
        .strip_prefix("<aside>")
        .and_then(|r| r.strip_suffix("</aside>"))
    {
        let r = r.trim();
        let mut parts = r.splitn(2, ' ');
        let first = parts.next().unwrap_or("");
        let is_emoji =
            !first.is_empty() && !first.chars().next().is_some_and(|c| c.is_alphanumeric());
        let mut s = if is_emoji {
            spec("callout", parts.next().unwrap_or(""))
        } else {
            spec("callout", r)
        };
        if is_emoji {
            s.icon = Some(first.into());
        }
        return s;
    }
    if let Some(r) = t
        .strip_prefix("<bookmark>")
        .and_then(|r| r.strip_suffix("</bookmark>"))
    {
        let mut s = spec("bookmark", "");
        s.url = Some(r.trim().into());
        return s;
    }
    if let Some(r) = t.strip_prefix("$$").and_then(|r| r.strip_suffix("$$")) {
        return spec("equation", r.trim());
    }
    if let Some(r) = t.strip_prefix("![")
        && let Some(close) = r.find("](")
        && r.ends_with(')')
    {
        let mut s = spec("image", "");
        s.caption = Some(r[..close].into()).filter(|c: &String| !c.is_empty());
        s.url = Some(r[close + 2..r.len() - 1].into());
        return s;
    }
    spec("paragraph", t)
}

/// Blocks for `markdown`, nested by indentation.
pub fn import(markdown: &str) -> Vec<BlockSpec> {
    let lines: Vec<&str> = markdown.lines().collect();
    // Each entry: (indent, path to the block from the roots).
    let mut roots: Vec<BlockSpec> = Vec::new();
    let mut stack: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut i = 0;
    let mut last_was_paragraph = false;
    while i < lines.len() {
        let raw = lines[i];
        if raw.trim().is_empty() {
            last_was_paragraph = false;
            i += 1;
            continue;
        }
        let indent = indent_of(raw);
        let body = raw.trim_start();
        let block =
            if is_table_line(body) && lines.get(i + 1).is_some_and(|next| is_separator(next)) {
                let mut table = spec("table", "");
                table
                    .children
                    .push(spec("table_row", &table_row(&table_cells(body))));
                i += 2;
                while i < lines.len() && is_table_line(lines[i]) && indent_of(lines[i]) == indent {
                    let cells = table_cells(lines[i]);
                    table.children.push(spec("table_row", &table_row(&cells)));
                    i += 1;
                }
                i -= 1;
                table
            } else if let Some(lang) = body.strip_prefix("```") {
                let mut code = Vec::new();
                i += 1;
                while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                    let l = lines[i];
                    let strip = indent_of(l).min(indent);
                    code.push(
                        &l[l.char_indices()
                            .nth(strip)
                            .map(|(p, _)| p)
                            .unwrap_or(l.len())..],
                    );
                    i += 1;
                }
                let mut s = spec("code", &code.join("\n"));
                s.language = Some(lang.trim().into()).filter(|l: &String| !l.is_empty());
                s
            } else {
                parse_line(body)
            };
        i += 1;
        // A soft-wrapped paragraph continues on the next line.
        if block.kind == "paragraph"
            && last_was_paragraph
            && let Some((top_indent, path)) = stack.last()
            && *top_indent == indent
        {
            let target = locate(&mut roots, path);
            if target.kind == "paragraph" {
                let joined = format!(
                    "{}\n{}",
                    target
                        .text
                        .clone()
                        .unwrap_or_default()
                        .trim_end_matches("  "),
                    block.text.unwrap_or_default()
                );
                target.text = Some(joined);
                continue;
            }
        }
        last_was_paragraph = block.kind == "paragraph" && raw.ends_with("  ");
        while stack.last().is_some_and(|(d, _)| *d >= indent) {
            stack.pop();
        }
        let path = match stack.last() {
            Some((_, parent_path)) => {
                let parent = locate(&mut roots, parent_path);
                parent.children.push(block);
                let mut p = parent_path.clone();
                p.push(parent.children.len() - 1);
                p
            }
            None => {
                roots.push(block);
                vec![roots.len() - 1]
            }
        };
        stack.push((indent, path));
    }
    roots
}

fn locate<'a>(roots: &'a mut [BlockSpec], path: &[usize]) -> &'a mut BlockSpec {
    let mut node = &mut roots[path[0]];
    for idx in &path[1..] {
        node = &mut node.children[*idx];
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn it_imports_deeper_headings_as_the_smallest_heading() {
        let blocks = import("#### Four\n\n###### Six\n\n####### Seven\n\n#hashtag\n");
        let got: Vec<(&str, Option<&str>)> = blocks
            .iter()
            .map(|b| (b.kind.as_str(), b.text.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("heading_3", Some("Four")),
                ("heading_3", Some("Six")),
                ("paragraph", Some("####### Seven")),
                ("paragraph", Some("#hashtag")),
            ]
        );
    }

    #[test]
    fn it_imports_nested_lists_and_blocks() {
        let md = "# Title\n\nSome **bold** text\n\n- one\n    - nested\n- [x] done\n1. first\n2. second\n\n```rust\nfn main() {}\n```\n\n<aside>⚠️ Careful</aside>\n---\n> [!toggle] More\n    hidden\n";
        let blocks = import(md);
        let kinds: Vec<&str> = blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "heading_1",
                "paragraph",
                "bulleted_list",
                "to_do",
                "numbered_list",
                "numbered_list",
                "code",
                "callout",
                "divider",
                "toggle"
            ]
        );
        assert_eq!(blocks[2].children[0].text.as_deref(), Some("nested"));
        assert_eq!(blocks[3].checked, Some(true));
        assert_eq!(blocks[6].language.as_deref(), Some("rust"));
        assert_eq!(blocks[6].text.as_deref(), Some("fn main() {}"));
        assert_eq!(blocks[7].icon.as_deref(), Some("⚠️"));
        assert_eq!(blocks[9].children[0].text.as_deref(), Some("hidden"));
    }

    #[test]
    fn it_round_trips_through_export() {
        let blocks = json!([
            {"type": "heading_2", "text": "Plan"},
            {"type": "to_do", "text": "Ship", "checked": false, "children": [
                {"type": "bulleted_list", "text": "tests", "children": []}
            ]},
            {"type": "code", "text": "a\nb", "language": "js", "children": []},
            {"type": "callout", "text": "Hi", "icon": "🔥", "children": []}
        ]);
        let md = export(blocks.as_array().unwrap());
        let back = import(&md);
        assert_eq!(back.len(), 4);
        assert_eq!(back[1].children[0].kind, "bulleted_list");
        assert_eq!(back[2].text.as_deref(), Some("a\nb"));
        assert_eq!(back[3].icon.as_deref(), Some("🔥"));
    }

    #[test]
    fn it_imports_a_table_as_rows_under_a_table_block() {
        let md = "Before\n\n| Feature | MCP | Web |\n| :--- | :-: | --- |\n| **Sign in** | ✓ | `a\\|b` |\n| Share |  | ◐ |\n\nAfter\n";
        let blocks = import(md);
        let kinds: Vec<&str> = blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(kinds, ["paragraph", "table", "paragraph"]);
        let rows: Vec<Vec<String>> = blocks[1]
            .children
            .iter()
            .map(|r| {
                assert_eq!(r.kind, "table_row");
                table_cells(r.text.as_deref().unwrap())
            })
            .collect();
        assert_eq!(
            rows,
            [
                vec!["Feature", "MCP", "Web"],
                vec!["**Sign in**", "✓", "`a|b`"],
                vec!["Share", "", "◐"],
            ]
        );
    }

    #[test]
    fn it_leaves_pipe_lines_without_a_separator_as_text() {
        let blocks = import("| not | a table |\n| still not |\n");
        assert!(blocks.iter().all(|b| b.kind == "paragraph"));
    }

    #[test]
    fn it_round_trips_a_table_through_export() {
        let rows = [vec!["A", "B"], vec!["1", "x|y"], vec!["2", ""]];
        let children: Vec<Json> = rows
            .iter()
            .map(|cells| {
                let cells: Vec<String> = cells.iter().map(|c| c.to_string()).collect();
                json!({"type": "table_row", "text": table_row(&cells)})
            })
            .collect();
        let md = export(&[json!({"type": "table", "text": "", "children": children})]);
        assert_eq!(md, "| A | B |\n| --- | --- |\n| 1 | x\\|y |\n| 2 |  |\n");
        let back = import(&md);
        assert_eq!(back.len(), 1);
        assert_eq!(
            table_cells(back[0].children[1].text.as_deref().unwrap()),
            ["1", "x|y"]
        );
    }
}
