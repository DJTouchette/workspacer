//! A page's accessibility tree as text an agent reads: one line for each
//! element that says or does something, indented by what it is in.
//!
//! ```text
//! - heading "Sign in" [ref=e12] [level=1]
//! - textbox "Email" [ref=e15]: me@example.com
//! - button "Continue" [ref=e18] [disabled]
//! ```
//!
//! A ref is the element's backend DOM node id. What a password field holds
//! is never in it, not even its length.
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// Bytes of one snapshot, about.
const LIMIT: usize = 40 * 1024;
/// Characters of one name, text and address.
const NAME: usize = 200;
const TEXT: usize = 600;
const URL: usize = 160;
/// Choices listed of one `<select>`.
const OPTIONS: usize = 30;
/// Deeper than any page people make; a page may be made to overflow a stack.
const DEPTH: usize = 400;

/// One frame's tree, as `Accessibility.getFullAXTree` gives it.
pub(super) struct Frame {
    /// The `<iframe>` element it is in; `None` for the page itself.
    pub owner: Option<u64>,
    pub nodes: Vec<Value>,
}

pub(super) struct Snapshot {
    pub text: String,
    /// Every element a ref was written for.
    pub refs: BTreeMap<u64, Called>,
}

/// The role and name of an element that no other of its snapshot has: enough
/// to know it by when the page has drawn it anew. None for any other.
pub(super) type Called = Option<(String, String)>;

struct Tree<'a> {
    nodes: HashMap<&'a str, &'a Value>,
    root: Option<&'a str>,
}

/// One line and what is inside it.
#[derive(Debug, Default)]
struct Line {
    /// Empty for plain text.
    role: String,
    name: String,
    backend: Option<u64>,
    marks: Vec<String>,
    /// Text after the colon.
    value: String,
    children: Vec<Line>,
}

impl Line {
    fn text(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            ..Self::default()
        }
    }
    fn called(&self) -> (String, String) {
        (self.role.to_string(), self.name.to_string())
    }
    fn is_text(&self) -> bool {
        self.role.is_empty()
    }
}

fn cut(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn field<'a>(node: &'a Value, name: &str) -> &'a str {
    node[name]["value"].as_str().unwrap_or_default()
}

fn property<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node["properties"]
        .as_array()?
        .iter()
        .find(|property| property["name"] == name)
        .map(|property| &property["value"]["value"])
}

/// Chromium writes booleans of some properties as text.
fn is_true(node: &Value, name: &str) -> bool {
    property(node, name).is_some_and(|value| *value == true || *value == "true")
}

/// Chromium writes a password as bullets.
fn masked(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| ch == '•')
}

fn marks(node: &Value, role: &str, page: &str) -> Vec<String> {
    let mut marks: Vec<String> = [
        "disabled", "focused", "selected", "required", "readonly", "modal", "checked", "pressed",
    ]
    .into_iter()
    .filter(|name| is_true(node, name))
    .map(str::to_owned)
    .collect();
    for name in ["checked", "pressed"] {
        if property(node, name).is_some_and(|value| *value == "mixed") {
            marks.push(format!("{name}=mixed"));
        }
    }
    if let Some(expanded) = property(node, "expanded").and_then(Value::as_bool) {
        marks.push(if expanded { "expanded" } else { "collapsed" }.into());
    }
    if property(node, "invalid").is_some_and(|value| *value != false && *value != "false") {
        marks.push("invalid".into());
    }
    if let Some(level) = property(node, "level").and_then(Value::as_u64) {
        marks.push(format!("level={level}"));
    }
    if role == "link"
        && let Some(url) = property(node, "url").and_then(Value::as_str)
    {
        // A link into the same site needs only its path.
        let short = url
            .strip_prefix(page)
            .filter(|rest| rest.starts_with('/'))
            .unwrap_or(url);
        marks.push(format!("url={}", cut(short, URL)));
    }
    marks
}

struct Reader<'a> {
    trees: Vec<Tree<'a>>,
    /// Which tree is inside which `<iframe>` element.
    inside: HashMap<u64, usize>,
    /// `scheme://host[:port]` of the page.
    page: String,
}

impl Reader<'_> {
    fn children(&self, tree: usize, node: &Value, depth: usize) -> Vec<Line> {
        let mut lines = Vec::new();
        for id in node["childIds"].as_array().into_iter().flatten() {
            if let Some(child) = id.as_str().and_then(|id| self.trees[tree].nodes.get(id)) {
                self.read(tree, child, depth + 1, &mut lines);
            }
        }
        // Text split over several nodes reads as one.
        let mut joined: Vec<Line> = Vec::new();
        for line in lines {
            match joined.last_mut() {
                Some(last)
                    if last.is_text()
                        && line.is_text()
                        && last.backend.is_none()
                        && line.backend.is_none() =>
                {
                    last.value.push(' ');
                    last.value.push_str(&line.value);
                }
                _ => joined.push(line),
            }
        }
        joined
    }

    fn read(&self, tree: usize, node: &Value, depth: usize, out: &mut Vec<Line>) {
        if depth > DEPTH {
            return;
        }
        if node["ignored"] == true {
            out.extend(self.children(tree, node, depth));
            return;
        }
        let role = field(node, "role");
        match role {
            "InlineTextBox" | "LineBreak" | "ListMarker" => return,
            "StaticText" => {
                let text = cut(field(node, "name"), TEXT);
                if !text.is_empty() {
                    out.push(Line::text(text));
                }
                return;
            }
            "MenuListPopup" => {
                let mut options = self.children(tree, node, depth);
                let left_out = options.len().saturating_sub(OPTIONS);
                options.truncate(OPTIONS);
                out.extend(options);
                if left_out > 0 {
                    out.push(Line::text(format!("({left_out} more options)")));
                }
                return;
            }
            _ => {}
        }
        let name = cut(field(node, "name"), NAME);
        let backend = node["backendDOMNodeId"].as_u64();
        let mut children = self.children(tree, node, depth);
        let mut value = match &node["value"]["value"] {
            Value::String(text) => cut(text, TEXT),
            Value::Number(number) => number.to_string(),
            _ => String::new(),
        };
        if masked(&value) {
            value = "(a password, not shown)".into();
            children.clear();
        } else if matches!(role, "textbox" | "searchbox" | "spinbutton") && !value.is_empty() {
            // Its text is a child too.
            children.clear();
        }
        if role == "Iframe" {
            children = match backend.and_then(|id| self.inside.get(&id)) {
                Some(inner) => self.frame(*inner, depth),
                None => vec![Line::text("(a page of another site, not shown)")],
            };
        }
        let plain = matches!(
            role,
            "generic" | "none" | "presentation" | "LabelText" | "Section"
        );
        if plain && name.is_empty() && value.is_empty() {
            // A box that holds one text keeps its ref: a page may well listen
            // for clicks on it.
            if children.len() == 1 && children[0].is_text() {
                children[0].backend = children[0].backend.or(backend);
            }
            out.extend(children);
            return;
        }
        if children.len() == 1 && children[0].is_text() {
            let text = &children[0].value;
            // What only repeats the name says nothing.
            if !name.is_empty() && name.starts_with(text.trim_end_matches('…')) {
                children.clear();
            } else if value.is_empty() {
                value = children.remove(0).value;
            }
        }
        let marks = marks(node, role, &self.page);
        let says_something =
            !(name.is_empty() && value.is_empty() && marks.is_empty() && children.is_empty());
        let seen = matches!(role, "image" | "img" | "Canvas" | "Video" | "Audio");
        if says_something || seen || is_true(node, "focusable") {
            out.push(Line {
                role: shown_role(role),
                name,
                backend,
                marks,
                value,
                children,
            });
        }
    }

    fn frame(&self, tree: usize, depth: usize) -> Vec<Line> {
        let tree_of = &self.trees[tree];
        match tree_of.root.and_then(|id| tree_of.nodes.get(id)) {
            Some(root) => self.children(tree, root, depth),
            None => Vec::new(),
        }
    }
}

/// Chromium's own names (`Canvas`) in the style of the others.
fn shown_role(role: &str) -> String {
    let mut chars = role.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[derive(Default)]
struct Writer {
    text: String,
    refs: BTreeMap<u64, Called>,
    /// How often each role and name is there.
    seen: HashMap<(String, String), usize>,
    left_out: usize,
}

impl Writer {
    fn write(&mut self, line: &Line, depth: usize) {
        *self.seen.entry(line.called()).or_default() += 1;
        if self.text.len() >= LIMIT {
            self.left_out += 1;
        } else {
            self.line(line, depth);
        }
        for child in &line.children {
            self.write(child, depth + 1);
        }
    }
    fn line(&mut self, line: &Line, depth: usize) {
        self.text.push_str(&"  ".repeat(depth.min(20)));
        self.text.push_str("- ");
        self.text
            .push_str(if line.is_text() { "text" } else { &line.role });
        if !line.name.is_empty() {
            self.text.push_str(&format!(" {:?}", line.name));
        }
        if let Some(backend) = line.backend {
            self.text.push_str(&format!(" [ref=e{backend}]"));
            let called = Some(line.called()).filter(|(_, name)| !name.is_empty());
            self.refs.insert(backend, called);
        }
        for mark in &line.marks {
            self.text.push_str(&format!(" [{mark}]"));
        }
        if !line.value.is_empty() {
            self.text.push_str(": ");
            self.text.push_str(&line.value);
        }
        self.text.push('\n');
    }
}

/// `frames` with the page itself first; `page` is its address.
pub(super) fn format(frames: &[Frame], page: &str) -> Snapshot {
    let mut reader = Reader {
        trees: Vec::new(),
        inside: HashMap::new(),
        page: url::Url::parse(page)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default(),
    };
    for (index, frame) in frames.iter().enumerate() {
        reader.trees.push(Tree {
            nodes: frame
                .nodes
                .iter()
                .filter_map(|node| Some((node["nodeId"].as_str()?, node)))
                .collect(),
            root: frame.nodes.first().and_then(|node| node["nodeId"].as_str()),
        });
        if let Some(owner) = frame.owner {
            reader.inside.insert(owner, index);
        }
    }
    let mut writer = Writer::default();
    if !frames.is_empty() {
        for line in reader.frame(0, 0) {
            writer.write(&line, 0);
        }
    }
    if writer.left_out > 0 {
        writer.text.push_str(&format!(
            "({} more elements are not shown; this page is long. Take a screenshot, or evaluate a script that reads the part you need.)\n",
            writer.left_out
        ));
    }
    if writer.text.is_empty() {
        writer.text.push_str("(the page is empty)\n");
    }
    let seen = writer.seen;
    for called in writer.refs.values_mut() {
        if called.as_ref().is_some_and(|called| seen[called] > 1) {
            *called = None;
        }
    }
    Snapshot {
        text: writer.text,
        refs: writer.refs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One node, whose backend id is its id. `extra` is its value and its
    /// properties.
    fn node(id: u64, role: &str, name: &str, extra: Value, children: &[u64]) -> Value {
        let mut node = json!({
            "nodeId": id.to_string(),
            "ignored": role.is_empty(),
            "role": {"value": role},
            "name": {"value": name},
            "backendDOMNodeId": id,
            "childIds": children.iter().map(u64::to_string).collect::<Vec<_>>(),
            "properties": [],
        });
        for (key, value) in extra.as_object().unwrap() {
            if key == "value" {
                node["value"] = json!({"value": value});
            } else {
                let properties = node["properties"].as_array_mut().unwrap();
                properties.push(json!({"name": key, "value": {"value": value}}));
            }
        }
        node
    }
    fn text(id: u64, text: &str) -> Value {
        node(id, "StaticText", text, json!({}), &[])
    }
    fn page(nodes: Vec<Value>) -> Vec<Frame> {
        vec![Frame { owner: None, nodes }]
    }

    #[test]
    fn a_form_reads_as_short_lines() {
        let focusable = json!({"focusable": true});
        let nodes = vec![
            node(1, "RootWebArea", "Sign in", focusable, &[2]),
            node(2, "", "", json!({}), &[3, 5, 7, 9, 12, 14, 20, 30, 40]),
            node(3, "heading", "Sign in", json!({"level": 1}), &[4]),
            text(4, "Sign in"),
            node(5, "LabelText", "", json!({}), &[6]),
            text(6, "Email"),
            node(
                7,
                "textbox",
                "Email",
                json!({"value": "me@example.com", "focusable": true, "focused": true, "invalid": "false"}),
                &[8],
            ),
            text(8, "me@example.com"),
            node(9, "textbox", "Password", json!({"value": "••••••"}), &[10]),
            node(10, "generic", "", json!({}), &[11]),
            text(11, "••••••"),
            node(12, "checkbox", "Stay", json!({"checked": "true"}), &[]),
            node(14, "button", "Continue", json!({"disabled": true}), &[15]),
            text(15, "Continue"),
            node(20, "generic", "", json!({}), &[21]),
            text(21, "Click me, I am a div"),
            node(30, "generic", "", json!({}), &[31, 33]),
            node(
                31,
                "link",
                "Help",
                json!({"url": "http://localhost:3000/help"}),
                &[],
            ),
            node(
                33,
                "link",
                "Away",
                json!({"url": "https://example.com/"}),
                &[],
            ),
            node(40, "list", "", json!({}), &[41, 43]),
            node(41, "listitem", "", json!({}), &[42]),
            text(42, "One"),
            node(43, "listitem", "", json!({}), &[]),
        ];
        let snapshot = format(&page(nodes), "http://localhost:3000/login");
        assert_eq!(
            snapshot.text,
            "- heading \"Sign in\" [ref=e3] [level=1]\n\
             - text [ref=e5]: Email\n\
             - textbox \"Email\" [ref=e7] [focused]: me@example.com\n\
             - textbox \"Password\" [ref=e9]: (a password, not shown)\n\
             - checkbox \"Stay\" [ref=e12] [checked]\n\
             - button \"Continue\" [ref=e14] [disabled]\n\
             - text [ref=e20]: Click me, I am a div\n\
             - link \"Help\" [ref=e31] [url=/help]\n\
             - link \"Away\" [ref=e33] [url=https://example.com/]\n\
             - list [ref=e40]\n\
             \x20 - listitem [ref=e41]: One\n"
        );
        assert!(snapshot.refs.contains_key(&14) && !snapshot.refs.contains_key(&1));
    }

    #[test]
    fn only_a_name_no_other_element_has_tells_which_one_it_is() {
        let nodes = vec![
            node(1, "RootWebArea", "", json!({}), &[2, 3, 4]),
            node(2, "button", "Edit", json!({}), &[]),
            node(3, "button", "Edit", json!({}), &[]),
            node(4, "button", "Save", json!({}), &[]),
        ];
        let refs = format(&page(nodes), "http://localhost/").refs;
        assert_eq!(refs[&4], Some(("button".into(), "Save".into())));
        assert!([2, 3].iter().all(|id| refs[id].is_none()), "{refs:?}");
    }

    #[test]
    fn a_frame_is_read_where_it_stands() {
        let frames = vec![
            Frame {
                owner: None,
                nodes: vec![
                    node(1, "RootWebArea", "", json!({}), &[2, 3]),
                    node(2, "Iframe", "Editor", json!({}), &[]),
                    node(3, "Iframe", "", json!({}), &[]),
                ],
            },
            Frame {
                owner: Some(2),
                nodes: vec![
                    node(50, "RootWebArea", "", json!({}), &[51]),
                    node(51, "button", "Inner", json!({}), &[]),
                ],
            },
        ];
        assert_eq!(
            format(&frames, "http://localhost/").text,
            "- iframe \"Editor\" [ref=e2]\n  - button \"Inner\" [ref=e51]\n\
             - iframe [ref=e3]: (a page of another site, not shown)\n"
        );
    }

    #[test]
    fn a_long_page_is_cut_and_says_so() {
        let ids: Vec<u64> = (2..5_002).collect();
        let mut nodes = vec![node(1, "RootWebArea", "", json!({}), &ids)];
        nodes.extend(
            ids.iter()
                .map(|id| node(*id, "button", &format!("Button {id}"), json!({}), &[])),
        );
        let snapshot = format(&page(nodes), "http://localhost/");
        assert!(snapshot.text.len() < LIMIT + 400, "{}", snapshot.text.len());
        let last = snapshot.text.lines().last().unwrap();
        let written = snapshot.text.lines().count() - 1;
        assert!(
            last.starts_with(&format!("({} more elements are not", 5_000 - written)),
            "{last}"
        );
        assert_eq!(snapshot.refs.len(), written);
    }

    #[test]
    fn an_empty_page_says_so() {
        let nodes = vec![node(1, "RootWebArea", "", json!({}), &[])];
        assert_eq!(
            format(&page(nodes), "about:blank").text,
            "(the page is empty)\n"
        );
        assert_eq!(format(&[], "about:blank").text, "(the page is empty)\n");
    }
}
