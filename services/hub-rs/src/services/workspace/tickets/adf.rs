//! Atlassian Document Format (what Jira Cloud's v3 API sends for
//! descriptions and comments) as Markdown, so the app renders tickets with
//! the Markdown it already draws. Unknown nodes keep their text: nothing a
//! newer Jira adds is ever dropped silently.
use serde_json::Value;

/// A description or comment body: ADF on Jira Cloud, plain (wiki) text on
/// Jira Server, nothing when absent.
pub(crate) fn body(value: &Value) -> String {
    match value {
        Value::String(text) => text.trim().to_owned(),
        Value::Object(_) => to_markdown(value),
        _ => String::new(),
    }
}

pub(crate) fn to_markdown(doc: &Value) -> String {
    let mut out = String::new();
    blocks(children(doc), "", &mut out);
    out.trim().to_owned()
}

fn children(node: &Value) -> &[Value] {
    node["content"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn attr<'a>(node: &'a Value, key: &str) -> &'a str {
    node["attrs"][key].as_str().unwrap_or_default()
}

/// Block nodes, each starting on its own line with `prefix` (a quote or a
/// list item's indentation) and separated by a blank line.
fn blocks(nodes: &[Value], prefix: &str, out: &mut String) {
    for (ix, node) in nodes.iter().enumerate() {
        if ix > 0 {
            out.push_str(prefix.trim_end());
            out.push('\n');
        }
        block(node, prefix, out);
    }
}

fn line(prefix: &str, text: &str, out: &mut String) {
    for part in text.split('\n') {
        out.push_str(prefix);
        out.push_str(part);
        out.push('\n');
    }
}

fn block(node: &Value, prefix: &str, out: &mut String) {
    match node["type"].as_str().unwrap_or_default() {
        "paragraph" => line(prefix, &inline(children(node)), out),
        "heading" => {
            let level = node["attrs"]["level"].as_u64().unwrap_or(1).clamp(1, 6) as usize;
            line(
                prefix,
                &format!("{} {}", "#".repeat(level), inline(children(node))),
                out,
            );
        }
        "bulletList" => list(node, prefix, None, out),
        "orderedList" => {
            let start = node["attrs"]["order"].as_u64().unwrap_or(1);
            list(node, prefix, Some(start), out)
        }
        "taskList" => list(node, prefix, None, out),
        "codeBlock" => {
            let text: String = children(node)
                .iter()
                .filter_map(|n| n["text"].as_str())
                .collect();
            let fence = "`".repeat(longest_run(&text, '`').max(2) + 1);
            line(prefix, &format!("{fence}{}", attr(node, "language")), out);
            line(prefix, &text, out);
            line(prefix, &fence, out);
        }
        "blockquote" => blocks(children(node), &format!("{prefix}> "), out),
        "panel" => {
            let kind = attr(node, "panelType");
            if !kind.is_empty() {
                line(
                    &format!("{prefix}> "),
                    &format!("**{}**", title_case(kind)),
                    out,
                );
            }
            blocks(children(node), &format!("{prefix}> "), out)
        }
        "expand" | "nestedExpand" => {
            let title = attr(node, "title");
            if !title.is_empty() {
                line(prefix, &format!("**{title}**"), out);
            }
            blocks(children(node), prefix, out)
        }
        "rule" => line(prefix, "---", out),
        "table" => table(node, prefix, out),
        "mediaSingle" | "mediaGroup" => {
            let names: Vec<String> = children(node).iter().map(media).collect();
            line(prefix, &names.join(" "), out);
        }
        "media" => line(prefix, &media(node), out),
        "blockCard" | "embedCard" => {
            let url = attr(node, "url");
            line(prefix, &format!("<{url}>"), out);
        }
        // Text-like nodes at block level, and anything unknown with text.
        _ if node["text"].is_string() || !children(node).is_empty() => {
            let text = if node["text"].is_string() {
                inline(std::slice::from_ref(node))
            } else if children(node).iter().all(is_inline) {
                inline(children(node))
            } else {
                blocks(children(node), prefix, out);
                return;
            };
            line(prefix, &text, out)
        }
        _ => {}
    }
}

fn is_inline(node: &Value) -> bool {
    matches!(
        node["type"].as_str().unwrap_or_default(),
        "text"
            | "hardBreak"
            | "mention"
            | "emoji"
            | "inlineCard"
            | "status"
            | "date"
            | "placeholder"
            | "inlineExtension"
            | "mediaInline"
    )
}

fn list(node: &Value, prefix: &str, start: Option<u64>, out: &mut String) {
    let mut number = start;
    let mut last_marker_width = 2;
    for item in children(node) {
        // ADF nests a task list directly in its parent list, after the item
        // it belongs under: indent it under that item.
        if matches!(
            item["type"].as_str(),
            Some("taskList" | "bulletList" | "orderedList")
        ) {
            let nested = format!("{prefix}{}", " ".repeat(last_marker_width));
            block(item, &nested, out);
            continue;
        }
        let marker = match (start, item["type"].as_str()) {
            (Some(_), _) => {
                let n = number.unwrap_or(1);
                number = Some(n + 1);
                format!("{n}. ")
            }
            (None, Some("taskItem")) if attr(item, "state") == "DONE" => "- [x] ".into(),
            (None, Some("taskItem")) => "- [ ] ".into(),
            (None, _) => "- ".into(),
        };
        // Continuation lines and nested lists line up with the item's text,
        // which starts after the list marker (a task's `[ ] ` is text).
        let width = if marker.starts_with("- [") {
            2
        } else {
            marker.len()
        };
        last_marker_width = width;
        let indent = format!("{prefix}{}", " ".repeat(width));
        let mut body = String::new();
        // A task item holds inline content directly; a list item holds blocks.
        if children(item).iter().all(is_inline) {
            line("", &inline(children(item)), &mut body);
        } else {
            for (ix, child) in children(item).iter().enumerate() {
                // Nested lists sit directly under the item's text.
                let nested = matches!(
                    child["type"].as_str(),
                    Some("bulletList" | "orderedList" | "taskList")
                );
                if ix > 0 && !nested {
                    body.push('\n');
                }
                block(child, "", &mut body);
            }
        }
        for (ix, text) in body.trim_end().split('\n').enumerate() {
            if ix == 0 {
                out.push_str(prefix);
                out.push_str(&marker);
            } else if text.is_empty() {
                out.push_str(prefix.trim_end());
                out.push('\n');
                continue;
            } else {
                out.push_str(&indent);
            }
            out.push_str(text);
            out.push('\n');
        }
    }
}

fn table(node: &Value, prefix: &str, out: &mut String) {
    let rows: Vec<Vec<String>> = children(node)
        .iter()
        .map(|row| {
            children(row)
                .iter()
                .map(|cell| {
                    let mut text = String::new();
                    blocks(children(cell), "", &mut text);
                    text.trim().replace('\n', " ").replace('|', "\\|")
                })
                .collect()
        })
        .collect();
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return;
    }
    for (ix, row) in rows.iter().enumerate() {
        let mut cells = row.clone();
        cells.resize(width, String::new());
        line(prefix, &format!("| {} |", cells.join(" | ")), out);
        if ix == 0 {
            line(prefix, &format!("|{}", " --- |".repeat(width)), out);
        }
    }
}

fn media(node: &Value) -> String {
    let name = [
        attr(node, "alt"),
        attr(node, "filename"),
        attr(node, "name"),
    ]
    .into_iter()
    .find(|n| !n.is_empty())
    .unwrap_or("attachment");
    format!("📎 {name}")
}

/// The longest run of `c` in `text`.
fn longest_run(text: &str, c: char) -> usize {
    let (mut longest, mut run) = (0, 0);
    for ch in text.chars() {
        run = if ch == c { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

fn title_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn inline(nodes: &[Value]) -> String {
    let mut out = String::new();
    for node in nodes {
        match node["type"].as_str().unwrap_or_default() {
            "text" => out.push_str(&marked(node)),
            // Two trailing spaces: a Markdown hard line break.
            "hardBreak" => out.push_str("  \n"),
            "mention" => {
                let text = attr(node, "text");
                out.push_str(if text.is_empty() { "@someone" } else { text });
            }
            "emoji" => {
                let text = attr(node, "text");
                out.push_str(if text.is_empty() {
                    attr(node, "shortName")
                } else {
                    text
                });
            }
            "inlineCard" => {
                let url = attr(node, "url");
                if !url.is_empty() {
                    out.push_str(&format!("<{url}>"));
                }
            }
            "status" => out.push_str(&format!("`{}`", attr(node, "text"))),
            "date" => {
                let stamp = attr(node, "timestamp").parse::<i64>().ok().and_then(|ms| {
                    chrono::DateTime::from_timestamp_millis(ms)
                        .map(|d| d.format("%Y-%m-%d").to_string())
                });
                out.push_str(&stamp.unwrap_or_default());
            }
            "mediaInline" => out.push_str(&media(node)),
            _ => {
                if let Some(text) = node["text"].as_str() {
                    out.push_str(text);
                } else {
                    out.push_str(&inline(children(node)));
                }
            }
        }
    }
    out
}

/// A text node with its marks as Markdown. Code wins over every other mark
/// (Markdown cannot style inside a code span).
fn marked(node: &Value) -> String {
    let text = node["text"].as_str().unwrap_or_default();
    let marks = node["marks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let has = |kind: &str| marks.iter().any(|m| m["type"] == kind);
    if has("code") {
        // A run longer than any inside, padded when the text touches a tick.
        let tick = "`".repeat(longest_run(text, '`') + 1);
        let pad = if text.starts_with('`') || text.ends_with('`') {
            " "
        } else {
            ""
        };
        return format!("{tick}{pad}{text}{pad}{tick}");
    }
    // Keep surrounding spaces outside the markers, which Markdown requires.
    let core = text.trim();
    if core.is_empty() {
        return text.to_owned();
    }
    let lead = &text[..text.len() - text.trim_start().len()];
    let trail = &text[text.trim_end().len()..];
    let mut styled = core.to_owned();
    if has("strike") {
        styled = format!("~~{styled}~~");
    }
    if has("em") {
        styled = format!("*{styled}*");
    }
    if has("strong") {
        styled = format!("**{styled}**");
    }
    if let Some(link) = marks.iter().find(|m| m["type"] == "link") {
        let href = link["attrs"]["href"].as_str().unwrap_or_default();
        if !href.is_empty() {
            styled = format!(
                "[{styled}]({})",
                href.replace(')', "%29").replace(' ', "%20")
            );
        }
    }
    format!("{lead}{styled}{trail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(t: &str) -> Value {
        json!({"type": "text", "text": t})
    }

    fn para(content: Vec<Value>) -> Value {
        json!({"type": "paragraph", "content": content})
    }

    #[test]
    fn paragraphs_headings_and_marks() {
        let doc = json!({"type": "doc", "version": 1, "content": [
            {"type": "heading", "attrs": {"level": 2}, "content": [text("Steps")]},
            para(vec![
                text("Run "),
                json!({"type": "text", "text": "cargo test", "marks": [{"type": "code"}]}),
                text(" then see "),
                json!({"type": "text", "text": "the docs ", "marks": [{"type": "strong"},
                    {"type": "link", "attrs": {"href": "https://example.test/a b"}}]}),
                json!({"type": "hardBreak"}),
                json!({"type": "mention", "attrs": {"text": "@Ada"}}),
            ]),
        ]});
        assert_eq!(
            to_markdown(&doc),
            "## Steps\n\nRun `cargo test` then see [**the docs**](https://example.test/a%20b)   \n@Ada"
        );
    }

    #[test]
    fn nested_lists_tasks_and_code() {
        let item = |content: Vec<Value>| json!({"type": "listItem", "content": content});
        let doc = json!({"type": "doc", "content": [
            {"type": "bulletList", "content": [
                item(vec![para(vec![text("one")]),
                    json!({"type": "orderedList", "content": [item(vec![para(vec![text("inner")])])]})]),
                item(vec![para(vec![text("two")])]),
            ]},
            {"type": "taskList", "content": [
                {"type": "taskItem", "attrs": {"state": "DONE"}, "content": [text("shipped")]},
                {"type": "taskItem", "attrs": {"state": "TODO"}, "content": [text("docs")]},
            ]},
            {"type": "codeBlock", "attrs": {"language": "rust"}, "content": [text("fn main() {}")]},
        ]});
        assert_eq!(
            to_markdown(&doc),
            "- one\n  1. inner\n- two\n\n- [x] shipped\n- [ ] docs\n\n```rust\nfn main() {}\n```"
        );
    }

    #[test]
    fn nested_task_lists_and_tricky_code() {
        let task = |state: &str, t: &str| json!({"type": "taskItem", "attrs": {"state": state}, "content": [text(t)]});
        let doc = json!({"type": "doc", "content": [
            {"type": "taskList", "content": [
                task("TODO", "parent"),
                {"type": "taskList", "content": [task("DONE", "child a"), task("TODO", "child b")]},
                task("TODO", "next"),
            ]},
            para(vec![json!({"type": "text", "text": "`", "marks": [{"type": "code"}]}),
                text(" and "),
                json!({"type": "text", "text": "a``b", "marks": [{"type": "code"}]})]),
            {"type": "codeBlock", "content": [text("```\n~~~")]},
        ]});
        assert_eq!(
            to_markdown(&doc),
            "- [ ] parent\n  - [x] child a\n  - [ ] child b\n- [ ] next\n\n`` ` `` and ```a``b```\n\n````\n```\n~~~\n````"
        );
    }

    #[test]
    fn quotes_tables_media_and_unknown_nodes() {
        let cell = |t: &str| json!({"type": "tableCell", "content": [para(vec![text(t)])]});
        let doc = json!({"type": "doc", "content": [
            {"type": "blockquote", "content": [para(vec![text("quoted")])]},
            {"type": "table", "content": [
                {"type": "tableRow", "content": [cell("a"), cell("b|c")]},
                {"type": "tableRow", "content": [cell("1")]},
            ]},
            {"type": "mediaSingle", "content": [{"type": "media", "attrs": {"alt": "shot.png"}}]},
            {"type": "someFutureNode", "content": [para(vec![text("kept")])]},
        ]});
        assert_eq!(
            to_markdown(&doc),
            "> quoted\n\n| a | b\\|c |\n| --- | --- |\n| 1 |  |\n\n📎 shot.png\n\nkept"
        );
    }

    #[test]
    fn server_text_passes_through_and_null_is_empty() {
        assert_eq!(body(&json!("  *wiki* text ")), "*wiki* text");
        assert_eq!(body(&Value::Null), "");
    }
}
