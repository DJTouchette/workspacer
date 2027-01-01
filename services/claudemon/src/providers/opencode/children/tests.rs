use serde_json::json;

use super::*;
use crate::session::conversation::{child_chat, ConversationItem};
use crate::session::state::SubagentStatus;

fn created(id: &str, parent: Option<&str>) -> Value {
    json!({ "type": "session.created", "properties": { "sessionID": id, "info": {
        "id": id, "parentID": parent, "agent": "general", "title": "look (@general subagent)",
    }}})
}

/// A message of one text part, as v1.19.6 tells of it.
fn message(session: &str, role: &str, id: &str, text: &str) -> [Value; 2] {
    [
        json!({ "type": "message.updated", "properties": { "sessionID": session,
            "info": { "id": id, "sessionID": session, "role": role } } }),
        json!({ "type": "message.part.updated", "properties": { "sessionID": session, "part": {
            "id": format!("prt_{id}"), "messageID": id, "sessionID": session,
            "type": "text", "text": text } } }),
    ]
}

fn texts(conv: &ConversationStore, id: &str) -> Vec<String> {
    let items = conv.snapshot(&child_chat("s1", id)).unwrap_or_default().1;
    let text = |item: &ConversationItem| match item {
        ConversationItem::UserMessage { text, .. } => format!("user: {text}"),
        ConversationItem::AssistantText { text, .. } => format!("agent: {text}"),
        other => format!("{other:?}"),
    };
    items.iter().map(text).collect()
}

fn listed(rows: &[AgentUpdate]) -> Vec<(&str, SubagentStatus)> {
    rows.iter()
        .filter_map(|row| match row {
            AgentUpdate::Subagent(sub) => Some((sub.id.as_str(), sub.status)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn only_what_descends_from_the_session_is_its_subagent() {
    let conv = ConversationStore::new();
    let mut children = Children::new("s1", "ses_me");
    let rows = children
        .event(&conv, &created("ses_a", Some("ses_me")), "ses_a")
        .await;
    assert_eq!(listed(&rows), [("ses_a", SubagentStatus::Running)]);
    let AgentUpdate::Subagent(row) = &rows[0] else {
        panic!("{rows:?}")
    };
    assert_eq!(row.agent_type.as_deref(), Some("general"));
    assert_eq!(row.description.as_deref(), Some("look"));
    let rows = children
        .event(&conv, &created("ses_b", Some("ses_a")), "ses_b")
        .await;
    assert_eq!(listed(&rows), [("ses_b", SubagentStatus::Running)]);
    // Begun in the attached terminal.
    let rows = children
        .event(&conv, &created("ses_other", None), "ses_other")
        .await;
    assert!(rows.is_empty(), "{rows:?}");

    for id in ["ses_a", "ses_b", "ses_other"] {
        let said = [
            message(id, "user", &format!("msg_1{id}"), "look"),
            message(id, "assistant", &format!("msg_2{id}"), "seen"),
        ];
        // The server tells a part again whenever it changes.
        for event in said.iter().chain(&said).flatten() {
            children.event(&conv, event, id).await;
        }
    }
    assert_eq!(texts(&conv, "ses_a"), ["user: look", "agent: seen"]);
    assert_eq!(texts(&conv, "ses_b"), ["user: look", "agent: seen"]);
    assert!(texts(&conv, "ses_other").is_empty());
    assert!(!conv.has_conversation("s1"));

    let idle = json!({ "type": "session.idle", "properties": { "sessionID": "ses_a" } });
    let rows = children.event(&conv, &idle, "ses_a").await;
    assert_eq!(listed(&rows), [("ses_a", SubagentStatus::Complete)]);
    // Given more to do, it goes on in the same chat.
    for event in message("ses_a", "assistant", "msg_3", "more") {
        children.event(&conv, &event, "ses_a").await;
    }
    assert_eq!(
        texts(&conv, "ses_a"),
        ["user: look", "agent: seen", "agent: more"]
    );
}

#[tokio::test]
async fn a_permission_is_asked_whoever_needs_it() {
    let conv = ConversationStore::new();
    let mut children = Children::new("s1", "ses_me");
    children
        .event(&conv, &created("ses_a", Some("ses_me")), "ses_a")
        .await;
    for id in ["ses_a", "ses_other"] {
        let asks = json!({ "type": "permission.asked", "properties": {
            "id": "per_1", "sessionID": id, "permission": "bash", "patterns": ["ls"],
        }});
        let rows = children.event(&conv, &asks, id).await;
        let asked = |row: &&AgentUpdate| matches!(row, AgentUpdate::PermissionPending { .. });
        assert_eq!(rows.iter().filter(asked).count(), 1, "{id}: {rows:?}");
    }
}

/// What a subagent says while it is asked for is neither lost nor doubled,
/// and the driver does not wait.
#[tokio::test]
async fn what_is_said_during_the_catching_up_comes_after_what_was_missed() {
    let conv = ConversationStore::new();
    let mut children = Children::new("s1", "ses_me");
    let (tell, found) = mpsc::channel(1);
    children.earlier = Some(Earlier {
        found,
        known: HashSet::new(),
        waiting: Vec::new(),
    });
    let held = |role: &str, id: &str, text: &str| {
        let part = message("ses_a", role, id, text)[1]["properties"]["part"].take();
        json!({ "info": { "id": id, "sessionID": "ses_a", "role": role }, "parts": [part] })
    };
    let [_, seen] = message("ses_a", "assistant", "msg_2", "seen");
    let more = message("ses_a", "assistant", "msg_3", "more");
    for event in [&seen].into_iter().chain(&more) {
        children.event(&conv, event, "ses_a").await;
    }
    let failed = json!({ "type": "session.error", "properties": { "sessionID": "ses_a",
        "error": { "message": "it broke" } } });
    assert!(children.event(&conv, &failed, "ses_a").await.is_empty());
    assert!(texts(&conv, "ses_a").is_empty());
    // One that began since needs no asking.
    children
        .event(&conv, &created("ses_b", Some("ses_me")), "ses_b")
        .await;
    for event in message("ses_b", "assistant", "msg_9", "new") {
        children.event(&conv, &event, "ses_b").await;
    }
    assert_eq!(texts(&conv, "ses_b"), ["agent: new"]);

    let messages = vec![
        held("user", "msg_1", "look"),
        held("assistant", "msg_2", "seen"),
    ];
    let id = "ses_a".to_owned();
    let all = Found {
        id,
        messages,
        busy: false,
    };
    tell.send(all).await.unwrap();
    drop(tell);
    let found = children.found().await;
    let rows = children.take_in(&conv, found).await;
    assert_eq!(listed(&rows), [("ses_a", SubagentStatus::Complete)]);
    let found = children.found().await;
    assert!(children.take_in(&conv, found).await.is_empty());
    assert!(children.earlier.is_none());
    let said = texts(&conv, "ses_a");
    assert_eq!(said[..3], ["user: look", "agent: seen", "agent: more"]);
    assert!(said.len() == 4 && said[3].contains("it broke"), "{said:?}");
}
