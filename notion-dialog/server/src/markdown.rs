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
//! | child page / database | `[📄 Title](page:<id>)` (read-only) |
//!
//! Children of any block are indented four spaces under it.

use serde_json::Value as Json;

use crate::model::BlockSpec;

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
        let block = if let Some(lang) = body.strip_prefix("```") {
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
}
