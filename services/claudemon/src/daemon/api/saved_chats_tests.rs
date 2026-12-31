//! A saved chat over the routes: read with no live log, and deleted.

use std::path::{Path as FilePath, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::test_support::{get, post_json, request};
use super::*;
use crate::daemon::delete_noted_chats;
use crate::session::conversation::ConversationItem;
use crate::session::{Provider, SessionMode, SessionState};

const LONG: Duration = Duration::from_secs(20);

/// An engine on the two databases beside each other in a folder of their own.
fn engine(dir: &FilePath) -> ApiState {
    let db_path = dir.join("state.db");
    let state = ApiState {
        store: SessionStore::new(),
        db: Db::open(&db_path).unwrap(),
        conv: ConversationStore::new(),
    };
    let chats = crate::store::chats::beside(&db_path);
    state.conv.save_chats_in(&chats);
    delete_noted_chats(&state.conv, &state.db);
    state.conv.restore_reactions(state.db.reactions());
    state
}

fn folder() -> PathBuf {
    let dir = crate::testtmp::dir().join(format!("saved-chats-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn item(value: Value) -> ConversationItem {
    serde_json::from_value(value).unwrap()
}

/// A session with `turns` turns that ran and stopped, as an earlier engine
/// leaves it: a history row and a saved chat.
fn stopped(dir: &FilePath, id: &str, turns: usize) {
    let state = engine(dir);
    let mut row = SessionState::new(id.into(), Some("/work".into()));
    row.mode = SessionMode::Stopped;
    row.provider = Provider::OpenCode;
    let facts = crate::store::history::HistoryFacts::from_state(&row);
    state.db.record_history(&[(facts, true)]).unwrap();
    state
        .conv
        .open_chat(id, "opencode", state.conv.load_chat(id));
    for n in 1..=turns {
        let said = json!({"kind": "user_message", "text": format!("question {n} of {id}")});
        state.conv.push(id, vec![item(said)]);
        let said = json!({"kind": "assistant_text", "text": format!("answer {n} of {id}")});
        state.conv.push(id, vec![item(said)]);
    }
    state.conv.close_chats(false, LONG);
}

async fn read(state: &ApiState, uri: &str) -> Value {
    let (status, body) = request(state.clone(), get(uri)).await;
    assert_eq!(status, StatusCode::OK, "{uri}");
    serde_json::from_slice(&body).unwrap()
}

async fn delete(state: &ApiState, id: &str) -> StatusCode {
    let uri = format!("/sessions/{id}/forget");
    request(state.clone(), post_json(&uri, json!({}))).await.0
}

fn texts(reply: &Value) -> Vec<&str> {
    let items = reply["items"].as_array().unwrap().iter();
    items.map(|item| item["text"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_saved_chat_is_read_in_every_way_with_no_agent_and_no_log() {
    let dir = folder();
    stopped(&dir, "s", 10);
    let state = engine(&dir);

    let all = read(&state, "/sessions/s/conversation").await;
    assert_eq!(texts(&all).len(), 20);
    assert_eq!((&all["seq"], &all["first_seq"]), (&json!(20), &json!(1)));
    assert!(all["epoch"].is_null(), "there is no live log");
    let name = state.conv.idle_epoch(&state.store, "s").unwrap();
    assert_eq!(all["idle_epoch"], json!(name));

    let end = read(&state, "/sessions/s/conversation?limit=2").await;
    assert_eq!(texts(&end), ["question 10 of s", "answer 10 of s"]);
    assert_eq!(end["window_first_seq"], 19);
    let page = read(&state, "/sessions/s/conversation?limit=2&before=19").await;
    assert_eq!(texts(&page), ["question 9 of s", "answer 9 of s"]);
    assert_eq!(page["item_ids"], json!([17, 18]));
    let news = read(&state, "/sessions/s/conversation?since=19").await;
    assert_eq!(texts(&news), ["answer 10 of s"]);

    let source = read(&state, "/sessions/s/conversation?summary_source=1").await;
    assert_eq!(source["throughSeq"], 20, "{source}");
    assert!(source.to_string().contains("answer 10 of s"), "{source}");

    let found = read(&state, "/sessions/s/find?q=question%203%20of").await;
    assert!(found.to_string().contains("question 3 of s"), "{found}");
    for _ in 0..2 {
        // The second time from what is kept of the first.
        let found = read(&state, "/search?q=answer%207%20of").await;
        assert_eq!(found["results"][0]["session_id"], "s", "{found}");
    }
    let handoff = post_json("/sessions/s/handoff", json!({ "no_persist": true }));
    let (status, brief) = request(state.clone(), handoff).await;
    let brief = String::from_utf8(brief).unwrap();
    assert!(
        status.is_success() && brief.contains("answer 10 of s"),
        "{brief}"
    );

    let answer = all["items"][1]["message_id"].as_str().unwrap();
    let react = json!({ "by": "user", "messageId": answer, "emoji": "👍" });
    let (status, said) = request(state.clone(), post_json("/sessions/s/react", react)).await;
    assert!(status.is_success(), "{}", String::from_utf8_lossy(&said));
    let all = read(&engine(&dir), "/sessions/s/conversation").await;
    assert!(all.to_string().contains("👍"), "{all}");
}

#[tokio::test]
async fn deleting_a_session_deletes_its_chat_and_no_other() {
    let dir = folder();
    stopped(&dir, "gone", 3);
    stopped(&dir, "kept", 3);
    let state = engine(&dir);
    assert_eq!(delete(&state, "gone").await, StatusCode::OK);
    assert!(state.db.deleted_sessions().unwrap().is_empty());
    for state in [state, engine(&dir)] {
        let gone = read(&state, "/sessions/gone/conversation").await;
        assert!(texts(&gone).is_empty());
        let kept = read(&state, "/sessions/kept/conversation").await;
        assert_eq!(texts(&kept).len(), 6);
        assert_eq!(delete(&state, "gone").await, StatusCode::NOT_FOUND);
    }
    let bytes = std::fs::read(dir.join("chats.db")).unwrap();
    assert!(memchr::memmem::find(&bytes, b"of gone").is_none());
}

#[tokio::test]
async fn a_chat_whose_history_row_is_lost_can_still_be_deleted() {
    let dir = folder();
    stopped(&dir, "s", 1);
    std::fs::remove_file(dir.join("state.db")).unwrap();
    let state = engine(&dir);
    assert!(state.conv.has_saved("s"));
    assert_eq!(delete(&state, "s").await, StatusCode::OK);
    assert!(!engine(&dir).conv.has_saved("s"));
}

#[tokio::test]
async fn a_delete_cut_off_between_the_two_databases_is_finished_at_the_next_start() {
    let dir = folder();
    stopped(&dir, "s", 1);
    let state = engine(&dir);
    state.db.forget_history("s").unwrap();
    assert!(state.conv.has_saved("s"));
    drop(state);
    let state = engine(&dir);
    assert!(!state.conv.has_saved("s"));
    assert!(state.db.deleted_sessions().unwrap().is_empty());
}

#[tokio::test]
async fn a_delete_the_chats_refuse_is_done_later() {
    let dir = folder();
    stopped(&dir, "s", 1);
    let chats = dir.join("chats.db");
    let aside = dir.join("aside");
    std::fs::rename(&chats, &aside).unwrap();
    std::fs::write(&chats, "damaged").unwrap();
    let state = engine(&dir);
    assert_eq!(delete(&state, "s").await, StatusCode::OK);
    assert_eq!(state.db.deleted_sessions().unwrap(), ["s"]);
    drop(state);
    std::fs::rename(&aside, &chats).unwrap();
    assert!(!engine(&dir).conv.has_saved("s"));
}

/// Going back to an engine that knows nothing of saved chats: it opens the
/// same `state.db` by its version, never opens `chats.db`, and what it deletes
/// is deleted once this engine is back.
#[tokio::test]
async fn what_an_older_engine_deletes_is_deleted_on_return_and_the_rest_is_there() {
    let dir = folder();
    stopped(&dir, "gone", 2);
    stopped(&dir, "kept", 2);
    let chats = std::fs::read(dir.join("chats.db")).unwrap();
    {
        // The older engine's delete, statement by statement.
        let older = rusqlite::Connection::open(dir.join("state.db")).unwrap();
        let version: i64 = older
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 8, "the version every engine since v0.170 opens");
        for table in ["events", "decisions", "reactions"] {
            older
                .execute(
                    &format!("DELETE FROM {table} WHERE session_id = 'gone'"),
                    [],
                )
                .unwrap();
        }
        let gone = older.execute("DELETE FROM sessions WHERE id = 'gone'", []);
        assert_eq!(gone.unwrap(), 1);
    }
    assert_eq!(std::fs::read(dir.join("chats.db")).unwrap(), chats);
    let state = engine(&dir);
    assert!(!state.conv.has_saved("gone"));
    assert_eq!(state.conv.whole_chat("kept").unwrap().items.len(), 4);
}

#[tokio::test]
async fn a_new_state_db_deletes_no_chat() {
    let dir = folder();
    stopped(&dir, "a", 2);
    stopped(&dir, "b", 2);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.join(format!("state.db{end}")));
    }
    let state = engine(&dir);
    for id in ["a", "b"] {
        assert_eq!(state.conv.whole_chat(id).unwrap().items.len(), 4);
    }
}
