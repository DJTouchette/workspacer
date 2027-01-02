//! How an item is stored in `chats.db`: a kind and a JSON body.
//!
//! The body is the item as clients get it, without its `kind`. The kind is
//! stored beside it because it has to be unambiguous there: on the wire
//! questions and notices both go as `assistant_text`. This is a file format:
//! add to it, never change what is already written.

use std::borrow::Cow;

use anyhow::Result;
use serde_json::Value;

use super::ConversationItem;
use crate::session::pasted::without_marks;
use crate::store::chats::Row;

/// A tool's result, a command's output and each string of a tool's input are
/// stored up to this size: beyond it, their start and their end.
pub(super) const TEXT_CAP: usize = 128 * 1024;

/// `item` with the texts of tools cut to [`TEXT_CAP`]. What was said is never
/// cut.
pub(super) fn capped(item: &ConversationItem) -> ConversationItem {
    match item {
        ConversationItem::ToolResult {
            tool_use_id,
            content,
            is_error,
            timestamp,
        } => ConversationItem::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: cap(content).into_owned(),
            is_error: *is_error,
            timestamp: timestamp.clone(),
        },
        ConversationItem::CommandOutput {
            output,
            is_error,
            timestamp,
        } => ConversationItem::CommandOutput {
            output: cap(output).into_owned(),
            is_error: *is_error,
            timestamp: timestamp.clone(),
        },
        ConversationItem::ToolUse {
            id,
            name,
            input,
            timestamp,
        } => ConversationItem::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: capped_value(input),
            timestamp: timestamp.clone(),
        },
        said => said.clone(),
    }
}

fn capped_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(cap(text).into_owned()),
        Value::Array(items) => items.iter().map(capped_value).collect(),
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| (key.clone(), capped_value(value)))
            .collect(),
        other => other.clone(),
    }
}

fn cap(text: &str) -> Cow<'_, str> {
    if text.len() <= TEXT_CAP {
        return Cow::Borrowed(text);
    }
    let head = text.floor_char_boundary(TEXT_CAP / 2);
    let tail = text.ceil_char_boundary(text.len() - TEXT_CAP / 2);
    let left_out = text[head..tail].chars().count();
    Cow::Owned(format!(
        "{}\n[{left_out} characters are left out here: Workspacer keeps the start and the end of long output]\n{}",
        &text[..head],
        &text[tail..]
    ))
}

/// The provider's own id for `item`, as it is stored: the same whether it was
/// heard live or is read from the provider's file. Texts of one message share
/// theirs. `None` for what has none (a command, a notice, an error).
pub(super) fn source_of(item: &ConversationItem) -> Option<String> {
    let id = |kind: &str, id: &str| (!id.is_empty()).then(|| format!("{kind}:{id}"));
    match item {
        ConversationItem::UserMessage {
            uuid, receipt_uuid, ..
        } => id("u", uuid.as_ref().or(receipt_uuid.as_ref())?),
        ConversationItem::AssistantText {
            text,
            message_id,
            error,
            ..
        } => id(
            "m",
            message_id
                .as_ref()
                .filter(|_| error.is_none() && !super::reactions::is_error(text))?,
        ),
        ConversationItem::AssistantQuestions { item_id, .. } => id("m", item_id.as_ref()?),
        // Live thinking is counted within its message (`msg_x:0`).
        ConversationItem::Reasoning { item_id, .. } => id("k", item_id.split(':').next()?),
        ConversationItem::ToolUse { id: call, .. } => (!call.is_empty()).then(|| call_source(call)),
        ConversationItem::ToolResult { tool_use_id, .. } => {
            (!tool_use_id.is_empty()).then(|| result_source(tool_use_id))
        }
        _ => None,
    }
}

pub(super) fn call_source(call: &str) -> String {
    format!("t:{call}")
}

pub(super) fn result_source(call: &str) -> String {
    format!("r:{call}")
}

/// `item` as a row of its chat.
pub(super) fn row(id: u64, seq: u64, item: &ConversationItem) -> Result<Row> {
    let (kind, at, body) = encode(item)?;
    Ok(Row {
        id,
        seq,
        kind,
        at,
        body,
        source: source_of(item),
    })
}

/// The item's stored kind, its time and its body.
pub(super) fn encode(item: &ConversationItem) -> Result<(String, Option<String>, String)> {
    let mut value = serde_json::to_value(item)?;
    let kind = value
        .as_object_mut()
        .and_then(|fields| fields.remove("kind"));
    let kind = match (item, kind) {
        (ConversationItem::AssistantQuestions { .. }, _) => "assistant_questions".to_owned(),
        (ConversationItem::AssistantNotice { .. }, _) => "assistant_notice".to_owned(),
        (_, Some(Value::String(kind))) => kind,
        (_, other) => anyhow::bail!("an item without a kind: {other:?}"),
    };
    let at = ["timestamp", "updatedAt"]
        .iter()
        .find_map(|key| value.get(key)?.as_str())
        .map(str::to_owned);
    Ok((kind, at, value.to_string()))
}

/// The item a row holds. An error is a row of a later version (a kind or a
/// value this one does not know): it stays in the file and is not shown. A
/// field this version does not know is ignored. Earlier versions stored a long
/// message with Claude's mark of a paste around it.
pub(super) fn decode(kind: &str, body: &str) -> Result<ConversationItem> {
    let mut fields: serde_json::Map<String, Value> = serde_json::from_str(body)?;
    fields.insert("kind".into(), Value::String(kind.into()));
    let mut item = serde_json::from_value(Value::Object(fields))?;
    if let ConversationItem::UserMessage { text, .. } = &mut item {
        if let Cow::Owned(without) = without_marks(text) {
            *text = without;
        }
    }
    Ok(item)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::session::json_schema::Validator;

    /// Every kind of item exactly as version 1 of the file holds it. What
    /// engines have written stays readable: a line here is only ever added.
    fn written() -> Vec<(&'static str, Value)> {
        let at = "2026-01-02T03:04:05Z";
        vec![
            (
                "user_message",
                json!({"text": "hi", "uuid": "u", "receipt_uuid": "r", "message_id": "m", "timestamp": at}),
            ),
            (
                "assistant_text",
                json!({"text": "hi", "message_id": "m", "timestamp": at}),
            ),
            (
                "assistant_questions",
                json!({
                    "text": "Which?",
                    "questions": [{"title": "Which?", "options": ["a", "b"]}],
                    "async": true, "item_id": "i", "timestamp": at
                }),
            ),
            (
                "assistant_notice",
                json!({"text": "By the way", "notice": true, "timestamp": at}),
            ),
            (
                "tool_use",
                json!({"id": "t", "name": "Bash", "input": {"kind": "x", "n": [1, null, 2.5]}, "timestamp": at}),
            ),
            (
                "tool_result",
                json!({"tool_use_id": "t", "content": "out", "is_error": true, "timestamp": at}),
            ),
            (
                "plan",
                json!({
                    "steps": [{"content": "Do", "status": "in_progress", "activeForm": "Doing"}],
                    "updatedAt": at
                }),
            ),
            (
                "slash_command",
                json!({"name": "compact", "args": "all", "timestamp": at}),
            ),
            (
                "reasoning",
                json!({"item_id": "r", "text": "hm", "timestamp": at}),
            ),
            (
                "model_switch",
                json!({"model": "m", "context_window": 200_000, "effort": "high", "timestamp": at}),
            ),
            (
                "decision",
                json!({
                    "subject": "question", "outcome": "answered", "request_id": "1",
                    "tool_use_id": "t", "tool": "Ask", "summary": "s", "rule": "r", "note": "n",
                    "questions": [{
                        "question": "q", "header": "h", "multi_select": true,
                        "options": ["o"], "answer": "o", "secret": true
                    }],
                    "timestamp": at
                }),
            ),
            (
                "compaction",
                json!({"trigger": "auto", "pre_tokens": 2, "post_tokens": 1, "timestamp": at}),
            ),
            (
                "command_output",
                json!({"output": "o", "is_error": true, "timestamp": at}),
            ),
            (
                "assistant_text",
                json!({
                    "text": "⚠️ Error: no", "timestamp": at,
                    "error": {
                        "id": "e", "scope": "turn", "message": "no",
                        "by": {"who": "agent", "tool_use_id": "t"},
                        "link": {"open": "item", "target": "t"}
                    }
                }),
            ),
            (
                "board",
                json!({
                    "id": "b", "title": "T", "summary": "s", "revision": 2,
                    "link": {"open": "board", "target": "b"}, "by": {"who": "agent"},
                    "via": "hub", "timestamp": at
                }),
            ),
            (
                "pull_request",
                json!({
                    "id": "github.com/o/r#1", "repo": "o/r", "number": 1, "title": "T",
                    "action": "created", "link": {"open": "url", "target": "https://x"},
                    "by": {"who": "agent", "session": "s", "tool_use_id": "t"},
                    "via": "text", "timestamp": at
                }),
            ),
            (
                "ticket",
                json!({
                    "id": "x/P-1", "key": "P-1", "title": "T", "action": "mentioned",
                    "link": {"open": "url", "target": "https://x"}, "by": {"who": "user"},
                    "via": "text", "timestamp": at
                }),
            ),
            (
                "file",
                json!({
                    "id": "/a", "path": "/a", "old_path": "/b", "change": "renamed",
                    "shared": true, "more": 3, "link": {"open": "file", "target": "/a"},
                    "by": {"who": "workspacer"}, "via": "folder", "timestamp": at
                }),
            ),
            (
                "agent",
                json!({
                    "id": "s", "label": "L", "provider": "codex",
                    "link": {"open": "session", "target": "s"}, "by": {"who": "agent"},
                    "via": "tool", "timestamp": at
                }),
            ),
        ]
    }

    /// Fails to compile for a kind this does not know: then [`written`] needs a
    /// line for it, this its name there, and the schema and its cases in
    /// `contracts/schemas/chat-item*.json` all there is to say about it.
    fn stored_name(item: &ConversationItem) -> &'static str {
        match item {
            ConversationItem::UserMessage { .. } => "user_message",
            ConversationItem::AssistantText { .. } => "assistant_text",
            ConversationItem::AssistantQuestions { .. } => "assistant_questions",
            ConversationItem::AssistantNotice { .. } => "assistant_notice",
            ConversationItem::ToolUse { .. } => "tool_use",
            ConversationItem::ToolResult { .. } => "tool_result",
            ConversationItem::Plan { .. } => "plan",
            ConversationItem::SlashCommand { .. } => "slash_command",
            ConversationItem::Reasoning { .. } => "reasoning",
            ConversationItem::ModelSwitch { .. } => "model_switch",
            ConversationItem::Decision(_) => "decision",
            ConversationItem::Compaction { .. } => "compaction",
            ConversationItem::CommandOutput { .. } => "command_output",
            ConversationItem::Board { .. } => "board",
            ConversationItem::PullRequest { .. } => "pull_request",
            ConversationItem::Ticket { .. } => "ticket",
            ConversationItem::File { .. } => "file",
            ConversationItem::Agent { .. } => "agent",
        }
    }

    #[test]
    fn what_an_engine_wrote_is_read_back_and_written_the_same() {
        for (kind, body) in written() {
            let item = decode(kind, &body.to_string()).unwrap_or_else(|e| panic!("{kind}: {e}"));
            let (again, at, stored) = encode(&item).unwrap();
            assert_eq!((again.as_str(), stored_name(&item)), (kind, kind));
            assert_eq!(at.as_deref(), Some("2026-01-02T03:04:05Z"), "{kind}");
            assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), body);
        }
    }

    #[test]
    fn what_can_be_left_out_may_be_missing() {
        for (kind, body) in [
            ("user_message", json!({"text": "hi"})),
            ("assistant_text", json!({"text": "hi"})),
            ("command_output", json!({"output": "o"})),
            ("model_switch", json!({})),
            (
                "decision",
                json!({"subject": "approval", "outcome": "denied"}),
            ),
        ] {
            let item = decode(kind, &body.to_string()).unwrap_or_else(|e| panic!("{kind}: {e}"));
            let (_, at, stored) = encode(&item).unwrap();
            assert_eq!(at, None);
            assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), body);
        }
    }

    #[test]
    fn a_later_versions_fields_are_ignored_and_its_kinds_refused() {
        let item = decode("assistant_text", r#"{"text": "hi", "mood": {"good": 1}}"#).unwrap();
        assert!(matches!(item, ConversationItem::AssistantText { text, .. } if text == "hi"));
        // Its output cleared in place, with a mark that it was.
        let cleared = r#"{"tool_use_id": "t", "content": "", "is_error": false, "cleared": true}"#;
        assert!(decode("tool_result", cleared).is_ok());
        assert!(decode("hologram", r#"{"text": "hi"}"#).is_err());
        assert!(decode("decision", r#"{"subject": "fate", "outcome": "denied"}"#).is_err());
    }

    #[test]
    fn an_error_in_words_of_a_later_version_is_still_told() {
        for error in [
            json!({"id": "e", "scope": "galaxy", "message": "m", "by": {"who": "agent"}}),
            json!("lost"),
            Value::Null,
        ] {
            let body = json!({"text": "⚠️ Error: lost\n", "error": error}).to_string();
            let item = decode("assistant_text", &body).unwrap();
            assert!(
                matches!(&item, ConversationItem::AssistantText { text, error: None, .. }
                if text == "⚠️ Error: lost\n")
            );
        }
    }

    const SCHEMA: &str = include_str!("../../../../../contracts/schemas/chat-item.schema.json");
    const CASES: &str = include_str!("../../../../../contracts/schemas/chat-item-cases.json");

    fn json_of(json: &str) -> Value {
        serde_json::from_str(json).unwrap()
    }

    fn body_of(item: &Value) -> String {
        let mut body = item.clone();
        body.as_object_mut().unwrap().remove("kind");
        body.to_string()
    }

    /// The engine, the schema and its cases know the same kinds, and say the
    /// same of them.
    #[test]
    fn the_schema_describes_every_kind_as_it_is_written_and_sent() {
        let (schema, cases) = (json_of(SCHEMA), json_of(CASES));
        let kinds = schema["x-kinds"].as_array().unwrap().iter();
        let kinds: Vec<&str> = kinds.map(|kind| kind.as_str().unwrap()).collect();
        let known: std::collections::BTreeSet<&str> =
            written().into_iter().map(|(kind, _)| kind).collect();
        assert_eq!(known, kinds.iter().copied().collect(), "x-kinds");

        let strict = Validator {
            root: &schema,
            strict: true,
        };
        let check = |stored: &str, item: &Value| {
            let of = &schema["$defs"][stored];
            assert_eq!(strict.errors(of, item), [""; 0], "{stored}: {item}");
            let read = decode(stored, &body_of(item)).unwrap_or_else(|e| panic!("{item}: {e}"));
            assert_eq!(stored_name(&read), stored);
            assert_eq!(serde_json::to_value(&read).unwrap(), *item, "as it is sent");
            let (kind, _, body) = encode(&read).unwrap();
            assert_eq!(
                (kind.as_str(), json_of(&body)),
                (stored, json_of(&body_of(item)))
            );
        };
        for (stored, body) in written() {
            let mut item = body;
            item["kind"] = schema["$defs"][stored]["x-wire"].clone();
            check(stored, &item);
        }
        for kind in &kinds {
            let of = &schema["$defs"][*kind];
            assert_eq!(of["x-stored"], *kind);
            assert_eq!(of["properties"]["kind"]["const"], of["x-wire"], "{kind}");
            for note in ["description", "x-why", "x-writers"] {
                assert!(
                    of[note].as_str().is_some_and(|note| !note.is_empty()),
                    "{kind}: {note}"
                );
            }
            assert!(of["x-readers"].is_array(), "{kind}");
            let examples = of["examples"].as_array().unwrap();
            assert!(!examples.is_empty(), "{kind}");
            examples.iter().for_each(|example| check(kind, example));

            let cases = cases["cases"].as_array().unwrap();
            let of_kind = || cases.iter().filter(|case| case["stored"] == **kind);
            of_kind().for_each(|case| check(kind, &case["item"]));
            // All a kind can have is in a case, and one has the least.
            let has = |field: &String| of_kind().any(|case| case["item"].get(field).is_some());
            let mut fields = of["properties"].as_object().unwrap().keys();
            assert!(fields.all(has), "{kind}: a field is in no case");
            let least = of["required"].as_array().unwrap().len();
            let size = |case: &Value| case["item"].as_object().unwrap().len();
            assert!(of_kind().any(|case| size(case) == least), "{kind}");
        }
    }

    /// Apps in use read all kinds into one struct: a field that two kinds have
    /// is of one type in both.
    #[test]
    fn a_field_has_the_same_type_in_every_kind() {
        let schema = json_of(SCHEMA);
        let type_of = |field: &Value| {
            let field = match field["$ref"].as_str() {
                Some(of) => &schema["$defs"][of.trim_start_matches("#/$defs/")],
                None => field,
            };
            match field.get("const").or(field["enum"].get(0)) {
                Some(Value::Bool(_)) => "boolean".to_owned(),
                Some(_) => "string".to_owned(),
                None => field["type"].as_str().unwrap_or("any").to_owned(),
            }
        };
        let mut seen = std::collections::HashMap::new();
        for kind in schema["x-kinds"].as_array().unwrap() {
            let of = &schema["$defs"][kind.as_str().unwrap()];
            // Names that go for another one there: an item with both fails.
            let has = |name: &str| of["properties"].get(name).is_some();
            assert!(!has("type") && !has("contextWindow"), "{kind}");
            assert!(!(has("timestamp") && has("updatedAt")), "{kind}");
            for (name, field) in of["properties"].as_object().unwrap() {
                let first = seen.entry(name.clone()).or_insert_with(|| type_of(field));
                assert_eq!(*first, type_of(field), "{kind}: {name}");
            }
        }
    }

    #[test]
    fn what_a_later_version_wrote_is_kept_out_or_read_without_what_is_new() {
        let cases = json_of(CASES);
        for item in cases["unknown"].as_array().unwrap() {
            let kind = item["kind"].as_str().unwrap();
            assert!(decode(kind, &body_of(item)).is_err(), "{item}");
        }
        for item in cases["unknownFields"].as_array().unwrap() {
            let kind = item["kind"].as_str().unwrap();
            assert!(decode(kind, &body_of(item)).is_ok(), "{item}");
        }
    }

    #[test]
    fn long_strings_anywhere_in_a_tools_input_are_shortened() {
        let long = "é".repeat(TEXT_CAP);
        let item = capped(&ConversationItem::ToolUse {
            id: "t".into(),
            name: "Write".into(),
            input: json!({"path": "p", "edits": [{"new": long}]}),
            timestamp: None,
        });
        let ConversationItem::ToolUse { input, .. } = item else {
            panic!()
        };
        assert_eq!(input["path"], "p");
        let kept = input["edits"][0]["new"].as_str().unwrap();
        assert!(kept.len() < TEXT_CAP + 200);
        // Half of its characters fit, so the other half is left out.
        assert!(
            kept.contains(&format!("[{} characters", TEXT_CAP / 2)),
            "{}",
            &kept[TEXT_CAP / 2..][..80]
        );
    }
}
