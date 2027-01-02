//! The import of all earlier sessions' chats, over the routes.

use std::path::{Path as FilePath, PathBuf};

use serde_json::{json, Value};

use super::test_support::{get, post_json, request};
use super::*;
use crate::session::conversation::tests::Scratch;
use crate::session::{Provider, SessionMode, SessionState};
use crate::store::chats::ImportNote;
use crate::store::history::{copy_transcript, HistoryFacts};

/// The two databases and a Claude account, in a folder of their own.
struct Home {
    dir: Scratch,
    state: ApiState,
}

fn engine(dir: &Scratch) -> ApiState {
    let db_path = dir.0.join("state.db");
    let state = ApiState {
        store: SessionStore::new(),
        db: Db::open(&db_path).unwrap(),
        conv: ConversationStore::new(),
    };
    state.db.finish_deletes().unwrap();
    let chats = crate::store::chats::beside(&db_path);
    state.conv.save_chats_in(&chats, &state.db);
    state
}

impl Home {
    fn new() -> Self {
        let dir = Scratch::new();
        let state = engine(&dir);
        Self { dir, state }
    }

    /// The next engine, after this one was killed.
    fn restarted(self) -> Self {
        self.state.conv.close_chats_as_killed();
        let state = engine(&self.dir);
        Self { state, ..self }
    }

    /// The transcript of `id` in `project`, saying `words`.
    fn transcript(&self, project: &str, id: &str, words: &str) -> PathBuf {
        let path = self.dir.0.join(".claude/projects").join(project);
        std::fs::create_dir_all(&path).unwrap();
        let path = path.join(format!("{id}.jsonl"));
        write(&path, id, words);
        path
    }

    /// A stopped session that is in History only.
    fn session(&self, id: &str, transcript: Option<&FilePath>, prompts: u32) {
        let mut row = SessionState::new(id.into(), Some("/work".into()));
        row.mode = SessionMode::Stopped;
        row.user_prompts = prompts.into();
        row.first_prompt = (prompts > 0).then(|| format!("prompt of {id}"));
        row.config_root = Some(self.dir.0.join(".claude").to_string_lossy().into_owned());
        row.transcript_path = transcript.map(|path| path.to_string_lossy().into_owned());
        self.record(&row);
    }

    fn record(&self, row: &SessionState) {
        let facts = HistoryFacts::from_state(row);
        self.state.db.record_history(&[(facts, true)]).unwrap();
    }

    async fn status(&self) -> Value {
        self.ask(get("/chats/import")).await
    }

    async fn ask(&self, asked: axum::http::Request<axum::body::Body>) -> Value {
        let (status, body) = request(self.state.clone(), asked).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).unwrap()
    }

    /// Start it by hand and wait for its end.
    async fn import(&self) -> Value {
        self.ask(post_json("/chats/import", json!({}))).await;
        loop {
            let status = self.status().await;
            if status["running"] == false {
                return status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// Have it done as from time to time, and wait for its end.
    async fn look_through(&self) -> Value {
        let conv = &self.state.conv;
        conv.set_importing_all(true);
        conv.ask_for_import();
        while conv.importing_all() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        self.status().await
    }

    /// What was said in the chat, with whatever provider file is left.
    async fn said(&self, path: &str) -> Vec<String> {
        let reply = self
            .ask(get(&format!("/sessions/{path}/conversation")))
            .await;
        let items = reply["items"].as_array().unwrap().iter();
        items
            .map(|item| item["text"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn write(path: &FilePath, id: &str, words: &str) {
    let question = json!({"type":"user","uuid":format!("{id}-u"),"timestamp":"2026-10-07T10:00:00Z",
        "message":{"role":"user","content":format!("asked: {words}")}});
    let answer = json!({"type":"assistant","uuid":format!("{id}-a"),"parentUuid":format!("{id}-u"),
        "timestamp":"2026-10-07T10:00:05Z",
        "message":{"id":format!("m-{id}"),"role":"assistant","content":[{"type":"text","text":format!("answered: {words}")}]}});
    std::fs::write(path, format!("{question}\n{answer}\n")).unwrap();
}

fn both(words: &str) -> Vec<String> {
    vec![format!("asked: {words}"), format!("answered: {words}")]
}

fn counts(status: &Value) -> [u64; 4] {
    ["saved", "gone", "waiting"]
        .map(|key| status[key].as_u64().unwrap())
        .into_iter()
        .chain([status["failed"].as_array().unwrap().len() as u64])
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
}

#[tokio::test]
async fn every_earlier_session_gets_its_chat_or_is_told_to_have_none() {
    let home = Home::new();
    let here = home.transcript("-work", "here", "here");
    home.session("here", Some(&here), 1);
    let children = here.with_extension("").join("subagents");
    std::fs::create_dir_all(&children).unwrap();
    write(&children.join("agent-a1.jsonl"), "child", "the child");
    // Claude deleted its own; ours is left.
    let copied = home.transcript("-work", "copied", "from the copy");
    home.session("copied", Some(&copied), 1);
    let copy = copy_transcript(&home.state.db, "copied", "claude", &copied);
    copy.unwrap().expect("a copy");
    std::fs::remove_file(&copied).unwrap();
    // Its project's folder has another name now.
    let moved = home.dir.0.join(".claude/projects/-before/moved.jsonl");
    home.transcript("-after", "moved", "moved");
    home.session("moved", Some(&moved), 1);
    let gone = home.dir.0.join(".claude/projects/-work/gone.jsonl");
    home.session("gone", Some(&gone), 1);
    // None of these has a chat to wait for, or it is in no file.
    home.session("unused", None, 0);
    let mut pi = SessionState::new("pi".into(), Some("/work".into()));
    pi.provider = Provider::Pi;
    pi.mode = SessionMode::Stopped;
    pi.user_prompts = 1;
    home.record(&pi);
    let outside = home.transcript("-work", "outside", "in a terminal");
    assert_eq!(counts(&home.status().await), [0, 0, 4, 0]);

    crate::daemon::chat_import::spawn(
        home.state.store.clone(),
        home.state.conv.clone(),
        home.state.db.clone(),
    );
    let status = home.import().await;
    assert_eq!(counts(&status), [3, 1, 0, 0]);
    assert_eq!(status["gone_titles"], json!(["prompt of gone"]));
    assert!(!home.state.conv.has_saved("outside") && outside.exists());
    std::fs::remove_dir_all(home.dir.0.join(".claude")).unwrap();
    for (id, words) in [
        ("here", "here"),
        ("copied", "from the copy"),
        ("moved", "moved"),
    ] {
        assert_eq!(home.said(id).await, both(words), "{id}");
    }
    assert_eq!(home.said("here/subagents/a1").await, both("the child"));
    let page = |q: &str| {
        get(&format!(
            "/sessions/here/subagents/a1/conversation?limit=1{q}"
        ))
    };
    let end = home.ask(page("")).await;
    assert_eq!(end["items"][0]["text"], "answered: the child");
    let start = home
        .ask(page(&format!("&before={}", end["first_seq"])))
        .await;
    assert_eq!(start["items"][0]["text"], "asked: the child");
    assert_eq!(start["items"].as_array().unwrap().len(), 1);
    assert_eq!(start["before"], end["first_seq"]);
    let asked = home.ask(page("&kinds=user_message")).await;
    assert_eq!(asked["items"][0]["text"], "asked: the child");
    assert_eq!(asked["kinds"], json!(["user_message"]));
    let none = home.ask(page("&kinds=board")).await;
    assert_eq!((&none["items"], &none["seq"]), (&json!([]), &asked["seq"]));
    let found = home.ask(get("/search?q=answered")).await.to_string();
    for id in ["here", "copied", "moved"] {
        assert!(found.contains(&format!("\"{id}\"")), "{id}: {found}");
    }
    // Looked through again, nothing is lost with the files or there twice.
    assert_eq!(counts(&home.import().await), [3, 1, 0, 0]);
    assert_eq!(home.said("here").await, both("here"));
}

#[tokio::test]
async fn one_that_could_not_be_read_is_told_with_the_reason_and_tried_again_by_hand() {
    let home = Home::new();
    let transcript = home.transcript("-work", "late", "late");
    home.session("late", Some(&transcript), 1);
    let why = ImportNote::Failed("permission denied".into());
    home.state.conv.note_import("late", Some(why));
    let status = home.status().await;
    assert_eq!(counts(&status), [0, 0, 0, 1]);
    assert_eq!(
        status["failed"],
        json!([{"session_id": "late", "title": "prompt of late", "why": "permission denied"}])
    );
    crate::daemon::chat_import::spawn(
        home.state.store.clone(),
        home.state.conv.clone(),
        home.state.db.clone(),
    );
    assert_eq!(counts(&home.import().await), [1, 0, 0, 0]);
    assert_eq!(home.said("late").await, both("late"));
}

/// A Codex session's prompts are not counted, and its first is not kept.
#[tokio::test]
async fn codex_sessions_are_told_of_though_their_prompts_were_not_counted() {
    use crate::session::state::{TurnEnd, TurnOutcome};
    let home = Home::new();
    let _codex = crate::providers::codex_rollout::HomeInUse::new(&home.dir.0);
    let mine = uuid::Uuid::new_v4();
    let sessions = home.dir.0.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let thread = |n: u32| format!("01a2cc97-58bf-7bd1-854f-00000000000{n}");
    let row = |kind: &str, payload: Value| json!({ "timestamp": "2026-12-31T10:00:01.000Z", "type": kind, "payload": payload });
    let said = json!({ "type": "item_completed", "item":
        { "type": "UserMessage", "id": "one", "content": [{ "type": "text", "text": "one" }] } });
    let silent = json!({ "type": "task_started", "turn_id": "one" });
    for (n, says) in [(1, Some(said)), (2, Some(silent)), (3, None), (4, None)] {
        let id = format!("{mine}-{n}");
        let mut session = SessionState::new(id.clone(), Some("/work".into()));
        session.provider = Provider::Codex;
        session.mode = SessionMode::Stopped;
        session.last_turn = (n == 3).then_some(TurnEnd {
            outcome: TurnOutcome::Finished,
            reply: None,
            reason: None,
            at: 1,
        });
        home.record(&session);
        crate::providers::codex_rollout::record_thread(&id, &thread(n));
        if let Some(says) = says {
            let name = format!("rollout-2026-12-31T10-00-01-{}.jsonl", thread(n));
            let meta = row("session_meta", json!({ "id": thread(n) }));
            let rows = format!("{meta}\n{}\n", row("event_msg", says));
            std::fs::write(sessions.join(name), rows).unwrap();
        }
    }
    // The last one was never used: nothing is known of it, and nothing said.
    assert_eq!(counts(&home.status().await), [0, 0, 3, 0]);
    crate::daemon::chat_import::spawn(
        home.state.store.clone(),
        home.state.conv.clone(),
        home.state.db.clone(),
    );
    let status = home.import().await;
    assert_eq!(counts(&status), [1, 1, 0, 0]);
    let gone = status["gone_titles"][0].as_str().unwrap();
    assert!(gone.contains(" of 20"), "{gone}");
    assert_eq!(home.said(&format!("{mine}-1")).await, ["one"]);
    for n in 1..5 {
        crate::providers::codex_rollout::forget_thread(&format!("{mine}-{n}"));
    }
}

#[tokio::test]
async fn one_with_nothing_to_read_does_not_wait_for_ever() {
    let home = Home::new();
    let silent = home.transcript("-work", "silent", "");
    std::fs::write(&silent, "{\"type\":\"system\",\"subtype\":\"x\"}\n").unwrap();
    home.session("silent", Some(&silent), 1);
    // Codex compressed this one, and the file is broken.
    let _codex = crate::providers::codex_rollout::HomeInUse::new(&home.dir.0);
    let packed = home.dir.0.join("sessions/2026/12/31");
    std::fs::create_dir_all(&packed).unwrap();
    let name = "rollout-2026-12-31T10-00-00-01a2cc97-58bf-7bd1-854f-653d2e1a9299.jsonl";
    std::fs::write(packed.join(format!("{name}.zst")), "no such thing").unwrap();
    let mut row = SessionState::new("packed".into(), Some("/work".into()));
    row.provider = Provider::Codex;
    row.mode = SessionMode::Stopped;
    row.user_prompts = 1;
    row.transcript_path = Some(packed.join(name).to_string_lossy().into_owned());
    home.record(&row);
    // What an engine that was killed had unpacked.
    let unpacked = home.state.db.transcript_copies_dir().join("unpacked");
    std::fs::create_dir_all(&unpacked).unwrap();

    crate::daemon::chat_import::spawn(
        home.state.store.clone(),
        home.state.conv.clone(),
        home.state.db.clone(),
    );
    assert!(!unpacked.exists());
    for _ in 0..2 {
        let status = home.import().await;
        assert_eq!(counts(&status), [0, 0, 0, 2], "{status}");
        let why = |id: &str| {
            let mut failed = status["failed"].as_array().unwrap().iter();
            let one = failed.find(|one| one["session_id"] == id).unwrap();
            one["why"].as_str().unwrap().to_owned()
        };
        assert_eq!(
            why("silent"),
            "its transcript has nothing of a conversation"
        );
        assert!(why("packed").starts_with("its compressed file: "));
    }
    // Still an empty chat, no error, for who opens it.
    assert!(home.said("silent").await.is_empty());
}

/// The fork's own rollout is there, and the one it goes on from is compressed.
#[tokio::test]
async fn a_fork_whose_beginning_cannot_be_unpacked_is_tried_until_it_can() {
    use ruzstd::encoding::{compress_to_vec, CompressionLevel};
    let home = Home::new();
    let _codex = crate::providers::codex_rollout::HomeInUse::new(&home.dir.0);
    let sessions = home.dir.0.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let (first, fork) = (
        "01a2cc97-58bf-7bd1-854f-000000000001",
        "01a2cc97-58bf-7bd1-854f-000000000002",
    );
    let row = |kind: &str, payload: Value| json!({ "type": kind, "payload": payload });
    let says = |turn: &str| {
        let item = json!({ "type": "UserMessage", "id": format!("said-{turn}"), "content": [{ "type": "text", "text": turn }] });
        [
            json!({ "type": "task_started", "turn_id": turn }),
            json!({ "type": "item_completed", "item": item }),
            json!({ "type": "task_complete", "turn_id": turn }),
        ]
        .map(|payload| format!("{}\n", row("event_msg", payload)))
        .concat()
    };
    let meta = row("session_meta", json!({ "id": first }));
    let base = format!("{meta}\n{}", says("one"));
    let packed = sessions.join(format!("rollout-2026-12-31T10-00-00-{first}.jsonl.zst"));
    let whole = compress_to_vec(base.as_bytes(), CompressionLevel::Fastest);
    std::fs::write(&packed, &whole[..whole.len() / 2]).unwrap();
    let builds_on = json!({ "thread_id": first, "end_byte_offset": base.len() });
    let meta = row(
        "session_meta",
        json!({ "id": fork, "history_base": builds_on }),
    );
    let path = sessions.join(format!("rollout-2026-12-31T11-00-00-{fork}.jsonl"));
    std::fs::write(&path, format!("{meta}\n{}", says("two"))).unwrap();
    let mut session = SessionState::new("fork".into(), Some("/work".into()));
    session.provider = Provider::Codex;
    session.mode = SessionMode::Stopped;
    session.user_prompts = 1;
    session.transcript_path = Some(path.to_string_lossy().into_owned());
    home.record(&session);

    crate::daemon::chat_import::spawn(
        home.state.store.clone(),
        home.state.conv.clone(),
        home.state.db.clone(),
    );
    for _ in 0..2 {
        let status = home.look_through().await;
        assert_eq!(counts(&status), [0, 0, 0, 1], "{status}");
        let why = status["failed"][0]["why"].as_str().unwrap();
        let begins = "the conversation it was forked from: its compressed file: ";
        assert!(why.contains(begins), "{why}");
        // What it said itself is there all the same.
        assert_eq!(home.said("fork").await, ["two"]);
    }
    // It goes on without the rest, and says so.
    let (conv, db) = (&home.state.conv, &home.state.db);
    let state = Some(session.clone());
    crate::daemon::chat_import::bring_up_to_go_on(conv, db, ("fork", "codex"), state).await;
    std::fs::write(&path, format!("{meta}\n{}{}", says("two"), says("three"))).unwrap();
    let said = home.said("fork").await;
    assert!(said[1].starts_with("Some of what was said"), "{said:?}");
    assert_eq!([&said[0], &said[2]], ["two", "three"]);
    assert_eq!(counts(&home.look_through().await), [0, 0, 0, 1]);

    std::fs::write(&packed, whole).unwrap();
    assert_eq!(counts(&home.look_through().await), [1, 0, 0, 0]);
    assert_eq!(home.said("fork").await, ["one", "two", "three"]);

    // It goes on while its own is away, which may have more when it is back.
    std::fs::remove_file(&path).unwrap();
    assert!(!conv.may_lack("fork"));
    let state = Some(session.clone());
    crate::daemon::chat_import::bring_up_to_go_on(conv, db, ("fork", "codex"), state).await;
    assert!(conv.flush_chats(std::time::Duration::from_secs(60)));
    assert!(conv.may_lack("fork"));
    assert_eq!(home.said("fork").await, ["one", "two", "three"]);
    let rows = [says("two"), says("three"), says("four")].concat();
    std::fs::write(&path, format!("{meta}\n{rows}")).unwrap();
    assert_eq!(home.said("fork").await, ["one", "two", "three", "four"]);
    assert!(!conv.may_lack("fork"));

    // It went back in a terminal, and nothing was missing before.
    let back = json!({ "type": "thread_rolled_back", "num_turns": 1 });
    let back = row("event_msg", back);
    std::fs::write(&path, format!("{meta}\n{rows}{back}\n")).unwrap();
    for _ in 0..2 {
        assert_eq!(home.said("fork").await, ["one", "two", "three"]);
        assert!(!conv.may_lack("fork"));
    }
}

/// As one that ended the engine twice is.
#[tokio::test]
async fn a_subagents_file_that_is_left_out_is_told_of() {
    let home = Home::new();
    let parent = home.transcript("-work", "parent", "parent");
    home.session("parent", Some(&parent), 1);
    let children = parent.with_extension("").join("subagents");
    std::fs::create_dir_all(&children).unwrap();
    write(&children.join("agent-a1.jsonl"), "child", "the child");
    let key = crate::session::conversation::child_chat("parent", "a1");
    for _ in 0..2 {
        let mut writer = home.state.conv.hold_writer();
        writer.begin_reading(&key, 0, 2).unwrap();
    }
    crate::daemon::chat_import::spawn(
        home.state.store.clone(),
        home.state.conv.clone(),
        home.state.db.clone(),
    );
    for _ in 0..2 {
        let status = home.look_through().await;
        assert_eq!(counts(&status), [0, 0, 0, 1], "{status}");
        let why = status["failed"][0]["why"].as_str().unwrap();
        let begins = "the chat of its subagent a1: Workspacer stopped 2 times";
        assert!(why.starts_with(begins), "{why}");
        assert_eq!(home.said("parent").await, both("parent"));
    }
    // What goes on in the session itself is found all the same.
    let before = std::fs::read_to_string(&parent).unwrap();
    let more = json!({"type":"user","uuid":"more","parentUuid":"parent-a","timestamp":"2026-10-07T11:00:00Z",
        "message":{"role":"user","content":"a walnut from a terminal"}});
    std::fs::write(&parent, format!("{before}{more}\n")).unwrap();
    let reply = home.ask(get("/search?q=walnut")).await;
    assert_eq!(reply["results"][0]["session_id"], "parent", "{reply}");
    assert_eq!(counts(&home.look_through().await), [0, 0, 0, 1]);
    // By hand it is tried again.
    assert_eq!(counts(&home.import().await), [1, 0, 0, 0]);
    assert_eq!(home.said("parent/subagents/a1").await, both("the child"));
}

#[tokio::test]
async fn one_that_is_opened_does_not_wait_for_the_others() {
    let home = Home::new();
    let transcript = home.transcript("-work", "now", "now");
    home.session("now", Some(&transcript), 1);
    let found = home.ask(get("/search?q=anything")).await;
    assert_eq!(found["incomplete"]["importing"], true, "one waits");
    assert_eq!(home.said("now").await, both("now"));
    assert_eq!(counts(&home.status().await), [1, 0, 0, 0]);
    let found = home.ask(get("/search?q=anything")).await;
    assert_eq!(found["incomplete"], Value::Null, "nothing does");
    // It went on in a terminal since.
    let more = json!({"type":"user","uuid":"more","parentUuid":"now-a","timestamp":"2026-10-07T11:00:00Z",
        "message":{"role":"user","content":"and in a terminal"}});
    let before = std::fs::read_to_string(&transcript).unwrap();
    std::fs::write(&transcript, format!("{before}{more}\n")).unwrap();
    let mut all = both("now");
    all.push("and in a terminal".into());
    for _ in 0..2 {
        assert_eq!(home.said("now").await, all);
    }
}

/// Words that nobody read yet are in the files of sessions that go on outside
/// of Workspacer, and of subagents.
#[tokio::test]
async fn a_search_finds_what_was_said_in_the_files_since_they_were_read() {
    let home = Home::new();
    let found = async |words: &str| {
        let reply = home.ask(get(&format!("/search?q={words}"))).await;
        assert_eq!(reply["incomplete"], Value::Null, "{words}: {reply}");
        let hits = reply["results"].as_array().unwrap().iter();
        hits.map(|hit| (hit["session_id"].clone(), hit["agent_id"].clone()))
            .collect::<Vec<_>>()
    };
    let transcript = home.transcript("-work", "outside", "before");
    home.session("outside", Some(&transcript), 1);
    assert_eq!(home.said("outside").await, both("before"));
    write(&transcript, "outside", "before");
    let more = json!({"type":"user","uuid":"more","parentUuid":"outside-a","timestamp":"2026-10-07T11:00:00Z",
        "message":{"role":"user","content":"a walnut from a terminal"}});
    let before = std::fs::read_to_string(&transcript).unwrap();
    std::fs::write(&transcript, format!("{before}{more}\n")).unwrap();
    // This one runs.
    let parent = home.transcript("-work", "parent", "the parent");
    let mut state = SessionState::new("parent".into(), Some("/work".into()));
    state.transcript_path = Some(parent.to_string_lossy().into_owned());
    home.record(&state);
    let started = json!({"hook_event_name": "SessionStart", "session_id": "parent", "cwd": "/work", "transcript_path": parent});
    (home.state.store).ingest(serde_json::from_value(started).unwrap());
    (home.state.conv).open_chat("parent", "claude", Some("/work"), None);
    let children = parent.with_extension("").join("subagents");
    std::fs::create_dir_all(&children).unwrap();
    write(&children.join("agent-a1.jsonl"), "child", "a walnut below");

    let of = |session: &str, agent: Value| (json!(session), agent);
    let (child, outside) = (of("parent", json!("a1")), of("outside", Value::Null));
    assert_eq!(found("walnut%20below").await, [child.clone(), child]);
    assert_eq!(found("walnut%20terminal").await, [outside]);
    // Of a session that runs also at once, after a search just looked.
    write(&children.join("agent-a2.jsonl"), "next", "a walnut later");
    let next = of("parent", json!("a2"));
    assert_eq!(found("walnut%20later").await, [next.clone(), next]);
}

#[tokio::test]
async fn a_search_reads_a_file_again_that_could_not_be_read() {
    let home = Home::new();
    let transcript = home.transcript("-work", "outside", "before");
    home.session("outside", Some(&transcript), 1);
    assert_eq!(home.said("outside").await, both("before"));
    let why = ImportNote::Failed("permission denied".into());
    home.state.conv.note_import("outside", Some(why.clone()));
    let more = json!({"type":"user","uuid":"more","parentUuid":"outside-a","timestamp":"2026-10-07T11:00:00Z",
        "message":{"role":"user","content":"a walnut from a terminal"}});
    let before = std::fs::read_to_string(&transcript).unwrap();
    std::fs::write(&transcript, format!("{before}{more}\n")).unwrap();
    let reply = home.ask(get("/search?q=walnut")).await;
    assert_eq!(reply["results"][0]["session_id"], "outside", "{reply}");
    assert_eq!(counts(&home.status().await), [1, 0, 0, 0]);

    // One that stays as it is does not hold up every search.
    let conv = &home.state.conv;
    conv.note_import("outside", Some(why));
    let file = |length| Some((length, std::time::SystemTime::UNIX_EPOCH));
    assert!(conv.tries_again("outside", file(1)));
    assert!(!conv.tries_again("outside", file(1)));
    assert!(conv.tries_again("outside", file(2)) && conv.tries_again("outside", None));
    assert!(!conv.tries_again("outside", None) && conv.tries_again("other", None));
}

/// The transcripts had a line without words when they were read.
#[tokio::test]
async fn a_search_finds_the_first_words_of_a_chat_that_had_none_when_it_was_imported() {
    let mut home = Home::new();
    let silent = |id: &str, prompts| {
        let transcript = home.transcript("-work", id, "");
        std::fs::write(&transcript, "{\"type\":\"summary\"}\n").unwrap();
        home.session(id, Some(&transcript), prompts);
        transcript
    };
    let (used, unused) = (silent("used", 1), silent("unused", 0));
    assert!(home.said("used").await.is_empty());
    home = home.restarted();
    write(&used, "used", "a walnut");
    let found = async |home: &Home| {
        let reply = home.ask(get("/search?q=walnut")).await;
        reply["results"].as_array().unwrap().len()
    };
    assert_eq!(found(&home).await, 2);

    home = home.restarted();
    home.state.conv.set_importing_all(true);
    home.state.conv.set_importing_all(false);
    write(&unused, "unused", "a walnut too");
    assert_eq!(found(&home).await, 4);
}

/// The crash came before its own first words were on the disk.
#[tokio::test]
async fn a_subagents_chat_goes_with_a_session_that_has_none_of_its_own() {
    let home = Home::new();
    let parent = home.transcript("-work", "parent", "");
    std::fs::write(&parent, "{\"type\":\"summary\"}\n").unwrap();
    home.session("parent", Some(&parent), 1);
    let children = parent.with_extension("").join("subagents");
    std::fs::create_dir_all(&children).unwrap();
    write(&children.join("agent-a1.jsonl"), "child", "the child");
    let child = "/sessions/parent/subagents/a1/conversation";
    let asked = request(home.state.clone(), get("/sessions/parent/conversation")).await;
    assert_eq!(asked.0, StatusCode::OK);
    let asked = request(home.state.clone(), get(child)).await;
    assert_eq!(asked.0, StatusCode::OK);

    let deleted = home
        .ask(post_json("/sessions/parent/forget", json!({})))
        .await;
    assert_eq!(deleted["ok"], true);
    let asked = request(home.state.clone(), get(child)).await;
    assert_eq!(asked.0, StatusCode::NOT_FOUND);
}

/// The transcript is Claude's own, so it is there after a delete.
#[tokio::test]
async fn a_session_whose_delete_a_crash_cut_off_does_not_come_back_from_its_transcript() {
    let home = Home::new();
    for id in ["left", "used"] {
        let transcript = home.transcript("-work", id, id);
        home.session(id, Some(&transcript), 1);
        assert_eq!(home.said(id).await, both(id));
        home.state.db.begin_delete(id).unwrap();
        home.state.conv.delete_chat(id).finish().unwrap();
    }
    // An older engine went on with this one, which calls its delete off.
    let older = rusqlite::Connection::open(home.dir.0.join("state.db")).unwrap();
    let use_it = "UPDATE sessions SET last_event_at = last_event_at + 1 WHERE id = 'used'";
    assert_eq!(older.execute(use_it, []).unwrap(), 1);
    let home = home.restarted();
    crate::daemon::chat_import::spawn(
        home.state.store.clone(),
        home.state.conv.clone(),
        home.state.db.clone(),
    );
    assert_eq!(counts(&home.import().await), [1, 0, 0, 0]);
    assert!(!home.state.conv.has_saved("left"));
    assert_eq!(home.said("used").await, both("used"));
}

/// A delete and a resume at once: the one who resumes may be refused only after
/// it had the chat made from the transcript again.
#[tokio::test]
async fn a_deleted_chat_does_not_come_back_by_a_resume_that_is_refused() {
    let home = Home::new();
    let transcript = home.transcript("-work", "s", "walnut");
    home.session("s", Some(&transcript), 1);
    assert_eq!(home.said("s").await, both("walnut"));
    home.state.conv.delete_chat("s").finish().unwrap();
    let other = rusqlite::Connection::open(home.dir.0.join("state.db")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON execution_leases
                  BEGIN SELECT RAISE(ABORT, 'not now'); END";
    other.execute_batch(refuse).unwrap();
    let resume = json!({"provider": "claude", "cwd": home.dir.0, "session_id": "s", "resume": "s",
        "bin": std::env::current_exe().unwrap()});
    let (status, body) = request(
        home.state.clone(),
        post_json("/sessions/spawn-managed", resume),
    )
    .await;
    let why = String::from_utf8_lossy(&body);
    assert_eq!(status, StatusCode::CONFLICT, "{why}");
    assert!(!home.state.conv.has_saved("s"));
    assert!(home.said("s").await.is_empty());
}

/// Ten at once are two looks: the one that goes on, and one for all who asked
/// since it began.
#[tokio::test]
async fn a_search_that_waited_for_another_ones_look_does_not_look_again() {
    let home = Home::new();
    let transcript = home.transcript("-work", "s", "walnut");
    home.session("s", Some(&transcript), 1);
    let state = &home.state;
    state.conv.set_importing_all(true);
    state.conv.set_importing_all(false);
    let looked = state.conv.looked_for_search();
    let search = async || {
        let going_on = looked.lock().await;
        let (store, conv, db) = (state.store.clone(), state.conv.clone(), state.db.clone());
        let waits = tokio::spawn(async move {
            crate::daemon::chat_import::is_ready_to_search(&store, &conv, &db).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        (waits, going_on)
    };
    let (waits, mut next) = search().await;
    next.began = Some(std::time::Instant::now());
    drop(next);
    waits.await.unwrap();
    assert!(!state.conv.has_saved("s"));
    // One that began before it asked may have missed something.
    let (waits, next) = search().await;
    drop(next);
    waits.await.unwrap();
    assert!(state.conv.has_saved("s"));
}
