//! A saved chat over the routes: read with no live log, and deleted.

use std::path::{Path as FilePath, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::test_support::{get, post_json, request};
use super::*;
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
    state.db.finish_deletes().unwrap();
    let chats = crate::store::chats::beside(&db_path);
    state.conv.save_chats_in(&chats, &state.db);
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
    stopped_of(dir, &Provider::OpenCode, id, turns);
}

fn stopped_of(dir: &FilePath, provider: &Provider, id: &str, turns: usize) {
    let state = engine(dir);
    let mut row = SessionState::new(id.into(), Some("/work".into()));
    row.mode = SessionMode::Stopped;
    row.provider = provider.clone();
    let facts = crate::store::history::HistoryFacts::from_state(&row);
    state.db.record_history(&[(facts, true)]).unwrap();
    let chat = state.conv.load_chat(id);
    state
        .conv
        .open_chat(id, &provider.to_string(), Some("/work"), chat);
    for n in 1..=turns {
        let said = json!({"kind": "user_message", "text": format!("question {n} of {id}")});
        state.conv.push(id, vec![item(said)]);
        let said = json!({"kind": "assistant_text", "text": format!("answer {n} of {id}")});
        state.conv.push(id, vec![item(said)]);
    }
    state.conv.close_chats(false, LONG);
    drop(state);
    eventually("the writer let go of the file", || {
        !dir.join("chats.db-wal").exists()
    });
}

async fn read(state: &ApiState, uri: &str) -> Value {
    let (status, body) = request(state.clone(), get(uri)).await;
    assert_eq!(status, StatusCode::OK, "{uri}");
    serde_json::from_slice(&body).unwrap()
}

/// What the writer does by itself.
fn eventually(what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + LONG;
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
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
    let name = state.conv.idle_epoch("s").unwrap();
    assert_eq!(all["idle_epoch"], json!(name));

    let end = read(&state, "/sessions/s/conversation?limit=2").await;
    assert_eq!(texts(&end), ["question 10 of s", "answer 10 of s"]);
    assert_eq!(end["window_first_seq"], 19);
    let page = read(&state, "/sessions/s/conversation?limit=2&before=19").await;
    assert_eq!(texts(&page), ["question 9 of s", "answer 9 of s"]);
    assert_eq!(page["item_ids"], json!([17, 18]));
    let news = read(&state, "/sessions/s/conversation?since=19").await;
    assert_eq!(texts(&news), ["answer 10 of s"]);

    assert!(all["kinds"].is_null());
    let asked = "/sessions/s/conversation?kinds=user_message,hologram&limit=2";
    let asked = read(&state, asked).await;
    assert_eq!(texts(&asked), ["question 9 of s", "question 10 of s"]);
    assert_eq!(asked["kinds"], json!(["user_message", "hologram"]));
    assert_eq!(asked["window_first_seq"], 17);
    assert_eq!(
        (&asked["seq"], &asked["first_seq"]),
        (&json!(20), &json!(1))
    );
    let none = read(&state, "/sessions/s/conversation?kinds=board").await;
    assert_eq!((texts(&none).len(), &none["seq"]), (0, &json!(20)));
    assert!(none["window_first_seq"].is_null());
    let every = read(&state, "/sessions/s/conversation?kinds=").await;
    assert_eq!((texts(&every).len(), &every["kinds"]), (20, &Value::Null));
    let unknown = read(&state, "/sessions/nobody/conversation?kinds=board").await;
    assert_eq!(unknown["kinds"], json!(["board"]), "of no chat as well");

    let source = read(&state, "/sessions/s/conversation?summary_source=1").await;
    assert_eq!(source["throughSeq"], 20, "{source}");
    assert!(source.to_string().contains("answer 10 of s"), "{source}");

    let found = read(&state, "/sessions/s/find?q=question%203%20of").await;
    assert!(found.to_string().contains("question 3 of s"), "{found}");
    for _ in 0..2 {
        // The second time from what is kept of the first.
        let found = read(&state, "/search?q=answer%207%20of").await;
        let hit = &found["results"][0];
        assert_eq!(hit["session_id"], "s", "{found}");
        assert_eq!(hit["provider"], "opencode", "who it is resumed with");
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
    let state = engine(&dir);
    assert!(!state.conv.has_saved("s"));
    assert!(state.db.history_row("s").unwrap().is_none());
}

#[tokio::test]
async fn chats_are_in_history_again_when_the_session_database_was_lost() {
    let dir = folder();
    stopped(&dir, "s", 2);
    stopped(&dir, "deleted", 2);
    // Nothing was said in this one, so History never had it.
    let state = engine(&dir);
    state.conv.open_chat("unused", "opencode", None, None);
    let trouble = json!({"kind": "assistant_text", "text": "⚠️ Error: it did not start\n"});
    state.conv.push("unused", vec![item(trouble)]);
    state.conv.close_chats(false, LONG);
    assert_eq!(delete(&engine(&dir), "deleted").await, StatusCode::OK);
    let before = engine(&dir).db.history_row("s").unwrap().unwrap();

    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.join(format!("state.db{end}")));
    }
    for _ in 0..2 {
        let state = engine(&dir);
        let history = read(&state, "/history").await;
        let rows = history["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{history}");
        let row = &rows[0];
        assert_eq!(row["session_id"], "s");
        assert_eq!(
            (&row["cwd"], &row["provider"]),
            (&json!("/work"), &json!("opencode"))
        );
        assert_eq!(row["first_prompt"], "question 1 of s");
        assert_eq!(row["user_prompts"], 2);
        assert_eq!(row["transport_assumed"], true);
        assert!(!row["ended_at"].is_null());
        assert!((row["last_event_at"].as_i64().unwrap() - before.last_event_at).abs() < 60);
    }
    // Deleted from there like any other.
    assert_eq!(delete(&engine(&dir), "s").await, StatusCode::OK);
    let history = read(&engine(&dir), "/history").await;
    assert_eq!(history["sessions"], json!([]));
}

#[tokio::test]
async fn a_delete_the_chats_refuse_keeps_the_session_in_history() {
    let dir = folder();
    stopped(&dir, "s", 2);
    let state = engine(&dir);
    let refuse = |refuse: bool| {
        let sql = format!("PRAGMA query_only = {refuse}");
        let writer = state.conv.hold_writer();
        writer.connection().execute_batch(&sql).unwrap();
    };
    refuse(true);
    let forget = post_json("/sessions/s/forget", json!({}));
    let (status, why) = request(state.clone(), forget).await;
    let why = String::from_utf8(why).unwrap();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(why.contains("its saved chat"), "{why}");
    let chat = read(&state, "/sessions/s/conversation").await;
    assert_eq!(texts(&chat).len(), 4);
    assert!(state.db.history_row("s").unwrap().is_some());
    assert!(state.db.deleted_sessions().unwrap().is_empty());
    refuse(false);
    assert_eq!(delete(&state, "s").await, StatusCode::OK);
    assert!(!state.conv.has_saved("s"));
}

/// Every reader of the chat `id` is told that it cannot be read.
async fn no_reader_gets_it(state: &ApiState, id: &str) {
    let of = |rest: &str| format!("/sessions/{id}/{rest}");
    let handoff = post_json(&of("handoff"), json!({ "no_persist": true }));
    for (what, asked) in [
        ("conversation", get(&of("conversation"))),
        ("summary", get(&of("conversation?summary_source=1"))),
        ("transcript", get(&of("transcript"))),
        ("find", get(&of("find?q=answer"))),
        ("handoff", handoff),
    ] {
        let (status, why) = request(state.clone(), asked).await;
        let why = String::from_utf8(why).unwrap();
        // A handoff that was not written leaves nothing in doubt.
        let wanted = match what {
            "handoff" => StatusCode::UNPROCESSABLE_ENTITY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        assert_eq!(status, wanted, "{what} of {id}: {why}");
        assert!(why.contains("cannot be read"), "{what} of {id}: {why}");
    }
}

#[tokio::test]
async fn no_reader_takes_a_chat_in_a_file_that_does_not_open_for_an_empty_one() {
    let dir = folder();
    let agents = [Provider::OpenCode, Provider::Claude, Provider::Codex];
    for provider in &agents {
        stopped_of(&dir, provider, &format!("s-{provider}"), 3);
    }
    let conn = rusqlite::Connection::open(dir.join("chats.db")).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    drop(conn);
    let state = engine(&dir);
    let why = state.conv.chats_unavailable().unwrap().to_owned();
    for provider in &agents {
        no_reader_gets_it(&state, &format!("s-{provider}")).await;
    }
    let found = read(&state, "/search?q=answer").await;
    assert_eq!(found["results"], json!([]));
    assert_eq!(found["incomplete"]["problem"], json!(why));
    // A session that never had one there is empty as before.
    assert!(texts(&read(&state, "/sessions/other/conversation").await).is_empty());
}

#[tokio::test]
async fn a_chat_that_cannot_be_read_is_an_error_and_not_an_empty_one() {
    let dir = folder();
    stopped(&dir, "s", 400);
    let chats = dir.join("chats.db");
    let conn = rusqlite::Connection::open(&chats).unwrap();
    eventually("all of it is in the file", || {
        let sql = "PRAGMA wal_checkpoint(TRUNCATE)";
        conn.query_row(sql, [], |r| r.get(0)) == Ok(0)
    });
    drop(conn);
    let mut bytes = std::fs::read(&chats).unwrap();
    let words = b"question 200 of s";
    let at = memchr::memmem::find(&bytes, words).unwrap() / 4096 * 4096;
    bytes[at..at + 4096].fill(0);
    std::fs::write(&chats, bytes).unwrap();
    let state = engine(&dir);
    no_reader_gets_it(&state, "s").await;
    let end = read(&state, "/sessions/s/conversation?limit=10").await;
    assert_eq!(texts(&end).len(), 10, "what can be read is");

    // No try will ever delete it, so the session goes and the rest is said.
    let forget = post_json("/sessions/s/forget", json!({}));
    let (status, reply) = request(state.clone(), forget).await;
    assert_eq!(status, StatusCode::OK);
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert!(reply["chat_left"].is_string(), "{reply}");
    for state in [state, engine(&dir)] {
        let gone = read(&state, "/sessions/s/conversation").await;
        assert!(texts(&gone).is_empty());
        assert!(state.db.history_row("s").unwrap().is_none());
    }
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
    eventually("it is out of the file", || {
        let bytes = std::fs::read(dir.join("chats.db")).unwrap();
        state.db.deleted_sessions().unwrap().is_empty()
            && memchr::memmem::find(&bytes, b"of s").is_none()
    });
}

#[tokio::test]
async fn a_delete_cut_off_after_the_chat_leaves_no_session_with_an_empty_one() {
    let dir = folder();
    stopped(&dir, "s", 1);
    stopped(&dir, "used", 1);
    let state = engine(&dir);
    state.db.begin_delete("s").unwrap();
    state.conv.delete_chat("s").finish().unwrap();
    // This one goes on under an engine that does not finish deletes.
    state.db.begin_delete("used").unwrap();
    let older = rusqlite::Connection::open(dir.join("state.db")).unwrap();
    let use_it = "UPDATE sessions SET last_event_at = last_event_at + 1 WHERE id = 'used'";
    assert_eq!(older.execute(use_it, []).unwrap(), 1);
    drop(state);
    for _ in 0..2 {
        let state = engine(&dir);
        assert!(state.db.history_row("s").unwrap().is_none());
        assert!(state.db.history_row("used").unwrap().is_some());
        assert!(state.conv.has_saved("used"));
    }
}

#[tokio::test]
async fn a_delete_that_cannot_reach_the_row_leaves_the_chat() {
    let dir = folder();
    stopped(&dir, "s", 2);
    let state = engine(&dir);
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON begun_deletes
        BEGIN SELECT RAISE(ABORT, 'no'); END";
    let other = rusqlite::Connection::open(dir.join("state.db")).unwrap();
    other.execute_batch(refuse).unwrap();
    assert_eq!(delete(&state, "s").await, StatusCode::INTERNAL_SERVER_ERROR);
    let chat = read(&state, "/sessions/s/conversation").await;
    assert_eq!(texts(&chat).len(), 4);
    other.execute_batch("DROP TRIGGER refuse").unwrap();
    assert_eq!(delete(&state, "s").await, StatusCode::OK);
    assert!(!state.conv.has_saved("s"));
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
    // Not shown as one in which nothing was said.
    let (status, why) = request(state.clone(), get("/sessions/s/conversation")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let why = String::from_utf8(why).unwrap();
    assert!(why.contains("cannot be read now"), "{why}");
    let forget = post_json("/sessions/s/forget", json!({}));
    let (status, reply) = request(state.clone(), forget).await;
    assert_eq!(status, StatusCode::OK);
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    let why = reply["chat_left"].as_str().unwrap();
    assert!(why.contains("could not be opened"), "{why}");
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
    assert_eq!(
        state.conv.whole_chat("kept").unwrap().unwrap().items.len(),
        4
    );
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
        assert_eq!(state.conv.whole_chat(id).unwrap().unwrap().items.len(), 4);
    }
}
