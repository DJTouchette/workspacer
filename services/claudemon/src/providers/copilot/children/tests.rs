use serde_json::json;

use super::*;
use crate::session::conversation::child_chat;
use crate::session::conversation::ConversationItem;

const AGENT: &str = "afe97433-f9e8-4e0a-b802-967f507e46a5";

fn frame(kind: &str, data: Value) -> Value {
    json!({ "type": kind, "agentId": AGENT, "data": data, "timestamp": "2027-01-01T02:34:00.569Z" })
}

/// What v1.0.129 writes for a subagent in the background, less what says
/// nothing here.
fn frames() -> Vec<Value> {
    let bash = json!({ "command": "echo ran" });
    vec![
        frame(
            "subagent.started",
            json!({ "toolCallId": "call_1", "agentName": "general-purpose" }),
        ),
        frame(
            "user.message",
            json!({ "content": "look", "messageId": "m0", "source": "agent-1376f17b" }),
        ),
        frame("assistant.turn_start", json!({ "turnId": "0" })),
        frame(
            "assistant.message",
            json!({ "messageId": "m1", "content": "", "toolRequests": [
                { "toolCallId": "call_3", "name": "bash", "arguments": bash },
            ]}),
        ),
        frame(
            "tool.execution_start",
            json!({ "toolCallId": "call_3", "toolName": "bash", "arguments": bash }),
        ),
        frame(
            "tool.execution_complete",
            json!({ "toolCallId": "call_3", "success": true, "result": { "content": "ran" } }),
        ),
        frame(
            "assistant.message_delta",
            json!({ "messageId": "m2", "deltaContent": "child-" }),
        ),
        frame(
            "assistant.message_delta",
            json!({ "messageId": "m2", "deltaContent": "said" }),
        ),
        frame(
            "assistant.message",
            json!({ "messageId": "m2", "content": "child-said", "toolRequests": [] }),
        ),
        frame("subagent.completed", json!({ "toolCallId": "call_1" })),
    ]
}

fn kinds(conv: &ConversationStore, key: &str) -> Vec<String> {
    let items = conv.snapshot(key).unwrap_or_default().1;
    let brief = |item: &ConversationItem| match item {
        ConversationItem::UserMessage { text, .. } => format!("user: {text}"),
        ConversationItem::AssistantText { text, .. } => format!("agent: {text}"),
        ConversationItem::ToolUse { name, .. } => format!("tool: {name}"),
        ConversationItem::ToolResult { content, .. } => format!("result: {content}"),
        other => format!("{other:?}"),
    };
    items.iter().map(brief).collect()
}

#[tokio::test]
async fn what_a_subagent_says_is_in_its_chat_and_in_no_other() {
    let conv = ConversationStore::new();
    let mut children = Children::new(&conv, "s1", "life".into());
    for event in frames() {
        children.hear(&event).await;
    }
    // The parent's own, and one whose id could not be asked for.
    let mine = json!({ "type": "assistant.message", "data": { "content": "mine" } });
    children.hear(&mine).await;
    let mut odd = frame("user.message", json!({ "content": "odd" }));
    odd["agentId"] = json!("../up");
    children.hear(&odd).await;

    let key = child_chat("s1", AGENT);
    assert_eq!(
        kinds(&conv, &key),
        [
            "user: look",
            "tool: bash",
            "result: ran",
            "agent: child-said"
        ]
    );
    assert!(kinds(&conv, "s1").is_empty());
    assert_eq!(children.heard.len(), 1);
}
