//! The rollouts in `testdata/codex` are real ones, in folders named after the
//! Codex that wrote them, without what is not read here (instructions,
//! settings, usage).

use serde_json::json;

use super::*;
use crate::providers::codex_rollout::{child_rollouts, rollout_for_thread, HomeInUse};
use crate::session::conversation::tests::worked;

pub(in crate::session::conversation) fn home(name: &str) -> HomeInUse {
    let data = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/session/conversation/testdata/codex"
    );
    HomeInUse::new(&Path::new(data).join(name))
}

/// What comes of the file at `path`, line by line.
pub(in crate::session::conversation) fn records(path: &Path, child: bool) -> Vec<Record> {
    let mut file = CodexFile::new(child);
    let len = std::fs::metadata(path).unwrap().len();
    let mut records = Vec::new();
    for_each_line(path, 0, len, |line, end| {
        file.look_over(line, end);
        true
    })
    .unwrap();
    file.looked_over();
    for_each_line(path, 0, len, |line, end| {
        records.push(file.read(line, end));
        true
    })
    .unwrap();
    records
}

pub(in crate::session::conversation) fn shown(items: &[ConversationItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            ConversationItem::UserMessage { text, .. } => format!("> {text}"),
            ConversationItem::AssistantText { text, .. } => text.clone(),
            ConversationItem::Reasoning { text, .. } => format!("({text})"),
            ConversationItem::ToolUse { name, .. } => format!("[{name}]"),
            ConversationItem::ToolResult { is_error, .. } => format!("[error: {is_error}]"),
            ConversationItem::Compaction { .. } => "[compacted]".into(),
            other => format!("{other:?}"),
        })
        .collect()
}

/// The turns of the thread at `path`, with those it went back on.
fn turns(path: &Path) -> Vec<Turn> {
    let mut all = Conversation::of(path, None, false).unwrap();
    let turns = std::iter::from_fn(|| all.next(usize::MAX).unwrap());
    turns.collect()
}

pub(in crate::session::conversation) fn items(path: &Path, child: bool) -> Vec<ConversationItem> {
    if !child {
        let turns = turns(path).into_iter().filter(|turn| turn.gone.is_none());
        return turns
            .flat_map(|turn| turn.items)
            .map(|(item, _)| item)
            .collect();
    }
    let records = records(path, child).into_iter();
    records.flat_map(|record| record.items).collect()
}

fn chat(thread: &str) -> Vec<String> {
    shown(&items(&rollout_for_thread(thread).unwrap(), false))
}

/// The ids of the messages and thoughts in the thread's chat.
fn ids(thread: &str) -> Vec<String> {
    let items = items(&rollout_for_thread(thread).unwrap(), false).into_iter();
    items
        .filter_map(|item| match item {
            ConversationItem::UserMessage { uuid, .. } => uuid,
            ConversationItem::AssistantText { message_id, .. } => message_id,
            ConversationItem::Reasoning { item_id, .. } => Some(item_id),
            _ => None,
        })
        .collect()
}

/// A rollout of `rows`, in no Codex home.
fn written(rows: &[Value]) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
    std::fs::write(file.path(), rows).unwrap();
    file
}

fn row(kind: &str, payload: Value) -> Value {
    json!({"timestamp": "2026-12-24T22:30:33.042Z", "type": kind, "payload": payload})
}

fn call(payload: Value) -> ConversationItem {
    let file = written(&[row("response_item", payload)]);
    items(file.path(), false).remove(0)
}

const LATER: [&str; 3] = ["> two", "Reply 60 to: two", "> five"];

#[test]
fn a_thread_that_went_back_reads_on_from_the_file_it_builds_on() {
    let _home = home("0.180");
    let chat = chat("01a2cc97-58bf-7bd1-854f-653d2e1a9207");
    let mut want = vec![
        "> one usetool",
        "First text 58.",
        "[shell]",
        "[error: false]",
        "After the tool 59.",
    ];
    want.extend(LATER);
    want.extend([
        "Reply 63 to: five",
        "[compacted]",
        "> six",
        "Reply 65 to: six",
    ]);
    assert_eq!(chat, want);
}

#[test]
fn a_thread_that_went_back_says_which_turns_are_gone() {
    let _home = home("0.180");
    let newest = rollout_for_thread("01a2cc97-58bf-7bd1-854f-653d2e1a9207").unwrap();
    let gone = turns(&newest)
        .into_iter()
        .filter(|turn| turn.gone.is_some());
    let gone = gone.flat_map(|turn| {
        assert!(turn.gone.flatten().is_some(), "and when");
        turn.items.into_iter().map(|(item, _)| item)
    });
    let sent: Vec<_> = shown(&gone.collect::<Vec<_>>())
        .into_iter()
        .filter(|item| item.starts_with('>'))
        .collect();
    assert_eq!(sent, ["> three", "> four"]);
}

#[test]
fn a_fork_has_the_part_of_the_original_it_was_made_from() {
    let _home = home("0.180");
    let fork = chat("01a2cc97-61e8-7511-8e7e-c97b1514c102");
    assert_eq!(fork[..5], chat("01a2cc97-58bf-7bd1-854f-653d2e1a9207")[..5]);
    assert_eq!(fork[5..8], LATER);
    assert_eq!(
        fork[11..],
        ["Reply 65 to: six", "> seven", "Reply 66 to: seven"]
    );
    // From an earlier point, and archived since.
    let early = chat("01a2cc97-6263-75c1-be8a-875250247f3f");
    assert_eq!(
        early[4..],
        ["After the tool 59.", "> eight", "Reply 67 to: eight"]
    );
}

#[test]
fn a_rollback_in_an_old_rollout_drops_its_turns() {
    let _home = home("0.132");
    let thread = "01a2cc97-95d6-78e3-99e2-2dbf07ab4aed";
    let path = rollout_for_thread(thread).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("three") && raw.contains("four"));
    assert_eq!(
        chat(thread),
        [
            "> one usetool",
            "First text 68.",
            "[shell]",
            "[error: false]",
            "After the tool 69.",
            "> two",
            "Reply 70 to: two",
            "> five",
            "Reply 73 to: five",
            "[compacted]",
            "> six",
            "Reply 75 to: six",
        ]
    );
}

#[test]
fn a_rollback_seen_as_it_happens_names_the_first_message_it_dropped() {
    let _home = home("0.132");
    let path = rollout_for_thread("01a2cc97-95d6-78e3-99e2-2dbf07ab4aed").unwrap();
    let mut file = CodexFile::new(false);
    file.looked_over();
    let (mut back, mut sent) = (Vec::new(), Vec::new());
    let len = std::fs::metadata(&path).unwrap().len();
    for_each_line(&path, 0, len, |line, end| {
        let record = file.read(line, end);
        back.extend(record.took_back.into_iter().map(|back| back.uuid));
        sent.extend(record.items.into_iter().filter_map(|item| match item {
            ConversationItem::UserMessage { text, uuid, .. } => Some((uuid.unwrap(), text)),
            _ => None,
        }));
        true
    })
    .unwrap();
    assert_eq!(back.len(), 1);
    assert!(sent.contains(&(back.remove(0), "three".into())));
}

#[test]
fn a_copied_fork_gives_what_it_copied_the_same_ids() {
    let _home = home("0.132");
    let original = ids("01a2cc97-95d6-78e3-99e2-2dbf07ab4aed");
    for fork in [
        "01a2cc97-9e6d-73c3-9e66-e64d83575e9f",
        "01a2cc97-9eed-7212-a9f5-84bb51bc6a85",
    ] {
        let fork = ids(fork);
        assert_eq!(fork[..original.len()], original);
        assert_eq!(fork.len(), original.len() + 2);
    }
}

#[test]
fn since_0_142_the_ids_are_those_of_the_wire() {
    let _home = home("0.142");
    let ids = ids("01a2cc96-23cc-71c0-9a16-41c1c32b3b92");
    assert_eq!(
        ids[..3],
        [
            "our-uuid-1",
            "rs_003eb88124bf4c659e03ce082d609e4f",
            "msg_d2dbb4012c514567abfff42cc2a60cc3"
        ]
    );
    // One was sent into the turn of the one before.
    let ours = ids.iter().filter(|id| id.starts_with("our-"));
    assert_eq!(ours.count(), 4);
}

#[test]
fn a_plan_an_image_an_interrupt_and_a_review_read_as_they_were_shown() {
    let last = "01a2ccae-60c2-7210-aa50-8229f9e406fc";
    let newer = home("0.180-turns");
    let chat_of = |thread| -> Vec<String> {
        let first = |text: String| text.lines().next().unwrap_or_default().to_owned();
        chat(thread).into_iter().map(first).collect()
    };
    assert_eq!(
        chat_of(last),
        [
            "> plan proposeplan",
            "**Proposed plan**",
            "Intro 1.",
            "> ask askuser",
            // The call that sent it is not shown.
            "Note 2",
            "After the tool 3.",
            "> stop slow",
            "> [Image]",
            "Reply 5 to: cause it could not be processed",
            "> look at it",
            "Reply 6 to: look at it",
        ]
    );
    drop(newer);
    let _older = home("0.132-turns");
    let thread = "01a2ccae-9a28-7dd0-829b-e9f07c649519";
    assert_eq!(chat(thread)[2], "Intro 7.\nOutro 7.");
    assert_eq!(
        chat_of(thread),
        [
            "> plan proposeplan",
            "**Proposed plan**",
            "Intro 7.",
            "> ask askuser",
            "Reply 8 to: ask askuser",
            "> stop slow",
            "> [Image]",
            "Reply 10 to: eserved: false, safecopy: false } chunk.",
            "> look at it",
            "Reply 11 to: look at it",
        ]
    );
}

#[test]
fn a_subagents_rollout_is_found_from_its_parents() {
    for (version, parent, child) in [
        (
            "0.132-agents",
            "01a2cc98-eef7-7242-8e84-101c7ca6dec6",
            "01a2cc98-ef33-7283-ad95-9dc8019d6687",
        ),
        (
            "0.180-agents",
            "01a2cc98-e1b3-7e60-8d7b-e344460735b8",
            "01a2cc98-e224-7433-89ca-eeb4af61a861",
        ),
    ] {
        let _home = home(version);
        let children = child_rollouts(&rollout_for_thread(parent).unwrap());
        let [(thread, path)] = &children[..] else {
            panic!("{children:?}");
        };
        assert_eq!(thread, child);
        let said = shown(&items(path, true));
        assert_eq!(said.len(), 5, "{said:?}");
        assert!(said[0].starts_with("> child work"));
        // Its end is told to the parent's model, not to the user.
        let of_parent = chat(parent);
        assert_eq!(of_parent[0], "> one useagent");
        assert!(of_parent.iter().all(|said| !said.contains("notification")));
    }
}

#[test]
fn the_turns_of_a_thread_are_those_it_did_not_go_back_on() {
    let _home = home("0.180");
    let path = rollout_for_thread("01a2cc97-58bf-7bd1-854f-653d2e1a9207").unwrap();
    let known = codex_turns(&path).unwrap();
    let sent: Vec<_> = known.sent.iter().map(|(uuid, _)| uuid.as_str()).collect();
    assert_eq!(sent, ["our-one", "our-two", "our-five", "our-six"]);
    // The compaction was a turn too.
    assert_eq!(known.turns.len(), 5);
    let place = |turn: &String| known.turns.iter().position(|known| known == turn);
    let places: Vec<_> = known.sent.iter().map(|(_, turn)| place(turn)).collect();
    assert_eq!(places, [Some(0), Some(1), Some(2), Some(4)]);
}

#[test]
fn a_turn_that_ends_has_a_record_of_its_own() {
    let _home = home("0.142");
    let path = rollout_for_thread("01a2cc96-23cc-71c0-9a16-41c1c32b3b92").unwrap();
    let ends: Vec<_> = records(&path, false)
        .into_iter()
        .filter_map(|record| record.id)
        .collect();
    let turns = codex_turns(&path).unwrap().turns;
    let want: Vec<_> = turns
        .iter()
        .map(|turn| record_id(&turn_end(turn)))
        .collect();
    assert_eq!(ends, want);
}

#[test]
fn a_rollout_without_events_shows_what_the_model_has() {
    let said = |role: &str, text: &str| {
        let content = json!([{"type": "input_text", "text": text}]);
        row(
            "response_item",
            json!({"type": "message", "role": role, "content": content}),
        )
    };
    let mut rows = vec![
        said("user", "hi"),
        said(
            "user",
            "<environment_context>\n  <cwd>/p</cwd>\n</environment_context>",
        ),
        said("user", "# AGENTS.md instructions for /p\n\nBe brief."),
        said("developer", "rules"),
        json!({"type": "turn_context", "payload": {"model": "gpt-5-codex"}}),
        said("assistant", "OK"),
    ];
    let file = written(&rows);
    assert_eq!(shown(&items(file.path(), false)), ["> hi", "OK"]);
    let times = items(file.path(), false);
    let ConversationItem::AssistantText { timestamp, .. } = &times[1] else {
        panic!("{times:?}");
    };
    assert_eq!(timestamp.as_deref(), Some("2026-12-24T22:30:33.042Z"));

    // One that has them names what was said.
    rows.push(row(
        "event_msg",
        json!({"type": "user_message", "message": "more"}),
    ));
    let file = written(&rows);
    assert_eq!(shown(&items(file.path(), false)), ["> more"]);
}

#[test]
fn a_line_that_is_no_row_is_passed_over() {
    let _home = home("0.142");
    let path = rollout_for_thread("01a2cc96-23cc-71c0-9a16-41c1c32b3b92").unwrap();
    let whole = shown(&items(&path, false));
    let mut bytes = Vec::new();
    for line in std::fs::read(&path).unwrap().split(|byte| *byte == b'\n') {
        bytes.extend_from_slice(line);
        bytes.extend_from_slice(b"\r\n\r\n{not json\n\xff\xfe\n");
    }
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), bytes).unwrap();
    assert_eq!(shown(&items(file.path(), false)), whole);
}

#[test]
fn a_calls_arguments_are_its_input() {
    let ConversationItem::ToolUse {
        id, name, input, ..
    } = call(
        json!({"type": "function_call", "name": "shell", "call_id": "c1",
        "arguments": "{\"command\":\"ls\"}"}),
    )
    else {
        panic!("no call");
    };
    assert_eq!((id.as_str(), name.as_str()), ("c1", "shell"));
    assert_eq!(input, json!({"command": "ls"}));
}

#[test]
fn a_patch_names_its_files_however_it_is_wrapped() {
    let input = |payload: Value| match call(payload) {
        ConversationItem::ToolUse { input, .. } => input,
        other => panic!("{other:?}"),
    };
    let one = "*** Begin Patch\n*** Update File: app/user.rb\n@@\n-old\n+new\n*** End Patch";
    assert_eq!(
        input(json!({"type": "custom_tool_call", "name": "apply_patch", "input": one})),
        json!({"diff": one, "path": "app/user.rb"})
    );
    let two = "*** Begin Patch\n*** Add File: a.rs\n+x\n*** Delete File: b.rs\n*** End Patch";
    assert_eq!(
        input(json!({"type": "custom_tool_call", "name": "apply_patch", "input": two})),
        json!({"diff": two, "path": "a.rs", "paths": ["a.rs", "b.rs"]})
    );
    let wrapped = json!({ "input": one }).to_string();
    assert_eq!(
        input(json!({"type": "function_call", "name": "apply_patch", "arguments": wrapped})),
        json!({"diff": one, "path": "app/user.rb"})
    );
}

#[test]
fn an_output_is_shown_without_codexs_wrapping_and_says_if_it_failed() {
    let output = |output: Value| {
        let kind = "function_call_output";
        match call(json!({"type": kind, "call_id": "c", "output": output})) {
            ConversationItem::ToolResult {
                content, is_error, ..
            } => (content, is_error),
            other => panic!("{other:?}"),
        }
    };
    let is = |text: &str, failed: bool| (text.to_owned(), failed);
    assert_eq!(output(json!("done")), is("done", false));
    assert_eq!(
        output(json!({"content": "boom", "success": false})),
        is("boom", true)
    );
    let wrapped = |code: i64| {
        let metadata = json!({"exit_code": code, "duration_seconds": 0.0});
        json!(json!({"output": "Success.\n", "metadata": metadata}).to_string())
    };
    assert_eq!(output(wrapped(0)), is("Success.\n", false));
    assert_eq!(output(wrapped(1)), is("Success.\n", true));
    // Any other JSON is what the tool said.
    for said in [
        "{\"success\":false,\"reason\":\"no deploy yet\"}",
        "{\"text\":\"3 issues\",\"issues\":[1,2,3]}",
    ] {
        assert_eq!(output(json!(said)), is(said, false));
    }
}

/// The tool calls in the rollout at `path`, and what came of them.
fn tools_told(path: &Path) -> Vec<String> {
    let told = items(path, false)
        .into_iter()
        .filter_map(|item| match item {
            ConversationItem::ToolUse {
                id, name, input, ..
            } => Some(format!("{id} {name} {input}")),
            ConversationItem::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => Some(format!("{tool_use_id} {content:?} {is_error}")),
            _ => None,
        });
    told.collect()
}

/// What an older Codex wrote, and what it told of the same calls.
#[test]
fn a_tool_call_reads_as_it_was_told_live() {
    let asked = |name: &str, namespace: Option<&str>, id: &str, arguments: Value| {
        let mut call = json!({"type": "function_call", "name": name, "call_id": id,
            "arguments": arguments.to_string()});
        if let Some(namespace) = namespace {
            call["namespace"] = json!(namespace);
        }
        row("response_item", call)
    };
    let answered = |id: &str, output: Value| {
        let kind = "function_call_output";
        row(
            "response_item",
            json!({"type": kind, "call_id": id, "output": output}),
        )
    };
    let ran = |how: &str, said: &str| {
        json!(format!(
            "Chunk ID: 50a130\nWall time: 0.0001 seconds\nProcess {how}\n\
             Original token count: 2\nOutput:\n{said}"
        ))
    };
    let agents = Some("multi_agent_v1");
    let file = written(&[
        asked(
            "exec_command",
            None,
            "c1",
            json!({"cmd": "echo oops; exit 3"}),
        ),
        answered("c1", ran("exited with code 3", "oops\n")),
        asked("exec_command", None, "c2", json!({"cmd": "true"})),
        answered("c2", ran("exited with code 0", "")),
        // One that goes on beside another.
        asked(
            "exec_command",
            None,
            "c3",
            json!({"cmd": "slow", "yield_time_ms": 300}),
        ),
        answered("c3", ran("running with session ID 78414", "early\n")),
        asked("exec_command", None, "c4", json!({"cmd": "never ends"})),
        answered("c4", ran("running with session ID 7", "up\n")),
        asked(
            "write_stdin",
            None,
            "c5",
            json!({"session_id": 78414, "chars": ""}),
        ),
        answered("c5", ran("running with session ID 78414", "")),
        asked(
            "write_stdin",
            None,
            "c6",
            json!({"session_id": 78414, "chars": ""}),
        ),
        answered("c6", ran("exited with code 0", "late\n")),
        asked("list_agents", Some("mcp__workspacer"), "c7", json!({})),
        answered(
            "c7",
            json!([{"type": "input_text", "text": "Wall time: 0.0357 seconds\nOutput:"},
                {"type": "input_text", "text": "[]"}]),
        ),
        asked("spawn_agent", agents, "c8", json!({"message": "look"})),
        answered(
            "c8",
            json!("{\"agent_id\":\"kid\",\"nickname\":\"Parfit\"}"),
        ),
        asked("wait_agent", agents, "c9", json!({"targets": ["kid"]})),
        answered(
            "c9",
            json!("{\"status\":{\"kid\":{\"completed\":\"done\"}},\"timed_out\":false}"),
        ),
        asked("close_agent", agents, "c10", json!({"target": "kid"})),
        answered(
            "c10",
            json!("{\"previous_status\":{\"completed\":\"more\"}}"),
        ),
        // Older versions.
        asked(
            "shell",
            None,
            "c11",
            json!({"command": ["bash", "-lc", "ls"]}),
        ),
        answered(
            "c11",
            json!("Exit code: 1\nWall time: 0.1 seconds\nOutput:\nno"),
        ),
        asked("mcp__workspacer__list_agents", None, "c12", json!({})),
        answered("c12", json!("Wall time: 0.1 seconds\nOutput:\n[]")),
        row(
            "event_msg",
            json!({"type": "task_complete", "turn_id": "t"}),
        ),
        asked(
            "write_stdin",
            None,
            "c13",
            json!({"session_id": 7, "chars": ""}),
        ),
        answered("c13", ran("running with session ID 7", "up still\n")),
        row(
            "event_msg",
            json!({"type": "task_complete", "turn_id": "t"}),
        ),
    ]);
    assert_eq!(
        tools_told(file.path()),
        [
            r#"c1 shell {"command":"echo oops; exit 3"}"#,
            r#"c1 "oops\n" true"#,
            r#"c2 shell {"command":"true"}"#,
            r#"c2 "exit code 0" false"#,
            r#"c3 shell {"command":"slow"}"#,
            r#"c4 shell {"command":"never ends"}"#,
            r#"c3 "early\nlate\n" false"#,
            r#"c7 list_agents {}"#,
            r#"c7 "[]" false"#,
            r#"c8 Agent {"prompt":"look","receiverThreadIds":[],"tool":"spawnAgent"}"#,
            r#"c8 "kid: pendingInit" false"#,
            r#"c9 codex_agent {"receiverThreadIds":["kid"],"tool":"wait"}"#,
            r#"c9 "kid: completed — done" false"#,
            r#"c10 codex_agent {"receiverThreadIds":["kid"],"tool":"closeAgent"}"#,
            r#"c10 "kid: completed — more" false"#,
            r#"c11 shell {"command":"ls"}"#,
            r#"c11 "no" true"#,
            r#"c12 list_agents {}"#,
            r#"c12 "[]" false"#,
            r#"c4 "up\n" false"#,
            r#"c13 write_stdin {"chars":"","session_id":7}"#,
            r#"c13 "up still\n" false"#,
        ]
    );
}

/// What 0.180 wrote, and what it told of the same calls: its items, and not
/// what the model asked for and was answered.
#[test]
fn a_rollout_with_items_shows_those() {
    let call = |id: &str, name: &str, arguments: Value| {
        let call = json!({"type": "function_call", "name": name, "call_id": id,
            "arguments": arguments.to_string()});
        row("response_item", call)
    };
    let answer = |id: &str, kind: &str, output: &str| {
        let answer = json!({"type": kind, "call_id": id, "output": output});
        row("response_item", answer)
    };
    let output = |id: &str, output: &str| answer(id, "function_call_output", output);
    let item = |item: Value| row("event_msg", json!({"type": "item_completed", "item": item}));
    let ran = |id: &str, script: &str, said: &str, code: i32| {
        item(
            json!({"type": "CommandExecution", "id": id, "command": ["/bin/bash", "-lc", script],
            "status": if code == 0 { "completed" } else { "failed" },
            "aggregated_output": said, "exit_code": code}),
        )
    };
    let agent = |id: &str, tool: &str, state: Value| {
        item(
            json!({"type": "CollabAgentToolCall", "id": id, "tool": tool,
            "status": "completed", "receiver_thread_ids": ["kid"], "agents_states": {"kid": state}}),
        )
    };
    let goes_on = "Chunk ID: 1\nWall time: 0.3 seconds\nProcess running with session ID 7\n\
                   Original token count: 2\nOutput:\nearly\n";
    let ended = "Chunk ID: 2\nWall time: 1.2 seconds\nProcess exited with code 3\nOutput:\nlate\n";
    let patch = "apply_patch <<'EOF'\n*** Begin Patch\n*** Add File: b\n+one\n*** End Patch\nEOF";
    let script = json!({"type": "custom_tool_call", "name": "exec", "call_id": "s",
        "input": "await Promise.all([tools.exec_command({cmd: 'one'}), tools.exec_command({cmd: 'two'})])"});
    let rows = [
        item(json!({"type": "UserMessage", "id": "u", "client_id": "c",
            "content": [{"type": "text", "text": "hi"}]})),
        call(
            "c1",
            "exec_command",
            json!({"cmd": "echo early; sleep 2; echo late; exit 3"}),
        ),
        output("c1", goes_on),
        call("c2", "write_stdin", json!({"session_id": 7, "chars": ""})),
        call("c3", "view_image", json!({"path": "/w/p.png"})),
        item(json!({"type": "ImageView", "id": "c3", "path": "file:///w/p.png"})),
        output("c3", ""),
        ran(
            "c1",
            "echo early; sleep 2; echo late; exit 3",
            "early\nlate\n",
            3,
        ),
        output("c2", ended),
        call("c4", "exec_command", json!({"cmd": patch})),
        item(
            json!({"type": "FileChange", "id": "c4", "status": "completed", "changes": {
            "/w/b": {"type": "add", "content": "one\n"},
            "/w/c": {"type": "update", "unified_diff": "@@ -1 +1 @@", "move_path": "/w/d"}}}),
        ),
        output("c4", "Wall time: 0.0 seconds\nOutput:\nSuccess."),
        // A script has no item, and what it runs no call.
        row("response_item", script),
        ran("exec-2", "two", "2\n", 0),
        ran("exec-1", "one", "", 0),
        answer(
            "s",
            "custom_tool_call_output",
            "Script completed\nOutput:\n",
        ),
        item(
            json!({"type": "McpToolCall", "id": "exec-3", "server": "s", "tool": "look",
            "arguments": {"at": "it"}, "status": "failed",
            "result": {"content": [{"type": "text", "text": "no"}], "isError": true}}),
        ),
        call("c5", "spawn_agent", json!({"message": "dig"})),
        agent("c5", "spawn_agent", json!("pending_init")),
        output("c5", "{\"agent_id\":\"kid\"}"),
        call("c6", "wait_agent", json!({"targets": ["kid"]})),
        agent("c6", "wait", json!({"completed": "dug"})),
        output("c6", "{}"),
        item(json!({"type": "WebSearch", "id": "w", "query": "why"})),
        // It did not come to run.
        call("c7", "view_image", json!({"path": "/nowhere"})),
        output("c7", "unable to locate image"),
    ];
    let diff = r"one\n\n@@ -1 +1 @@\n\nMoved to: /w/d";
    let patched = [
        r#"c4 apply_patch {"changes":[{"diff":"one\n","kind":{"type":"add"},"path":"/w/b"},"#,
        r#"{"diff":"@@ -1 +1 @@\n\nMoved to: /w/d","kind":{"move_path":"/w/d","type":"update"},"#,
        &format!(r#""path":"/w/c"}}],"diff":"{diff}","path":"/w/b"}}"#),
    ];
    assert_eq!(
        tools_told(written(&rows).path()),
        [
            r#"c1 shell {"command":"echo early; sleep 2; echo late; exit 3"}"#,
            r#"c3 view_image {"path":"/w/p.png"}"#,
            r#"c3 "" false"#,
            r#"c1 "early\nlate\n" true"#,
            &patched.concat(),
            r#"c4 "Success. Updated the following files:\nA /w/b\nM /w/c" false"#,
            r#"exec-2 shell {"command":"two"}"#,
            r#"exec-2 "2\n" false"#,
            r#"exec-1 shell {"command":"one"}"#,
            r#"exec-1 "exit code 0" false"#,
            r#"exec-3 look {"at":"it"}"#,
            r#"exec-3 "no" true"#,
            r#"c5 Agent {"prompt":"dig","receiverThreadIds":[],"tool":"spawnAgent"}"#,
            r#"c5 "kid: pendingInit" false"#,
            r#"c6 codex_agent {"receiverThreadIds":["kid"],"tool":"wait"}"#,
            r#"c6 "kid: completed — dug" false"#,
            r#"w web_search {"query":"why"}"#,
            r#"w "" false"#,
            r#"c7 view_image {"path":"/nowhere"}"#,
            r#"c7 "unable to locate image" false"#,
        ]
    );
}

/// Before 0.160 the item of a command has only what it said after a pause, and
/// nothing of a refusal.
#[test]
fn what_an_item_lacks_of_an_output_is_what_the_model_was_answered() {
    let call = |id: &str, name: &str, arguments: Value| {
        let call = json!({"type": "function_call", "name": name, "call_id": id,
            "arguments": arguments.to_string()});
        row("response_item", call)
    };
    let output = |id: &str, output: &str| {
        let answer = json!({"type": "function_call_output", "call_id": id, "output": output});
        row("response_item", answer)
    };
    let ran = |id: &str, said: &str, status: &str| {
        let item = json!({"type": "CommandExecution", "id": id, "command": ["sh", "-c", id],
            "status": status, "aggregated_output": said, "exit_code": null});
        row("event_msg", json!({"type": "item_completed", "item": item}))
    };
    let exited = |said: &str| {
        format!("Chunk ID: 1\nWall time: 2.0 seconds\nProcess exited with code 0\nOutput:\n{said}")
    };
    let goes_on = "Chunk ID: 1\nWall time: 1.0 seconds\nProcess running with session ID 7\n\
                   Output:\none\n";
    let run = |id: &str| call(id, "exec_command", json!({"cmd": id}));
    let poll = |id: &str| call(id, "write_stdin", json!({"session_id": 7, "chars": ""}));
    let hi = json!({"type": "UserMessage", "id": "u", "content": [{"type": "text", "text": "hi"}]});
    let rows = [
        row("event_msg", json!({"type": "item_completed", "item": hi})),
        run("item first"),
        ran("item first", "two\n", "completed"),
        output("item first", &exited("one\ntwo\n")),
        run("output first"),
        output("output first", &exited("one\ntwo\n")),
        ran("output first", "two\n", "completed"),
        run("went on"),
        output("went on", goes_on),
        poll("p1"),
        ran("went on", "two\n", "completed"),
        output("p1", &exited("two\n")),
        run("refused"),
        ran("refused", "", "declined"),
        output("refused", "exec_command failed: rejected by user"),
        run("no item"),
        output("no item", "exec_command failed: rejected by user"),
        run("older"),
        output("older", "exec_command failed for `ls`: rejected by user"),
        // The model is answered less than it said.
        run("long"),
        ran("long", "one\ntwo\n", "completed"),
        output("long", &exited("two\n")),
        run("other"),
        ran("other", "two\n", "completed"),
        output("other", &exited("one\nthree\n")),
    ];
    let file = written(&rows);
    let all = r#""one\ntwo\n" false"#;
    assert_eq!(
        tools_told(file.path())
            .into_iter()
            .filter(|told| !told.contains(" shell "))
            .collect::<Vec<_>>(),
        [
            format!("item first {all}"),
            format!("output first {all}"),
            format!("went on {all}"),
            r#"refused "exec_command failed: rejected by user" true"#.to_owned(),
            r#"no item "exec_command failed: rejected by user" true"#.to_owned(),
            r#"older "exec_command failed for `ls`: rejected by user" true"#.to_owned(),
            format!("long {all}"),
            r#"other "two\n" false"#.to_owned(),
        ]
    );
}

#[test]
fn a_rollout_with_nothing_said_has_nothing_to_go_on_from() {
    let meta = row("session_meta", json!({"id": "t"}));
    let empty = written(std::slice::from_ref(&meta));
    assert!(!codex_says_anything(empty.path()).unwrap());
    let said = written(&[
        meta,
        row(
            "event_msg",
            json!({"type": "user_message", "message": "hi"}),
        ),
    ]);
    assert!(codex_says_anything(said.path()).unwrap());
    assert!(codex_says_anything(Path::new("/nowhere/rollout.jsonl")).is_err());
}

/// Nothing may be gone through for each two of a file's rows: this takes a
/// second then, and not minutes.
#[test]
fn a_rollout_of_many_rollbacks_is_read_in_little_time() {
    let before = worked();
    let event = |kind: &str, text: String| {
        row(
            "event_msg",
            json!({"type": kind, "message": text, "num_turns": 1}),
        )
    };
    let reply = |text: String| json!([{"type": "output_text", "text": text}]);
    let rows: Vec<Value> = (0..20_000)
        .flat_map(|turn| {
            [
                event("user_message", format!("question {turn}")),
                event("agent_message", format!("told {turn}")),
                row(
                    "response_item",
                    json!({"type": "message", "role": "assistant",
                        "content": reply(format!("said {turn}"))}),
                ),
                event("thread_rolled_back", String::new()),
                event("user_message", format!("instead {turn}")),
            ]
        })
        .collect();
    let file = written(&rows);
    let records = records(file.path(), false);
    let back = records.iter().map(|record| record.took_back.len());
    assert_eq!(back.sum::<usize>(), 20_000);
    let items = records.iter().map(|record| record.items.len());
    assert_eq!(items.sum::<usize>(), 20_000);
    assert_eq!(super::tests::items(file.path(), false).len(), 20_000);
    let took = worked() - before;
    assert!(took.as_secs() < 30, "{took:?}");
}

/// Reading on after each turn is to take as long in a long rollout as in a new one.
#[test]
fn what_is_behind_the_last_known_turn_is_read_without_what_is_before() {
    let turn = |nth: usize| {
        let id = format!("t{nth}");
        let event = |kind: &str, text: &str| {
            row(
                "event_msg",
                json!({"type": kind, "turn_id": id, "message": text}),
            )
        };
        let asked = json!({"type": "function_call", "name": "exec_command", "call_id": "c",
            "arguments": "{\"cmd\":\"ls\"}"});
        let said = json!({"type": "function_call_output", "call_id": "c",
            "output": format!("out {nth}")});
        vec![
            event("task_started", ""),
            event("user_message", &format!("do {nth}")),
            row("response_item", asked),
            row("response_item", said),
            event("agent_message", &format!("did {nth}")),
            event("task_complete", ""),
        ]
    };
    let mut rows = vec![row("session_meta", json!({"id": "th"}))];
    rows.extend((0..5).flat_map(turn));
    let file = written(&rows);
    let read = |tip: &str, has_earlier: bool| {
        let tip = record_id(&turn_end(tip));
        let mut it = Conversation::of(file.path(), Some(tip), has_earlier).unwrap();
        assert!(it.is_behind);
        let looked_at = it.parts[0].file.begins.len();
        let mut all = Vec::new();
        while let Some(turn) = it.next(usize::MAX).unwrap() {
            all.extend(turn.items.into_iter().map(|(item, _)| item));
        }
        (looked_at, shown(&all))
    };
    for (tip, left) in [("t4", 1), ("t3", 2), ("t1", 4)] {
        let (all, had) = read(tip, false);
        assert_eq!(all, 5);
        assert_eq!(read(tip, true), (left, had), "{tip}");
    }
    let (_, last) = read("t3", true);
    assert!(last.iter().any(|item| item.contains("do 4")), "{last:?}");
}
