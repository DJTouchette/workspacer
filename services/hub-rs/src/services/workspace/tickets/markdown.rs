//! Markdown, as the user types it, in the formats Jira stores: ADF for Jira
//! Cloud ([`to_adf`], the reverse of `adf`) and wiki text for Server and
//! Data Center ([`to_wiki`]).
//!
//! Headings, lists, code, links, quotes, rules, bold, italic, strikethrough
//! and inline code convert. Anything else (a table, HTML, an image, or a
//! block Jira does not take where it stands) keeps its source text: nothing
//! typed is ever dropped.
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag};
use serde_json::{Value, json};
use std::{collections::BTreeSet, ops::Range, sync::LazyLock};

static WEB_ADDRESS: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"https?://[^\s<>"]+"#).unwrap());

/// Where a block stands: Jira's schema refuses headings, rules and quotes
/// inside a quote or a list item.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Document,
    Nested,
}

struct Reader<'a> {
    source: &'a str,
    events: std::iter::Peekable<std::vec::IntoIter<(Event<'a>, Range<usize>)>>,
    /// Labels of the reference definitions some link used.
    used: BTreeSet<String>,
}

pub(crate) fn to_adf(markdown: &str) -> Value {
    let source = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let parser = Parser::new_ext(&source, Options::ENABLE_STRIKETHROUGH);
    let definitions: Vec<(String, Range<usize>)> = parser
        .reference_definitions()
        .iter()
        .map(|(label, definition)| (label.to_lowercase(), definition.span.clone()))
        .collect();
    let events: Vec<_> = parser.into_offset_iter().collect();
    let mut reader = Reader {
        source: &source,
        events: events.into_iter().peekable(),
        used: BTreeSet::new(),
    };
    // Each top-level block with where it stood, so text no block covers (an
    // unused reference definition) can be put back.
    let mut placed: Vec<(Range<usize>, Vec<Value>)> = Vec::new();
    while let Some((_, range)) = reader.events.peek() {
        let range = range.clone();
        let mut out = Vec::new();
        reader.block(Place::Document, &mut out);
        placed.push((range, out));
    }
    let used: Vec<Range<usize>> = definitions
        .into_iter()
        .filter(|(label, _)| reader.used.contains(label))
        .map(|(_, span)| span)
        .collect();
    let uncovered = |range: Range<usize>| -> Option<Value> {
        let mut text = String::new();
        let mut from = range.start;
        for span in used
            .iter()
            .filter(|s| s.start >= range.start && s.end <= range.end)
        {
            text.push_str(&source[from.min(span.start)..span.start]);
            from = span.end;
        }
        text.push_str(&source[from.min(range.end)..range.end]);
        (!text.trim().is_empty()).then(|| literal(&text))
    };
    let mut content = Vec::new();
    let mut end = 0;
    for (range, blocks) in placed {
        if range.start > end {
            content.extend(uncovered(end..range.start));
        }
        end = end.max(range.end);
        content.extend(blocks);
    }
    content.extend(uncovered(end..source.len()));
    json!({"type": "doc", "version": 1, "content": content})
}

/// Source text as it was typed: a paragraph with its line breaks.
fn literal(text: &str) -> Value {
    let mut content = Vec::new();
    for (ix, line) in text.trim_matches('\n').split('\n').enumerate() {
        if ix > 0 {
            content.push(json!({"type": "hardBreak"}));
        }
        push_text(&mut content, line.trim_end(), &[]);
    }
    paragraph(content)
}

fn paragraph(content: Vec<Value>) -> Value {
    json!({"type": "paragraph", "content": linked(content)})
}

/// Add text, joining it to the node before when the marks are the same.
fn push_text(out: &mut Vec<Value>, text: &str, marks: &[Value]) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last["type"] == "text"
        && last["marks"].as_array().map_or(&[][..], Vec::as_slice) == marks
        && let Some(was) = last["text"].as_str()
    {
        last["text"] = json!(format!("{was}{text}"));
        return;
    }
    let mut node = json!({"type": "text", "text": text});
    if !marks.is_empty() {
        node["marks"] = json!(marks);
    }
    out.push(node);
}

fn has_mark(node: &Value, kind: &str) -> bool {
    node["marks"]
        .as_array()
        .is_some_and(|marks| marks.iter().any(|m| m["type"] == kind))
}

/// Bare web addresses become links, as the app shows them.
fn linked(nodes: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let text = node["text"].as_str().unwrap_or_default().to_owned();
        if text.is_empty() || has_mark(&node, "link") || has_mark(&node, "code") {
            out.push(node);
            continue;
        }
        let marks = node["marks"].as_array().cloned().unwrap_or_default();
        let mut from = 0;
        for found in WEB_ADDRESS.find_iter(&text) {
            // Punctuation after an address belongs to the sentence.
            let address = found
                .as_str()
                .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '\'', '*', '_']);
            push_text(&mut out, &text[from..found.start()], &marks);
            let mut marks = marks.clone();
            marks.push(json!({"type": "link", "attrs": {"href": address}}));
            push_text(&mut out, address, &marks);
            from = found.start() + address.len();
        }
        push_text(&mut out, &text[from..], &marks);
    }
    out
}

/// A link Jira can open; a relative path or another scheme stays as typed.
fn href(kind: LinkType, target: &str) -> Option<String> {
    if kind == LinkType::Email && !target.starts_with("mailto:") {
        return Some(format!("mailto:{target}"));
    }
    let lower = target.to_ascii_lowercase();
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
        .then(|| target.to_owned())
}

fn is_inline(event: &Event) -> bool {
    match event {
        Event::Start(tag) => matches!(
            tag,
            Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. }
        ),
        Event::Text(_)
        | Event::Code(_)
        | Event::InlineHtml(_)
        | Event::SoftBreak
        | Event::HardBreak => true,
        _ => false,
    }
}

impl<'a> Reader<'a> {
    /// The rest of the element whose start was just read.
    fn skip(&mut self) {
        let mut depth = 1;
        for (event, _) in self.events.by_ref() {
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return;
            }
        }
    }

    fn keep_source(&mut self, range: Range<usize>, out: &mut Vec<Value>) {
        self.skip();
        out.push(literal(&self.source[range]));
    }

    /// Blocks up to the end of the element they are in.
    fn blocks(&mut self, out: &mut Vec<Value>) {
        while let Some((event, _)) = self.events.peek() {
            if matches!(event, Event::End(_)) {
                self.events.next();
                return;
            }
            self.block(Place::Nested, out);
        }
    }

    fn block(&mut self, place: Place, out: &mut Vec<Value>) {
        if self.events.peek().is_some_and(|(e, _)| is_inline(e)) {
            // A tight list item holds its text directly.
            let mut content = Vec::new();
            while self.events.peek().is_some_and(|(e, _)| is_inline(e)) {
                self.inline(&mut Vec::new(), &mut content);
            }
            out.push(paragraph(content));
            return;
        }
        let Some((event, range)) = self.events.next() else {
            return;
        };
        match event {
            Event::Start(Tag::Paragraph) => {
                let content = self.inlines(&mut Vec::new());
                out.push(paragraph(content));
            }
            Event::Start(Tag::Heading { level, .. }) if place == Place::Document => {
                let content = linked(self.inlines(&mut Vec::new()));
                out.push(json!({"type": "heading", "attrs": {"level": level as u8},
                    "content": content}));
            }
            Event::Start(Tag::BlockQuote(_)) if place == Place::Document => {
                let mut content = Vec::new();
                self.blocks(&mut content);
                if content.is_empty() {
                    content.push(paragraph(Vec::new()));
                }
                out.push(json!({"type": "blockquote", "content": content}));
            }
            Event::Start(Tag::CodeBlock(kind)) => out.push(self.code(kind)),
            Event::Start(Tag::List(start)) => {
                let mut items = Vec::new();
                while let Some((Event::Start(Tag::Item), _)) = self.events.peek() {
                    self.events.next();
                    let mut content = Vec::new();
                    self.blocks(&mut content);
                    // An item starts with text or code, never with a list.
                    if !matches!(
                        content.first().and_then(|n| n["type"].as_str()),
                        Some("paragraph" | "codeBlock")
                    ) {
                        content.insert(0, paragraph(Vec::new()));
                    }
                    items.push(json!({"type": "listItem", "content": content}));
                }
                // The list's own end.
                self.events.next();
                out.push(match start {
                    Some(order) => json!({"type": "orderedList", "attrs": {"order": order},
                        "content": items}),
                    None => json!({"type": "bulletList", "content": items}),
                });
            }
            Event::Rule if place == Place::Document => out.push(json!({"type": "rule"})),
            Event::Start(_) => self.keep_source(range, out),
            Event::End(_) => {}
            _ => out.push(literal(&self.source[range])),
        }
    }

    fn code(&mut self, kind: CodeBlockKind) -> Value {
        let mut text = String::new();
        for (event, _) in self.events.by_ref() {
            match event {
                Event::Text(part) => text.push_str(&part),
                Event::End(_) => break,
                _ => {}
            }
        }
        let text = text.strip_suffix('\n').unwrap_or(&text);
        let mut node = json!({"type": "codeBlock"});
        if let CodeBlockKind::Fenced(language) = kind
            && !language.trim().is_empty()
        {
            node["attrs"] = json!({"language": language.trim()});
        }
        // No marks, and no empty text node: Jira refuses both.
        node["content"] = if text.is_empty() {
            json!([])
        } else {
            json!([{"type": "text", "text": text}])
        };
        node
    }

    /// Inline content up to the end of the element it is in.
    fn inlines(&mut self, marks: &mut Vec<Value>) -> Vec<Value> {
        let mut out = Vec::new();
        self.inlines_into(marks, &mut out);
        out
    }

    fn inlines_into(&mut self, marks: &mut Vec<Value>, out: &mut Vec<Value>) {
        while let Some((event, _)) = self.events.peek() {
            if matches!(event, Event::End(_)) {
                self.events.next();
                return;
            }
            self.inline(marks, out);
        }
    }

    fn marked(&mut self, mark: Value, marks: &mut Vec<Value>, out: &mut Vec<Value>) {
        // `***x***` nests; a mark may appear once.
        let new = !marks.iter().any(|m| m["type"] == mark["type"]);
        if new {
            marks.push(mark);
        }
        self.inlines_into(marks, out);
        if new {
            marks.pop();
        }
    }

    fn inline(&mut self, marks: &mut Vec<Value>, out: &mut Vec<Value>) {
        let Some((event, range)) = self.events.next() else {
            return;
        };
        match event {
            Event::Text(text) => push_text(out, &text, marks),
            Event::Code(text) => {
                // Jira allows only a link on inline code.
                let mut code: Vec<Value> = marks
                    .iter()
                    .filter(|m| m["type"] == "link")
                    .cloned()
                    .collect();
                code.push(json!({"type": "code"}));
                push_text(out, &text, &code);
            }
            // A line typed on its own stays on its own.
            Event::SoftBreak | Event::HardBreak => out.push(json!({"type": "hardBreak"})),
            Event::Start(Tag::Strong) => self.marked(json!({"type": "strong"}), marks, out),
            Event::Start(Tag::Emphasis) => self.marked(json!({"type": "em"}), marks, out),
            Event::Start(Tag::Strikethrough) => self.marked(json!({"type": "strike"}), marks, out),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let Some(href) = href(link_type, &dest_url) else {
                    self.skip();
                    push_text(out, &self.source[range], marks);
                    return;
                };
                self.used.insert(id.to_lowercase());
                let mut attrs = json!({"href": href});
                if !title.is_empty() {
                    attrs["title"] = json!(title.as_ref());
                }
                let before = out.len();
                self.marked(json!({"type": "link", "attrs": attrs}), marks, out);
                if out.len() == before && !matches!(out.last(), Some(n) if has_mark(n, "link")) {
                    // `[](https://…)`: a link with no text.
                    push_text(out, &self.source[range], marks);
                }
            }
            Event::Start(_) => {
                self.skip();
                push_text(out, &self.source[range], marks);
            }
            _ => push_text(out, &self.source[range], marks),
        }
    }
}

// ---- wiki text -----------------------------------------------------------

/// Languages Jira's `{code}` macro has always known; another name can make
/// it print an error in place of the code.
const WIKI_LANGUAGES: &[&str] = &[
    "bash",
    "c",
    "cpp",
    "css",
    "go",
    "html",
    "java",
    "javascript",
    "json",
    "perl",
    "php",
    "python",
    "ruby",
    "sql",
    "xml",
    "yaml",
];

fn nodes(node: &Value) -> &[Value] {
    node["content"].as_array().map_or(&[][..], Vec::as_slice)
}

/// A document [`to_adf`] made, as Jira wiki text.
pub(crate) fn to_wiki(doc: &Value) -> String {
    let blocks: Vec<String> = nodes(doc).iter().map(|b| wiki_block(b, "")).collect();
    blocks.join("\n\n")
}

/// `markers`: the list markers this block is under (`**`, `#*`).
fn wiki_block(node: &Value, markers: &str) -> String {
    match node["type"].as_str().unwrap_or_default() {
        "heading" => format!("h{}. {}", node["attrs"]["level"], wiki_inline(nodes(node))),
        "rule" => "----".into(),
        "codeBlock" => {
            let text = nodes(node)
                .iter()
                .filter_map(|n| n["text"].as_str())
                .collect::<String>();
            let language = node["attrs"]["language"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if WIKI_LANGUAGES.contains(&language.as_str()) {
                format!("{{code:{language}}}\n{text}\n{{code}}")
            } else {
                format!("{{noformat}}\n{text}\n{{noformat}}")
            }
        }
        "blockquote" => {
            let inner: Vec<String> = nodes(node).iter().map(|b| wiki_block(b, "")).collect();
            format!("{{quote}}\n{}\n{{quote}}", inner.join("\n\n"))
        }
        kind @ ("bulletList" | "orderedList") => {
            let marker = if kind == "bulletList" { '*' } else { '#' };
            let markers = format!("{markers}{marker}");
            nodes(node)
                .iter()
                .map(|item| {
                    let parts: Vec<String> = nodes(item)
                        .iter()
                        .map(|block| wiki_block(block, &markers))
                        .collect();
                    // A line right under an item belongs to it.
                    format!("{markers} {}", parts.join("\n"))
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => wiki_inline(nodes(node)),
    }
}

fn wiki_inline(content: &[Value]) -> String {
    let mut out = String::new();
    for node in content {
        if node["type"] == "hardBreak" {
            out.push('\n');
            continue;
        }
        let text = node["text"].as_str().unwrap_or_default();
        let href = node["marks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["type"] == "link")
            .and_then(|m| m["attrs"]["href"].as_str());
        if href == Some(text) {
            // Jira links a bare address by itself.
            out.push_str(text);
            continue;
        }
        // Markers go around the words, not the spaces beside them.
        let core = text.trim();
        let start = text.len() - text.trim_start().len();
        let at_line_start = out.is_empty() || out.ends_with('\n');
        let mut marked = wiki_escape(core, at_line_start && start == 0 && href.is_none());
        if core.is_empty() {
            out.push_str(text);
            continue;
        }
        if has_mark(node, "code") {
            marked = format!("{{{{{marked}}}}}");
        }
        for (mark, sign) in [("strike", '-'), ("em", '_'), ("strong", '*')] {
            if has_mark(node, mark) {
                marked = format!("{sign}{marked}{sign}");
            }
        }
        if let Some(href) = href {
            marked = format!("[{}|{href}]", marked.replace('|', "\\|"));
        }
        out.push_str(&text[..start]);
        out.push_str(&marked);
        out.push_str(&text[start + core.len()..]);
    }
    out
}

/// Text Jira would otherwise read as markup, escaped where it would.
fn wiki_escape(text: &str, at_line_start: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (ix, &c) in chars.iter().enumerate() {
        let previous = ix.checked_sub(1).map(|i| chars[i]);
        let next = chars.get(ix + 1).copied();
        let opens = previous.is_none_or(|p| !p.is_alphanumeric())
            && next.is_some_and(|n| !n.is_whitespace())
            && chars[ix + 1..].contains(&c);
        let list_marker =
            ix == 0 && at_line_start && next == Some(' ') && matches!(c, '*' | '#' | '-');
        match c {
            // A backslash before another or before markup is an escape.
            '\\' if next.is_some_and(|n| n.is_ascii_punctuation()) => out.push_str("&#92;"),
            '{' | '[' => {
                out.push('\\');
                out.push(c);
            }
            '*' | '_' | '-' | '+' | '^' | '~' | '!' | '?' if opens => {
                out.push('\\');
                out.push(c);
            }
            _ if list_marker => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::workspace::tickets::adf::to_markdown;

    fn text_of(node: &Value) -> String {
        match node["type"].as_str() {
            Some("text") => node["text"].as_str().unwrap().to_owned(),
            Some("hardBreak") => "\n".into(),
            _ => nodes(node).iter().map(text_of).collect::<Vec<_>>().join(""),
        }
    }

    /// The rules of Jira's schema this converter has to keep.
    fn check(node: &Value, parent: &str) {
        let kind = node["type"].as_str().unwrap();
        let allowed: &[&str] = match parent {
            "" => &["doc"],
            "doc" => &[
                "paragraph",
                "heading",
                "bulletList",
                "orderedList",
                "blockquote",
                "codeBlock",
                "rule",
            ],
            "blockquote" | "listItem" => &["paragraph", "bulletList", "orderedList", "codeBlock"],
            "bulletList" | "orderedList" => &["listItem"],
            "paragraph" | "heading" => &["text", "hardBreak"],
            "codeBlock" => &["text"],
            other => panic!("{other} has children"),
        };
        assert!(allowed.contains(&kind), "{kind} in {parent}");
        if kind == "text" {
            assert!(!node["text"].as_str().unwrap().is_empty());
            let marks = node["marks"].as_array().cloned().unwrap_or_default();
            assert!(parent != "codeBlock" || marks.is_empty());
            if has_mark(node, "code") {
                assert!(
                    marks
                        .iter()
                        .all(|m| m["type"] == "code" || m["type"] == "link")
                );
            }
        }
        if kind == "listItem" {
            assert!(matches!(
                nodes(node)[0]["type"].as_str(),
                Some("paragraph" | "codeBlock")
            ));
        }
        if matches!(
            kind,
            "bulletList" | "orderedList" | "blockquote" | "listItem"
        ) {
            assert!(!nodes(node).is_empty(), "{kind} is empty");
        }
        for child in nodes(node) {
            check(child, kind);
        }
    }

    #[test]
    fn supported_markdown_survives_a_round_trip() {
        let markdown = "# Title\n\nSome **bold**, *italic*, ~~old~~ and `code`.\n\n- one\n- two\n  1. deep\n  2. deeper\n\n3. three\n4. four\n\n> quoted **text**\n>\n> - and a list\n\n```rust\nfn main() {}\n```\n\n[docs](https://acme.test/a)\n\n---\n\nlast";
        let doc = to_adf(markdown);
        check(&doc, "");
        assert_eq!(to_markdown(&doc), markdown);
    }

    #[test]
    fn documents_have_jiras_shape() {
        let doc = to_adf("Hi ***you***\nsee https://acme.test/x, ok?\n\n```\na\n```");
        assert_eq!(
            doc,
            json!({"type": "doc", "version": 1, "content": [
                {"type": "paragraph", "content": [
                    {"type": "text", "text": "Hi "},
                    {"type": "text", "text": "you", "marks": [{"type": "em"}, {"type": "strong"}]},
                    {"type": "hardBreak"},
                    {"type": "text", "text": "see "},
                    {"type": "text", "text": "https://acme.test/x",
                     "marks": [{"type": "link", "attrs": {"href": "https://acme.test/x"}}]},
                    {"type": "text", "text": ", ok?"},
                ]},
                {"type": "codeBlock", "content": [{"type": "text", "text": "a"}]},
            ]})
        );
    }

    #[test]
    fn what_jira_does_not_take_stays_as_typed() {
        for source in [
            "| a | b |\n| - | - |\n| 1 | 2 |",
            "<details>\n<summary>S</summary>\n\nbody\n\n</details>",
            "text with <b>html</b> and ![shot](img/a.png)",
            "> # quoted heading\n>\n> > nested quote",
            "- # heading in a list\n- > quote in a list\n- - list first\n- ---",
            "[relative](docs/a.md) and [bad](javascript:alert(1))",
            "[unused]: https://acme.test/unused\n\nand text",
            "text\n\n[unused]: https://acme.test/unused \"With a title\"",
            "- [ ] todo\n- [x] done",
            "a footnote[^1]\n\n[^1]: the note",
            "[]() []( https://acme.test ) ** not bold ** _ no _",
            "{panel}wiki{panel} \\*escaped\\* &amp; &lt;",
            "```unclosed\ncode",
            "-\n-\n\n>\n",
            "Setext\n===\n\n    indented code\n\n1986\\. year",
        ] {
            let doc = to_adf(source);
            check(&doc, "");
            let text = text_of(&doc);
            for word in source
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty() && !["amp", "lt"].contains(w))
            {
                let language = doc
                    .to_string()
                    .contains(&format!("\"language\":\"{word}\""));
                let address = doc.to_string().contains(word);
                assert!(
                    text.contains(word) || language || address,
                    "{word:?} of {source:?} in {text:?}"
                );
            }
        }
        // Code marks and references, with their definitions used up.
        let doc = to_adf("see [the docs][d]\n\n[d]: https://acme.test/d");
        assert_eq!(text_of(&doc), "see the docs");
        assert_eq!(to_adf("")["content"], json!([]));
        assert_eq!(
            text_of(&to_adf("| a | b |\n| - | - |")),
            "| a | b |\n| - | - |"
        );
    }

    #[test]
    fn wiki_text_for_jira_server() {
        let wiki = |markdown: &str| to_wiki(&to_adf(markdown));
        assert_eq!(
            wiki(
                "# T\n\n**b** *i* `c{x}` [docs](https://a.test/b)\n\n- one\n  - two\n1. n\n\n> q\n\n```python\nx = {1}\n```\n\n```zig\ny\n```"
            ),
            "h1. T\n\n*b* _i_ {{c\\{x}}} [docs|https://a.test/b]\n\n* one\n** two\n\n# n\n\n{quote}\nq\n{quote}\n\n{code:python}\nx = {1}\n{code}\n\n{noformat}\ny\n{noformat}"
        );
        // Text that only looks like wiki markup stays text; ordinary names
        // are not littered with escapes.
        assert_eq!(
            wiki("a_snake_case-name [x] {code}"),
            "a_snake_case-name \\[x] \\{code}"
        );
        assert_eq!(wiki("\\*not bold\\*"), "\\*not bold*");
        assert_eq!(
            wiki("C:\\temp and \\\\\\\\host"),
            "C:\\temp and &#92;\\host"
        );
        assert_eq!(wiki("https://a.test/x_y_z"), "https://a.test/x_y_z");
        assert_eq!(wiki("one\ntwo"), "one\ntwo");
    }
}
