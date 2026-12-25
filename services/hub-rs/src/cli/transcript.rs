//! A session's conversation as lines of text for a terminal or a pipe.
use serde_json::Value;

/// Text an agent (or the web page it read) wrote, safe to print: without the
/// control characters that move the cursor, set the title or fake a prompt.
pub(super) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}
/// [`clean`], on one line of at most `width` characters.
pub(super) fn line(text: &str, width: usize) -> String {
    let words = clean(text).split_whitespace().collect::<Vec<_>>().join(" ");
    if words.chars().count() <= width {
        return words;
    }
    let mut cut: String = words.chars().take(width.saturating_sub(1)).collect();
    cut.push('…');
    cut
}
/// What a tool call is about: its command, file or query.
pub(super) fn tool(name: &str, input: &Value) -> String {
    const TELLING: &[&str] = &[
        "command",
        "file_path",
        "path",
        "pattern",
        "query",
        "url",
        "description",
        "prompt",
        "plan",
    ];
    let detail = TELLING
        .iter()
        .find_map(|key| input[*key].as_str().filter(|text| !text.is_empty()));
    match detail {
        Some(detail) => format!("{}: {}", line(name, 60), line(detail, 160)),
        None => line(name, 60),
    }
}
/// The error the engine put in the transcript, if `item` is one: the only
/// assistant text the engine gives no message id.
pub(super) fn error(item: &Value) -> Option<&str> {
    (item["kind"] == "assistant_text"
        && item["message_id"].is_null()
        && item["notice"] != true
        && item["questions"].is_null())
    .then(|| item["text"].as_str())
    .flatten()
}

/// Prints items as they come, continuing a reply that is still being written.
#[derive(Default)]
pub(super) struct Printer {
    /// Whether tool output is shown too.
    full: bool,
    /// The reply last printed, by message id, and how much of it.
    open: Option<(String, String)>,
    started: bool,
}
impl Printer {
    pub fn new(full: bool) -> Self {
        Self {
            full,
            ..Default::default()
        }
    }
    fn block(&mut self, out: &mut String, text: &str) {
        if self.started {
            // A reply is left without its newline, in case it continues.
            out.push_str(if self.open.take().is_some() {
                "\n\n"
            } else {
                "\n"
            });
        }
        self.started = true;
        out.push_str(text);
    }
    /// The text to print for `items`, the ones changed since the last call.
    pub fn print(&mut self, items: &[Value]) -> String {
        let mut out = String::new();
        for item in items {
            self.item(&mut out, item);
        }
        out
    }
    fn item(&mut self, out: &mut String, item: &Value) {
        let text = |key: &str| item[key].as_str().unwrap_or("");
        match text("kind") {
            "assistant_text" => {
                let words = clean(text("text"));
                let words = words.trim_end();
                if words.is_empty() {
                    return;
                }
                if item["notice"] == true {
                    self.block(out, &format!("[notice] {words}\n"));
                    return;
                }
                let id = text("message_id").to_owned();
                if let Some((open, printed)) = &mut self.open
                    && *open == id
                    && let Some(rest) = words.strip_prefix(printed.as_str())
                {
                    out.push_str(rest);
                    *printed = words.to_owned();
                    return;
                }
                if !id.is_empty() {
                    self.block(out, words);
                    self.open = Some((id, words.to_owned()));
                } else if error(item).is_some() {
                    self.block(out, &format!("[error] {words}\n"));
                } else {
                    self.block(out, &format!("{words}\n"));
                }
            }
            "user_message" => {
                let words = clean(text("text"));
                let quoted: Vec<String> = words.lines().map(|l| format!("> {l}")).collect();
                self.block(out, &format!("{}\n", quoted.join("\n")));
            }
            "slash_command" => {
                let command = format!("/{} {}", text("name"), text("args"));
                self.block(out, &format!("> {}\n", line(&command, 200)));
            }
            "tool_use" => {
                let call = tool(text("name"), &item["input"]);
                self.block(out, &format!("[{call}]\n"));
            }
            "tool_result" if self.full || item["is_error"] == true => {
                let content = clean(text("content"));
                let shown = if self.full {
                    content.trim_end().to_owned()
                } else {
                    line(&content, 200)
                };
                let mark = if item["is_error"] == true {
                    "failed: "
                } else {
                    ""
                };
                let indented = format!("{mark}{shown}").replace('\n', "\n    ");
                self.block(out, &format!("    {indented}\n"));
            }
            "compaction" => self.block(out, "[conversation compacted]\n"),
            _ => {}
        }
    }
    /// What ends the output.
    pub fn end(&mut self) -> &'static str {
        if self.open.take().is_some() { "\n" } else { "" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_growing_reply_is_continued_not_repeated() {
        let mut printer = Printer::new(false);
        let reply = |text: &str| json!({"kind":"assistant_text","message_id":"m1","text":text});
        let mut out = printer.print(&[json!({"kind":"user_message","text":"go"}), reply("One")]);
        out += &printer.print(&[reply("One two")]);
        out += &printer.print(&[
            reply("One two three"),
            json!({"kind":"tool_use","name":"Bash","input":{"command":"cargo test"}}),
        ]);
        out +=
            &printer.print(&[json!({"kind":"assistant_text","message_id":"m2","text":"One more"})]);
        out += printer.end();
        assert_eq!(
            out,
            "> go\n\nOne two three\n\n[Bash: cargo test]\n\nOne more\n"
        );
    }
    #[test]
    fn agent_text_cannot_drive_the_terminal() {
        assert_eq!(clean("a\u{1b}]0;title\u{7}b\r\nc"), "a]0;titleb\nc");
        assert_eq!(line("a\n  b\tc", 10), "a b c");
        assert_eq!(line("abcdef", 4), "abc…");
        assert_eq!(
            tool("Bash", &json!({"command":"rm \u{1b}[2K-rf x"})),
            "Bash: rm [2K-rf x"
        );
    }
    #[test]
    fn tool_output_is_shown_when_asked_for_and_when_it_failed() {
        let items = [
            json!({"kind":"tool_result","content":"fine\nall","is_error":false}),
            json!({"kind":"tool_result","content":"no such file\nmore","is_error":true}),
        ];
        assert_eq!(
            Printer::new(false).print(&items),
            "    failed: no such file more\n"
        );
        assert_eq!(
            Printer::new(true).print(&items),
            "    fine\n    all\n\n    failed: no such file\n    more\n"
        );
    }
    #[test]
    fn only_text_without_a_message_id_is_an_error() {
        let text = |extra: Value| {
            let mut item = json!({"kind":"assistant_text","text":"boom"});
            item.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            item
        };
        assert_eq!(error(&text(json!({}))), Some("boom"));
        assert_eq!(error(&text(json!({"message_id":"m"}))), None);
        assert_eq!(error(&text(json!({"notice":true}))), None);
        assert_eq!(error(&text(json!({"questions":[]}))), None);
    }
}
