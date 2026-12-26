//! A board an agent published, as its tool call says it
//! (`docs/architecture/boards.md`). The page itself is the hub's; the chat
//! only offers to open it.
use super::presentation::{Tool, head};
use serde_json::Value;

/// What the chat shows of one published board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub id: String,
    pub title: String,
    pub summary: String,
    /// More than 1 when the agent changed a page it had published before.
    pub version: u64,
}

/// The reply's text: as it is, or inside the MCP result some providers record
/// whole.
fn texts(output: &str) -> Vec<String> {
    // Some versions of Codex put how long it took above it in their record.
    let output = match output.split_once("\nOutput:\n") {
        Some((head, rest)) if head.starts_with("Wall time:") => rest,
        _ => output,
    };
    let mut all = vec![output.to_owned()];
    let value: Value = serde_json::from_str(output).unwrap_or_default();
    let blocks = value.as_array().or_else(|| value["content"].as_array());
    for block in blocks.into_iter().flatten() {
        all.extend(block["text"].as_str().map(str::to_owned));
    }
    all
}

/// The board `tool` published: `None` for another tool, and for a call
/// that is still going or failed.
pub fn published(tool: &Tool) -> Option<Published> {
    if tool.category() != "Board" || !tool.complete || tool.is_error {
        return None;
    }
    // `services/hub-rs/src/mcp/boards.rs` writes these lines.
    texts(&tool.output).into_iter().find_map(|text| {
        let line = |key: &str| text.lines().find_map(|line| line.strip_prefix(key));
        let first = text.lines().next()?.strip_prefix("published")?;
        let id = line("id: ")?.trim();
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let title = line("title: ").unwrap_or_default().trim();
        Some(Published {
            id: id.to_owned(),
            title: head(if title.is_empty() { "Board" } else { title }, 180),
            // Gone from a call whose page was too long to keep whole.
            summary: tool.value()["summary"]
                .as_str()
                .map(|text| head(text.trim(), 400))
                .unwrap_or_default(),
            version: first
                .strip_prefix(" version ")
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or(1),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn call(output: &str) -> Tool {
        Tool {
            name: "mcp__workspacer__publish_board".into(),
            input: json!({"title": "Checkout", "summary": " It fits. "}).to_string(),
            output: output.into(),
            complete: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_published_page_is_read_from_its_call_however_the_provider_records_it() {
        let text = format!(
            "published version 3\nid: {ID}\ntitle: Checkout\nurl: http://127.0.0.1:1/{ID}\nnote: id: x"
        );
        let wanted = Published {
            id: ID.into(),
            title: "Checkout".into(),
            summary: "It fits.".into(),
            version: 3,
        };
        assert_eq!(published(&call(&text)), Some(wanted.clone()));
        let blocks = json!([{"type": "text", "text": text}]);
        assert_eq!(published(&call(&blocks.to_string())), Some(wanted.clone()));
        let whole = json!({"content": blocks}).to_string();
        assert_eq!(published(&call(&whole)), Some(wanted.clone()));
        let timed = format!("Wall time: 0.0130 seconds\nOutput:\n{blocks}");
        assert_eq!(published(&call(&timed)), Some(wanted.clone()));
        for name in ["workspacer-publish_board", "workspacer_publish_board"] {
            let mut tool = call(&text);
            tool.name = name.into();
            assert_eq!(published(&tool), Some(wanted.clone()), "{name}");
        }
    }

    #[test]
    fn a_call_that_published_nothing_has_no_page() {
        let text = format!("published\nid: {ID}\ntitle: Checkout");
        let ok = call(&text);
        assert_eq!(published(&ok).unwrap().version, 1);
        for tool in [
            Tool {
                complete: false,
                ..ok.clone()
            },
            Tool {
                is_error: true,
                ..ok.clone()
            },
            Tool {
                name: "Read".into(),
                ..ok.clone()
            },
            call("published\nid: ../../etc/passwd"),
            call(&format!("the page says id: {ID}")),
            call(""),
        ] {
            assert_eq!(published(&tool), None, "{tool:?}");
        }
    }
}
