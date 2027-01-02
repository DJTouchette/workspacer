//! Events and messages as OpenCode 1.19.6 sends them.

use super::*;

const SES: &str = "ses_1";

fn info(id: &str, role: &str) -> Value {
    json!({ "id": id, "sessionID": SES, "role": role, "time": { "created": 1_798_701_980_359u64 } })
}

fn message(id: &str, role: &str) -> Value {
    json!({ "type": "message.updated", "properties": { "sessionID": SES, "info": info(id, role) } })
}

fn part(message: &str, id: &str, mut part: Value) -> Value {
    for (key, value) in [("id", id), ("messageID", message), ("sessionID", SES)] {
        part[key] = value.into();
    }
    json!({ "type": "message.part.updated", "properties": { "sessionID": SES, "part": part } })
}

fn text(message: &str, id: &str, text: &str) -> Value {
    part(message, id, json!({ "type": "text", "text": text }))
}

fn delta(message: &str, id: &str, delta: &str) -> Value {
    json!({ "type": "message.part.delta", "properties": {
        "sessionID": SES, "messageID": message, "partID": id, "field": "text", "delta": delta,
    } })
}

fn tool(message: &str, id: &str, state: Value) -> Value {
    part(
        message,
        id,
        json!({ "type": "tool", "tool": "bash", "callID": "call_0", "state": state }),
    )
}

fn step(message: &str, id: &str) -> Value {
    let tokens = json!({ "input": 100, "output": 20, "cache": { "read": 0, "write": 0 } });
    part(
        message,
        id,
        json!({ "type": "step-finish", "reason": "stop", "cost": 0, "tokens": tokens }),
    )
}

/// Two turns: a tool between two texts, whose first is closed only after the
/// tool began; reasoning; a message typed in the terminal.
fn talk() -> Vec<Value> {
    let input = json!({ "command": "ls" });
    let mut finished = message("msg_2", "assistant");
    finished["properties"]["info"]["tokens"] = json!({ "input": 100, "output": 20 });
    vec![
        message("msg_1", "user"),
        text("msg_1", "prt_1", "please look"),
        message("msg_2", "assistant"),
        part("msg_2", "prt_2", json!({ "type": "reasoning", "text": "" })),
        delta("msg_2", "prt_2", "hmm"),
        text("msg_2", "prt_3", ""),
        delta("msg_2", "prt_3", "Let me "),
        delta("msg_2", "prt_3", "sée."),
        tool(
            "msg_2",
            "prt_4",
            json!({ "status": "pending", "input": {} }),
        ),
        tool(
            "msg_2",
            "prt_4",
            json!({ "status": "running", "input": input }),
        ),
        text("msg_2", "prt_3", "Let me sée."),
        tool(
            "msg_2",
            "prt_4",
            json!({ "status": "running", "input": input, "metadata": { "output": "a" } }),
        ),
        tool(
            "msg_2",
            "prt_4",
            json!({ "status": "completed", "input": input, "output": "a\nb" }),
        ),
        step("msg_2", "prt_5"),
        finished.clone(),
        finished,
        message("msg_3", "assistant"),
        text("msg_3", "prt_6", ""),
        delta("msg_3", "prt_6", "Two "),
        delta("msg_3", "prt_6", "files."),
        text("msg_3", "prt_6", "Two files."),
        step("msg_3", "prt_7"),
        json!({ "type": "session.idle", "properties": { "sessionID": SES } }),
        message("msg_1", "user"),
        message("msg_4", "user"),
        text("msg_4", "prt_8", "typed in the terminal"),
        message("msg_5", "assistant"),
        text("msg_5", "prt_9", ""),
        delta("msg_5", "prt_9", "Fine"),
        text("msg_5", "prt_9", "Fine"),
        // The model names its first call of each turn alike.
        tool(
            "msg_5",
            "prt_a",
            json!({ "status": "completed", "input": input, "output": "c" }),
        ),
    ]
}

/// The list the server hands over after `events`: a text still streaming is
/// empty in it.
fn list(events: &[Value]) -> Vec<Value> {
    let mut messages: Vec<Value> = Vec::new();
    for event in events {
        let props = &event["properties"];
        match event["type"].as_str().unwrap() {
            "message.updated" => {
                let info = props["info"].clone();
                match messages.iter_mut().find(|m| m["info"]["id"] == info["id"]) {
                    Some(known) => known["info"] = info,
                    None => messages.push(json!({ "info": info, "parts": [] })),
                }
            }
            "message.part.updated" => {
                let part = props["part"].clone();
                let of = messages
                    .iter_mut()
                    .find(|m| m["info"]["id"] == part["messageID"])
                    .unwrap();
                let parts = of["parts"].as_array_mut().unwrap();
                match parts.iter_mut().find(|p| p["id"] == part["id"]) {
                    Some(known) => *known = part,
                    None => parts.push(part),
                }
            }
            _ => {}
        }
    }
    messages
}

fn plain(chat: &[ConversationItem]) -> Value {
    serde_json::to_value(chat).unwrap()
}

/// The chat takes `updates` in, as the store folds them.
fn show(chat: &mut Vec<ConversationItem>, updates: impl IntoIterator<Item = AgentUpdate>) {
    let mut writing = None;
    for update in updates {
        if let AgentUpdate::Message(id) = &update {
            writing = Some(id.clone());
        }
        let Some(mut item) = crate::providers::updates::conversation_item_at(&update, None) else {
            continue;
        };
        if let ConversationItem::AssistantText {
            text, message_id, ..
        } = &mut item
        {
            *message_id = writing.clone();
            if let Some(ConversationItem::AssistantText {
                text: before,
                message_id: of,
                ..
            }) = chat.last_mut()
            {
                if of == message_id {
                    before.push_str(text);
                    continue;
                }
            }
        }
        chat.push(item);
    }
}

fn sent(chat: &mut Vec<ConversationItem>, taken: &mut Taken) {
    taken.sent("msg_1");
    let id = "msg_1".to_string();
    let text = "please look".to_string();
    show(chat, [AgentUpdate::UserMessage { id, text }]);
}

fn undisturbed() -> Vec<ConversationItem> {
    let (mut chat, mut taken) = (Vec::new(), Taken::default());
    sent(&mut chat, &mut taken);
    for event in talk() {
        show(&mut chat, taken.event(&event));
    }
    chat
}

#[test]
fn a_talk_shows_each_thing_once() {
    let short: Vec<String> = undisturbed()
        .iter()
        .map(|item| match item {
            ConversationItem::UserMessage { text, .. } => format!("user: {text}"),
            ConversationItem::AssistantText { text, .. } => format!("agent: {text}"),
            ConversationItem::ToolUse { input, .. } => format!("tool: {input}"),
            ConversationItem::ToolResult { content, .. } => format!("result: {content}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        short,
        [
            "user: please look",
            "agent: Let me sée.",
            r#"tool: {"command":"ls"}"#,
            "result: a\nb",
            "agent: Two files.",
            "user: typed in the terminal",
            "agent: Fine",
            r#"tool: {"command":"ls"}"#,
            "result: c",
        ]
    );
}

#[test]
fn a_driver_that_joins_anywhere_adds_exactly_what_the_chat_lacks() {
    let (talk, whole) = (talk(), undisturbed());
    // The chat was last written after `wrote` events, the engine died, and
    // the next one asked the server after `at` of them.
    for at in 0..=talk.len() {
        for wrote in 0..=at {
            let (mut chat, mut taken) = (Vec::new(), Taken::default());
            sent(&mut chat, &mut taken);
            for event in &talk[..wrote] {
                show(&mut chat, taken.event(event));
            }
            let mut taken = Taken::in_chat(&chat);
            let missed = taken.missed(&list(&talk[..at]), true);
            show(&mut chat, missed.into_iter().map(|(update, _)| update));
            for event in &talk[at..] {
                show(&mut chat, taken.event(event));
            }
            assert_eq!(
                plain(&chat),
                plain(&whole),
                "written at {wrote}, joined at {at}"
            );
            // And it is all there for the one after.
            let again = Taken::in_chat(&chat).missed(&list(&talk), false);
            show(&mut chat, again.into_iter().map(|(update, _)| update));
            assert_eq!(
                plain(&chat),
                plain(&whole),
                "written at {wrote}, joined at {at}, twice"
            );
        }
    }
}

#[test]
fn an_old_conversation_is_taken_whole_with_its_times() {
    let mut taken = Taken::default();
    let mut list = list(&talk());
    list[1]["parts"][2]["state"]["time"] = json!({ "start": 1_000, "end": 61_000 });
    let missed = taken.missed(&list, false);
    let at = |wanted: fn(&AgentUpdate) -> bool| {
        let found = missed.iter().find(|(update, _)| wanted(update));
        found.unwrap().1.clone().unwrap()
    };
    assert_eq!(
        at(|u| matches!(u, AgentUpdate::UserMessage { .. })),
        "2026-12-31T07:26:20.359Z"
    );
    assert_eq!(
        at(|u| matches!(u, AgentUpdate::ToolUse { .. })),
        "1970-01-01T00:00:01Z"
    );
    assert_eq!(
        at(|u| matches!(u, AgentUpdate::ToolResult { .. })),
        "1970-01-01T00:01:01Z"
    );
}

#[test]
fn what_the_log_no_longer_holds_is_not_taken_again() {
    let whole = undisturbed();
    for from in 0..whole.len() {
        let mut taken = Taken::in_chat(&whole[from..]);
        let mut chat = Vec::new();
        let missed = taken.missed(&list(&talk()), false);
        show(&mut chat, missed.into_iter().map(|(update, _)| update));
        assert!(chat.is_empty(), "the log begins at item {from}");
    }
}

/// OpenCode died while it wrote "prt_2", and works on another turn now.
#[test]
fn a_text_that_never_got_its_end_holds_nothing_up() {
    let events = [
        message("msg_1", "user"),
        text("msg_1", "prt_1", "please look"),
        message("msg_2", "assistant"),
        text("msg_2", "prt_2", ""),
        message("msg_3", "user"),
        text("msg_3", "prt_3", "again"),
        message("msg_4", "assistant"),
        text("msg_4", "prt_4", "I look."),
        text("msg_4", "prt_5", ""),
    ];
    let mut taken = Taken::default();
    let mut chat = Vec::new();
    let missed = taken.missed(&list(&events), true);
    show(&mut chat, missed.into_iter().map(|(update, _)| update));
    assert_eq!(chat.len(), 3, "{chat:?}");
    show(&mut chat, taken.event(&text("msg_4", "prt_5", "Found it.")));
    assert_eq!(chat.len(), 4, "{chat:?}");
}

#[test]
fn a_messages_tokens_count_once() {
    let used = |updates: Vec<AgentUpdate>| -> u64 {
        updates
            .iter()
            .map(|update| match update {
                AgentUpdate::Usage { input_tokens, .. } => input_tokens.unwrap_or(0),
                _ => 0,
            })
            .sum()
    };
    let mut taken = Taken::default();
    let live: u64 = talk().iter().map(|event| used(taken.event(event))).sum();
    assert_eq!(live, 200);
    // A driver that joins counts the conversation so far.
    let missed = Taken::in_chat(&undisturbed()).missed(&list(&talk()), false);
    assert_eq!(used(missed.into_iter().map(|(u, _)| u).collect()), 200);
}

#[test]
fn a_plan_and_an_error_are_met_again_without_doubling() {
    let todos = |status: &str| json!({ "todos": [{ "content": "one", "status": status }] });
    let plan = |id: &str, status: &str| {
        let mut event = tool(
            "msg_2",
            id,
            json!({ "status": "completed", "input": todos(status), "output": "[]" }),
        );
        event["properties"]["part"]["tool"] = "todowrite".into();
        event
    };
    let mut failed = message("msg_2", "assistant");
    failed["properties"]["info"]["error"] =
        json!({ "name": "APIError", "data": { "message": "no credit" } });
    let events = [
        message("msg_1", "user"),
        text("msg_1", "prt_1", "go"),
        failed,
        plan("prt_2", "pending"),
        plan("prt_3", "completed"),
    ];
    let steps = |status: &str| {
        let plan = crate::providers::plan_from_value(&todos(status)).unwrap();
        ConversationItem::Plan {
            steps: plan.steps,
            updated_at: None,
        }
    };
    let said = |id: &str, text: &str| ConversationItem::UserMessage {
        text: text.into(),
        uuid: None,
        receipt_uuid: None,
        message_id: Some(id.into()),
        timestamp: None,
    };
    let error = ConversationItem::AssistantText {
        text: "⚠️ Error: no credit\n".into(),
        message_id: None,
        timestamp: None,
        error: None,
    };
    let mut chat = vec![said("msg_1", "go"), steps("pending")];
    let new = |chat: &[ConversationItem]| -> Vec<AgentUpdate> {
        let missed = Taken::in_chat(chat).missed(&list(&events), false);
        missed
            .into_iter()
            .map(|(update, _)| update)
            .filter(|u| matches!(u, AgentUpdate::Plan(_) | AgentUpdate::Error(_)))
            .collect()
    };
    assert_eq!(
        new(&chat),
        [
            AgentUpdate::Plan(crate::providers::plan_from_value(&todos("completed")).unwrap()),
            AgentUpdate::Error("no credit".into()),
        ]
    );
    chat.extend([steps("completed"), error]);
    assert_eq!(new(&chat), []);
}

#[test]
fn a_turn_that_ends_at_its_limit_says_so_and_one_that_goes_on_does_not() {
    let finish = |reason: &str| {
        let mut step = step("msg_2", "prt_9");
        step["properties"]["part"]["reason"] = reason.into();
        step
    };
    let idle = json!({ "type": "session.idle", "properties": {} });
    let cut = cut_short("OpenCode", "length").unwrap();
    for (steps, said) in [
        (vec![finish("length")], vec![cut, AgentUpdate::Idle]),
        // The step that reached it had a tool call.
        (
            vec![finish("length"), finish("stop")],
            vec![AgentUpdate::Idle],
        ),
    ] {
        let mut taken = Taken::default();
        for step in &steps {
            let updates = taken.event(step);
            assert!(!updates
                .iter()
                .any(|u| matches!(u, AgentUpdate::CutShort(_))));
        }
        assert_eq!(taken.event(&idle), said);
        assert_eq!(taken.event(&idle), [AgentUpdate::Idle]);
    }
}

#[test]
fn what_is_told_after_the_end_of_a_turn_is_no_work() {
    let of_session = |kind: &str, more: Value| {
        let mut event = json!({ "type": kind, "properties": more });
        event["properties"]["sessionID"] = SES.into();
        event
    };
    let is_work = |updates: &[AgentUpdate]| updates.contains(&AgentUpdate::Busy);
    let idle = of_session("session.idle", json!({}));
    let error = json!({ "name": "APIError", "data": { "message": "bad request" } });
    let mut failed = message("msg_2", "assistant");
    failed["properties"]["info"]["error"] = error.clone();

    let mut taken = Taken::default();
    taken.event(&message("msg_1", "user"));
    assert!(is_work(&taken.event(&message("msg_2", "assistant"))));
    assert!(is_work(&taken.event(&text("msg_2", "prt_1", ""))));
    let why = AgentUpdate::Error("bad request".into());
    let told = taken.event(&of_session("session.error", json!({ "error": error })));
    assert_eq!(told, [why]);
    assert_eq!(taken.event(&idle), [AgentUpdate::Idle]);
    // The text it was writing, the answer, and the end once more.
    let end = taken.event(&text("msg_2", "prt_1", "cut"));
    assert!(end.contains(&AgentUpdate::AssistantText("cut".into())));
    assert!(!is_work(&end), "{end:?}");
    assert!(!is_work(&taken.event(&failed)));
    taken.event(&idle);

    taken.event(&message("msg_3", "user"));
    assert!(is_work(&taken.event(&message("msg_4", "assistant"))));
    assert!(is_work(&taken.event(&text("msg_4", "prt_2", "on"))));
}

#[test]
fn what_the_server_adds_after_a_turn_is_no_work() {
    let mut taken = Taken::default();
    assert_eq!(taken.event(&message("msg_1", "user")), []);
    assert_eq!(
        taken.event(&message("msg_2", "assistant")),
        [AgentUpdate::Busy]
    );
}

/// The server died with the subagent: its list says for good that it runs.
#[test]
fn a_task_nobody_works_on_any_more_is_not_running() {
    let state = json!({ "status": "running", "input": {}, "metadata": { "sessionId": "ses_2" } });
    let task = json!({ "type": "tool", "tool": "task", "callID": "call_0", "state": state });
    let events = [message("msg_2", "assistant"), part("msg_2", "prt_1", task)];
    for (busy, status) in [
        (true, SubagentStatus::Running),
        (false, SubagentStatus::Complete),
    ] {
        let missed = Taken::default().missed(&list(&events), busy);
        let found = missed.iter().find_map(|(update, _)| match update {
            AgentUpdate::Subagent(sub) => Some((sub.id.as_str(), sub.status)),
            _ => None,
        });
        assert_eq!(found, Some(("ses_2", status)));
    }
}
