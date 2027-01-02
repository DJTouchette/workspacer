//! The files an agent changed, over the route.

use serde_json::{json, Value};

use super::super::test_support::{get, request, test_state};
use super::*;
use crate::session::conversation::changed_files::{folder_items, Changed};
use crate::session::conversation::{ConversationItem, FileChange};
use crate::session::{Provider, SessionMode, SessionState};

const AT: &str = "2026-10-07T10:00:00Z";

fn item(value: Value) -> ConversationItem {
    serde_json::from_value(value).unwrap()
}

fn user(text: &str) -> ConversationItem {
    item(json!({"kind": "user_message", "text": text, "timestamp": AT}))
}

fn call(id: &str, path: &str) -> ConversationItem {
    item(json!({"kind": "tool_use", "id": id, "name": "Edit",
        "input": {"file_path": path, "old_string": "a", "new_string": "b"}, "timestamp": AT}))
}

fn result(id: &str) -> ConversationItem {
    item(
        json!({"kind": "tool_result", "tool_use_id": id, "content": "done",
        "is_error": false, "timestamp": AT}),
    )
}

fn live(state: &ApiState, id: &str) {
    state.store.register_managed(id, "/work", Provider::Codex);
}

async fn ask(state: &ApiState, asked: &str) -> Value {
    let uri = format!("/sessions/{}", asked.replacen(' ', "/changed-files?", 1));
    let (status, body) = request(state.clone(), get(&uri)).await;
    let body = String::from_utf8(body).unwrap();
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn paths(reply: &Value) -> Vec<&str> {
    let files = reply["files"].as_array().unwrap().iter();
    files.map(|file| file["path"].as_str().unwrap()).collect()
}

/// Two turns: a tool's file in each, and a command's in the first.
fn two_turns(state: &ApiState) {
    live(state, "s");
    state.conv.push("s", vec![user("one")]); // 1
    state.conv.push("s", vec![call("c1", "/work/a.txt")]); // 2
    state.conv.push("s", vec![result("c1")]); // 3, 4
    let by_command = Changed::new("/work/built.txt", FileChange::Added);
    let by_command = folder_items(vec![by_command], true, Some(AT.into()));
    state.conv.put_beside("s", by_command); // 5
    state.conv.push("s", vec![user("two")]); // 6
    state.conv.push("s", vec![call("c2", "/work/b.txt")]); // 7
    state.conv.push("s", vec![result("c2")]); // 8, 9
}

#[tokio::test]
async fn a_live_chat_says_who_changed_what_and_when() {
    let state = test_state();
    two_turns(&state);
    let all = ask(&state, "s ").await;
    let files = json!([
        {"path": "/work/a.txt", "change": "modified", "via": "tool", "item": 4, "turn": 1,
            "tool_use_id": "c1", "timestamp": AT},
        {"path": "/work/built.txt", "change": "added", "via": "folder", "shared": true,
            "item": 5, "turn": 1, "timestamp": AT},
        {"path": "/work/b.txt", "change": "modified", "via": "tool", "item": 9, "turn": 6,
            "tool_use_id": "c2", "timestamp": AT},
    ]);
    assert_eq!(all["files"], files, "{all:#}");
    let (_, epoch) = state.conv.position("s").unwrap();
    assert_eq!(all["session_id"], "s");
    assert_eq!((&all["seq"], &all["first_seq"]), (&json!(9), &json!(1)));
    assert_eq!((&all["epoch"], &all["more"]), (&json!(epoch), &json!(0)));
    assert!(all.get("older_omitted").is_none(), "{all:#}");
}

#[tokio::test]
async fn a_part_of_a_chat_and_the_newest_few() {
    let state = test_state();
    two_turns(&state);
    let first = ask(&state, "s before=6").await;
    assert_eq!(paths(&first), ["/work/a.txt", "/work/built.txt"]);
    let second = ask(&state, "s since=5").await;
    assert_eq!(paths(&second), ["/work/b.txt"]);
    // A result counts where it came, whenever its call was.
    let late = ask(&state, "s since=2&before=5").await;
    assert_eq!(paths(&late), ["/work/a.txt"]);
    assert_eq!(late["files"][0]["turn"], 1);
    assert_eq!(paths(&ask(&state, "s since=9").await), [""; 0]);
    assert_eq!(paths(&ask(&state, "s since=900").await), [""; 0]);
    assert_eq!(paths(&ask(&state, "s before=1").await), [""; 0]);

    let newest = ask(&state, "s limit=1").await;
    assert_eq!(paths(&newest), ["/work/b.txt"]);
    assert_eq!(newest["more"], 2);
    assert_eq!(ask(&state, "s limit=0").await["more"], 2, "at least one");
    assert_eq!(paths(&ask(&state, "s limit=99999").await).len(), 3);
}

#[tokio::test]
async fn nobody_has_no_files_and_a_bad_name_is_refused() {
    let state = test_state();
    let none = ask(&state, "nobody ").await;
    assert_eq!(none["files"], json!([]));
    assert_eq!((&none["seq"], &none["more"]), (&json!(0), &json!(0)));
    assert!(none["commands"]["checked"].is_null(), "{none:#}");
    live(&state, "quiet");
    assert_eq!(ask(&state, "quiet ").await["files"], json!([]));
    for bad in ["a%20b", "..%2Fx"] {
        let uri = format!("/sessions/{bad}/changed-files");
        let (status, _) = request(state.clone(), get(&uri)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let uri = "/sessions/s/changed-files?since=x";
    let (status, _) = request(state, get(uri)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// What follows from a call is an item of its own, so these are three each.
#[tokio::test]
async fn a_chat_of_many_pages_is_read_as_far_as_is_needed() {
    let state = test_state();
    live(&state, "s");
    state.conv.push("s", vec![user("one")]);
    state.conv.push("s", vec![call("long", "/work/long.txt")]);
    for n in 0..900 {
        let id = format!("c{n}");
        let path = format!("/work/{n}.txt");
        state.conv.push("s", vec![call(&id, &path), result(&id)]);
    }
    let seq = state.conv.position("s").unwrap().0;
    assert!(seq > 2 * PAGE as u64);
    state.conv.push("s", vec![result("long")]);
    let all = ask(&state, "s limit=1000").await;
    assert_eq!(paths(&all).len(), 901);
    assert_eq!(all["files"][900]["path"], "/work/long.txt");
    let files = all["files"].as_array().unwrap();
    assert!(files.iter().all(|file| file["turn"] == 1));
    // Its turn began some pages before the part that is asked for.
    let last = ask(&state, &format!("s since={seq}")).await;
    assert_eq!(paths(&last), ["/work/long.txt"]);
    assert_eq!(last["files"][0]["turn"], 1);
    // The default.
    let newest = ask(&state, "s ").await;
    assert_eq!(paths(&newest).len(), 100);
    assert_eq!(newest["more"], 801);
}

#[tokio::test]
async fn whether_commands_are_in_it_is_said() {
    let state = test_state();
    two_turns(&state);
    let commands = |reply: Value| reply["commands"].clone();
    let old = commands(ask(&state, "s ").await);
    assert!(old["checked"].is_null(), "{old}");
    assert!(old["reason"].as_str().unwrap().contains("not known"));

    let dir = tempfile::tempdir().unwrap();
    let checkpoints = state.store.checkpoints().clone();
    crate::session::checkpoints::spawn(state.store.clone(), state.conv.clone());
    let cwd = dir.path().to_str().unwrap();
    state.store.register_managed("t", cwd, Provider::Codex);
    let keep = crate::session::PendingWrite::Keep;
    let _ = state
        .store
        .set_managed_mode("t", SessionMode::Responding, keep);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while commands(ask(&state, "t ").await)["reason"] != "not a git repository" {
        assert!(std::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(commands(ask(&state, "t ").await)["checked"], false);

    checkpoints.set_settings_source(std::sync::Arc::new(|| {
        crate::session::checkpoints::CheckpointSettings {
            enabled: false,
            ..Default::default()
        }
    }));
    let off = json!({"checked": false, "reason": "turn checkpoints are off"});
    assert_eq!(commands(ask(&state, "s ").await), off);
}

/// A session from before chats were saved, of which only Claude's file tells.
#[tokio::test]
async fn a_stopped_chat_is_read_from_its_transcript() {
    let state = test_state();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".claude");
    let folder = root.join("projects/-work");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("old.jsonl");
    let asked = json!({"type": "user", "uuid": "u1", "timestamp": "2026-10-07T10:00:00Z",
        "message": {"role": "user", "content": "edit it"}});
    let calls = json!({"type": "assistant", "uuid": "a1", "parentUuid": "u1",
    "timestamp": "2026-10-07T10:00:05Z", "message": {"id": "m1", "role": "assistant",
    "content": [
        {"type": "tool_use", "id": "t1", "name": "Edit",
            "input": {"file_path": "/work/a.txt", "old_string": "a", "new_string": "b"}},
        {"type": "tool_use", "id": "t2", "name": "Write",
            "input": {"file_path": "/work/no.txt", "content": "x"}},
    ]}});
    let results = json!({"type": "user", "uuid": "u2", "parentUuid": "a1",
    "timestamp": "2026-10-07T10:00:06Z", "message": {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": "t1", "content": "updated"},
        {"type": "tool_result", "tool_use_id": "t2", "content": "denied", "is_error": true},
    ]}});
    std::fs::write(&path, format!("{asked}\n{calls}\n{results}\n")).unwrap();
    let mut row = SessionState::new("old".into(), Some("/work".into()));
    row.mode = SessionMode::Stopped;
    row.user_prompts = 1;
    row.config_root = Some(root.to_string_lossy().into_owned());
    row.transcript_path = Some(path.to_string_lossy().into_owned());
    let facts = crate::store::history::HistoryFacts::from_state(&row);
    state.db.record_history(&[(facts, true)]).unwrap();

    let old = ask(&state, "old ").await;
    assert_eq!(paths(&old), ["/work/a.txt"], "{old:#}");
    let file = &old["files"][0];
    assert_eq!((&file["via"], &file["turn"]), (&json!("tool"), &json!(1)));
    assert_eq!(file["timestamp"], "2026-10-07T10:00:06Z");
    assert!(old["commands"]["checked"].is_null(), "{old:#}");
}
