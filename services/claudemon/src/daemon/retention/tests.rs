//! On real stores, with the clock that the chats are older than set back in
//! the file.

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use rusqlite::{params, Connection};

use super::*;
use crate::daemon::api::ApiState;
use crate::session::conversation::retention::Host;
use crate::session::conversation::ConversationItem;
use crate::session::{Provider, SessionState};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const LONG: Duration = Duration::from_secs(20);
const OUTPUT: &str = "what the tool put out";

struct Engine {
    me: Retention,
    dir: tempfile::TempDir,
}

fn item(value: Value) -> ConversationItem {
    serde_json::from_value(value).unwrap()
}

fn said(n: usize, id: &str) -> Vec<ConversationItem> {
    let call = format!("call-{n}");
    vec![
        item(json!({"kind": "user_message", "text": format!("question {n} of {id}")})),
        item(json!({"kind": "tool_use", "name": "Bash", "id": call,
            "input": {"command": "ls", "script": "x".repeat(5000)}})),
        item(
            json!({"kind": "tool_result", "tool_use_id": call, "content": OUTPUT.repeat(500), "is_error": false}),
        ),
        item(
            json!({"kind": "tool_use", "name": "mcp__workspacer__publish_board",
            "id": format!("b{call}"), "input": {"html": "b".repeat(5000)}}),
        ),
        item(
            json!({"kind": "tool_result", "tool_use_id": format!("b{call}"),
            "content": format!("board {}", "b".repeat(5000)), "is_error": false}),
        ),
        item(json!({"kind": "assistant_text", "text": format!("answer {n} of {id}")})),
    ]
}

fn seen(policy: Policy) -> Agreement {
    Agreement {
        policy,
        confirmed: true,
    }
}

impl Engine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            me: open(dir.path()),
            dir,
        }
    }

    /// The same files, in another engine.
    fn again(self) -> Self {
        self.me.conv.close_chats(false, LONG);
        Self {
            me: open(self.dir.path()),
            dir: self.dir,
        }
    }

    fn sql(&self, of: &str) -> Connection {
        let conn = Connection::open(self.dir.path().join(of)).unwrap();
        conn.busy_timeout(LONG).unwrap();
        conn
    }

    /// A session of `days` ago that stopped.
    fn chat(&self, id: &str, provider: Provider, days: i64) {
        self.say(id, provider);
        self.set_back(id, days);
    }

    fn say(&self, id: &str, provider: Provider) {
        let me = &self.me;
        let mut row = SessionState::new(id.into(), Some("/work".into()));
        row.mode = SessionMode::Stopped;
        row.provider = provider;
        row.thread_name = Some(format!("title of {id}"));
        let facts = crate::store::history::HistoryFacts::from_state(&row);
        me.db.record_history(&[(facts, true)]).unwrap();
        let chat = me.conv.load_chat(id);
        let provider = row.provider.to_string();
        me.conv.open_chat(id, &provider, Some("/work"), chat);
        for n in 1..=3 {
            me.conv.push(id, said(n, id));
        }
        assert!(me.conv.flush_chats(LONG));
        me.conv.forget(id);
    }

    fn set_back(&self, id: &str, days: i64) {
        let at = now_ms() - days * DAY_MS;
        (self.sql("chats.db"))
            .execute(
                "UPDATE chats SET created_at = ?2, updated_at = ?2 WHERE session_id = ?1",
                params![id, at],
            )
            .unwrap();
        (self.sql("state.db"))
            .execute(
                "UPDATE sessions SET created_at = ?2, last_event_at = ?2 WHERE id = ?1",
                params![id, at / 1000],
            )
            .unwrap();
    }

    fn text(&self, id: &str) -> String {
        let of = "SELECT group_concat(body, char(10)) FROM items i JOIN chats c ON c.rowid = i.chat
                   WHERE c.session_id = ?1";
        (self.sql("chats.db"))
            .query_row(of, [id], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .unwrap_or_default()
    }

    fn saved(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .me
            .conv
            .looker()
            .unwrap()
            .ages()
            .unwrap()
            .into_iter()
            .map(|age| age.session_id)
            .collect();
        ids.sort();
        ids
    }

    async fn agree(&self, policy: Policy) {
        self.agree_as(policy, true).await;
    }

    async fn agree_as(&self, policy: Policy, confirmed: bool) {
        let agreement = Agreement { policy, confirmed };
        let response = post_agree(State(self.me.clone()), Json(agreement)).await;
        assert!(response.status().is_success());
    }

    async fn is_done(&self) {
        let deadline = Instant::now() + LONG;
        while self.me.conv.keeper().asked.load(Ordering::Relaxed) {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn backed_up(&self, folder: &Path) -> LastBackup {
        let folder = folder.to_owned();
        let response = post_backup(State(self.me.clone()), Json(BackupInto { folder })).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        self.is_done().await;
        self.me.conv.keeper().told().last_backup.clone().unwrap()
    }

    async fn imported(&self, path: &str) -> LastImport {
        let path = path.into();
        let response = post_import(State(self.me.clone()), Json(ImportFrom { path })).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        self.is_done().await;
        self.me.conv.keeper().told().last_import.clone().unwrap()
    }
}

fn open(dir: &Path) -> Retention {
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
    state.conv.keeper().set_brought_up();
    Retention::from_ref(&state)
}

fn keep(days: u32) -> Policy {
    Policy {
        keep_days: Some(days),
        tool_output_days: None,
        backup_to: None,
    }
}

const PROVIDERS: [Provider; 5] = [
    Provider::Claude,
    Provider::Codex,
    Provider::OpenCode,
    Provider::Pi,
    Provider::Copilot,
];

#[tokio::test]
async fn old_chats_of_every_provider_go_as_from_history_and_no_other() {
    let engine = Engine::new();
    for (n, provider) in PROVIDERS.into_iter().enumerate() {
        engine.chat(&format!("old-{n}"), provider.clone(), 40);
        engine.chat(&format!("young-{n}"), provider, 10);
    }
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.saved().len(), 10, "nobody chose a number");
    let counts = engine.me.preview(&keep(30)).await.unwrap();
    assert_eq!(counts, json!({"chats": 5, "tool_outputs": 0, "saved": 10}));
    let same_output = Policy {
        keep_days: Some(20),
        ..Policy::default()
    };
    let counts = engine.me.preview(&same_output).await.unwrap();
    assert_eq!(counts["tool_outputs"], 0, "that goes anyhow");
    engine.agree(keep(30)).await;
    assert_eq!(engine.me.status().await["work"]["what"], "expiry");
    assert!(engine.me.pass(false).await.unwrap());
    let young: Vec<String> = (0..5).map(|n| format!("young-{n}")).collect();
    assert_eq!(engine.saved(), young);
    for n in 0..5 {
        assert!(engine
            .me
            .db
            .history_row(&format!("old-{n}"))
            .unwrap()
            .is_none());
    }
    let told = engine.me.status().await;
    assert_eq!(told["last"]["chats"], 5, "{told}");
    let engine = engine.again();
    assert_eq!(engine.saved(), young);
}

#[tokio::test]
async fn whoever_is_used_stays() {
    let engine = Engine::new();
    let ids = [
        "resting", "touched", "logged", "failed", "free", "new", "unsent",
    ];
    for id in ids {
        engine.chat(id, Provider::OpenCode, if id == "new" { 1 } else { 99 });
    }
    let me = &engine.me;
    engine
        .sql("state.db")
        .execute(
            "UPDATE sessions SET stop_reason = 'idle' WHERE id = 'resting'",
            [],
        )
        .unwrap();
    me.conv.keeper().touch("touched");
    let way = me.store.unsent().of("unsent");
    way.begins(false);
    way.add(Some("message".into()), "not in the chat yet", || None);
    let chat = me.conv.load_chat("logged");
    me.conv.open_chat("logged", "opencode", Some("/work"), chat);
    me.conv
        .note_import("failed", Some(ImportNote::Failed("unreadable".into())));
    engine.agree(keep(30)).await;
    assert!(me.pass(true).await.unwrap());
    let left = ["failed", "logged", "new", "resting", "touched", "unsent"];
    assert_eq!(engine.saved(), left);
    assert!(!may_go(&me.store, &me.conv, &me.db, "unsent", now_ms()).unwrap());
    way.got("message");
    assert!(me.pass(true).await.unwrap());
    assert_eq!(engine.saved(), left[..5]);
}

/// A hub that has the settings.
#[derive(Default)]
struct Hub {
    wish: Mutex<Option<Policy>>,
    wanted: Mutex<Option<HashSet<String>>>,
    me: Mutex<Option<Retention>>,
    asked: Mutex<Vec<String>>,
    /// Somebody opens the chat right before it is deleted.
    opens: bool,
    /// This one cannot be deleted.
    stuck: &'static str,
}

impl Host for Hub {
    fn wish(&self) -> Result<Policy, String> {
        (self.wish.lock().unwrap().clone()).ok_or_else(|| "the settings cannot be read".into())
    }

    fn wanted(&self) -> BoxFuture<'_, Result<HashSet<String>>> {
        let wanted = self.wanted.lock().unwrap().clone();
        Box::pin(async move { wanted.context("the sidebar is not there") })
    }

    fn delete<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Result<bool>> {
        self.asked.lock().unwrap().push(session.into());
        let me = self.me.lock().unwrap().clone().unwrap();
        if self.opens {
            me.conv.keeper().touch(session);
        }
        let stuck = session == self.stuck;
        Box::pin(async move {
            ensure!(!stuck, "a file of it cannot be removed");
            me.forget(session).await
        })
    }
}

fn hosted(engine: &Engine, hub: Hub) -> Arc<Hub> {
    let hub = Arc::new(hub);
    *hub.me.lock().unwrap() = Some(engine.me.clone());
    let keeper = engine.me.conv.keeper();
    keeper.set_up(engine.dir.path().join("agent-shims"), true);
    keeper.set_host(hub.clone());
    hub
}

#[tokio::test]
async fn nothing_goes_when_the_settings_or_who_is_wanted_cannot_be_known() {
    let engine = Engine::new();
    engine.chat("old", Provider::Codex, 99);
    engine.chat("open", Provider::Codex, 99);
    engine.chat("young", Provider::Codex, 9);
    engine.agree(keep(30)).await;
    engine.me.conv.keeper().set_up("/nowhere".into(), true);
    let why = engine.me.pass(true).await.unwrap_err();
    assert!(why.to_string().contains("still starting"), "{why}");
    let hub = hosted(&engine, Hub::default());
    let why = engine.me.pass(true).await.unwrap_err();
    assert!(why.to_string().contains("cannot be read"), "{why}");
    *hub.wish.lock().unwrap() = Some(keep(30));
    let why = engine.me.pass(true).await.unwrap_err();
    assert!(format!("{why:#}").contains("sidebar"), "{why}");
    assert_eq!(engine.saved().len(), 3);
    *hub.wanted.lock().unwrap() = Some(HashSet::from(["open".into()]));
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.saved(), ["open", "young"]);
    assert_eq!(*hub.asked.lock().unwrap(), ["old"]);
}

#[tokio::test]
async fn an_edited_file_deletes_nothing_by_itself() {
    let engine = Engine::new();
    engine.chat("old", Provider::Pi, 99);
    engine.chat("young", Provider::Pi, 1);
    let hub = hosted(&engine, Hub::default());
    *hub.wanted.lock().unwrap() = Some(HashSet::new());
    *hub.wish.lock().unwrap() = Some(keep(2));
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.saved().len(), 2);
    let status = engine.me.status().await;
    assert_eq!(status["unconfirmed"], true);
    assert!(status["policy"]["keep_days"].is_null(), "{status}");
    engine.agree(keep(2)).await;
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.saved(), ["young"]);
    assert_eq!(engine.me.status().await["unconfirmed"], false);
}

#[tokio::test]
async fn a_chat_that_is_opened_while_it_is_deleted_stays() {
    let engine = Engine::new();
    engine.chat("old", Provider::Copilot, 99);
    engine.chat("young", Provider::Copilot, 1);
    let hub = Hub {
        opens: true,
        ..Hub::default()
    };
    let hub = hosted(&engine, hub);
    *hub.wanted.lock().unwrap() = Some(HashSet::new());
    *hub.wish.lock().unwrap() = Some(keep(30));
    engine.agree(keep(30)).await;
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(*hub.asked.lock().unwrap(), ["old"]);
    assert_eq!(engine.saved(), ["old", "young"]);
    assert!(engine.text("old").contains(OUTPUT));
}

#[tokio::test]
async fn tool_output_goes_what_was_said_and_cards_stay_and_it_does_not_come_back() {
    let engine = Engine::new();
    for (n, provider) in PROVIDERS.into_iter().enumerate() {
        engine.chat(&format!("s{n}"), provider, 100);
    }
    engine.chat("young", Provider::Claude, 10);
    let trim = Policy {
        tool_output_days: Some(89),
        ..Policy::default()
    };
    engine.agree(trim).await;
    assert!(engine.me.pass(true).await.unwrap());
    for n in 0..5 {
        let text = engine.text(&format!("s{n}"));
        assert!(
            !text.contains(OUTPUT) && !text.contains(&"x".repeat(1000)),
            "{text}"
        );
        for kept in [
            "question 3 of",
            "answer 3 of",
            "\"ls\"",
            "removed",
            &"b".repeat(5000),
        ] {
            assert!(text.contains(kept), "{kept}");
        }
    }
    assert!(engine.text("young").contains(OUTPUT));
    let before = engine.text("s0");
    assert_eq!(engine.me.status().await["last"]["tool_outputs"], 5);
    // Another look finds nothing to do, and another engine no more than that.
    engine.me.conv.keeper().told().last = None;
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.me.status().await["last"], Value::Null);
    let engine = engine.again();
    assert_eq!(engine.text("s0"), before);
    // The disk does not have it either.
    engine.me.conv.close_chats(false, LONG);
    for file in ["chats.db", "chats.db-wal"] {
        let bytes = std::fs::read(engine.dir.path().join(file)).unwrap_or_default();
        let count = |needle: &[u8]| {
            bytes
                .windows(needle.len())
                .filter(|at| *at == needle)
                .count()
        };
        assert!(count(OUTPUT.as_bytes()) <= 3 * 500, "only the young chat's");
    }
}

#[tokio::test]
async fn a_backup_brings_every_chat_back_once() {
    let engine = Engine::new();
    for (n, provider) in PROVIDERS.into_iter().enumerate() {
        engine.chat(&format!("s{n}"), provider, 40);
    }
    // Something only a later version knows.
    engine
        .sql("chats.db")
        .execute("UPDATE items SET kind = 'from_the_future' WHERE id = 1", [])
        .unwrap();
    let engine = engine.again();
    let texts: Vec<String> = (0..5).map(|n| engine.text(&format!("s{n}"))).collect();
    let folder = tempfile::tempdir().unwrap();
    let made = engine.backed_up(folder.path()).await;
    assert_eq!((made.chats, made.problem), (5, None));
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);

    let found = engine.imported(&made.path).await;
    assert_eq!(
        (found.added, found.there, found.failed),
        (0, 5, 0),
        "{found:?}"
    );
    for id in ["s1", "s3"] {
        assert!(engine.me.forget(id).await.unwrap());
    }
    let found = engine.imported(&made.path).await;
    assert_eq!(
        (found.added, found.there, found.failed),
        (2, 3, 0),
        "{found:?}"
    );
    let same = |engine: &Engine| {
        for (n, text) in texts.iter().enumerate() {
            assert_eq!(engine.text(&format!("s{n}")), *text, "s{n}");
        }
        let row = engine.me.db.history_row("s1").unwrap().unwrap();
        assert_eq!(row.title.as_deref(), Some("title of s1"));
    };
    same(&engine);
    // They are not the ones that were deleted, and as old as their return.
    let engine = engine.again();
    same(&engine);
    engine.agree(keep(30)).await;
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.saved(), ["s1", "s3"]);

    // On another computer.
    let other = Engine::new();
    let found = other.imported(&made.path).await;
    assert_eq!((found.added, found.failed), (5, 0), "{found:?}");
    same(&other);
    // What is no backup changes nothing.
    let odd = folder.path().join("odd.db");
    std::fs::write(&odd, "hello").unwrap();
    let found = other.imported(&odd.display().to_string()).await;
    assert!(found.problem.is_some());
    let mut cut = std::fs::read(&made.path).unwrap();
    cut.truncate(cut.len() / 2);
    std::fs::write(&odd, cut).unwrap();
    let found = Engine::new().imported(&odd.display().to_string()).await;
    assert!(found.problem.is_some() && found.added == 0, "{found:?}");
}

#[tokio::test]
async fn no_chat_expires_without_the_backup_the_user_wants() {
    let engine = Engine::new();
    for n in 0..4 {
        engine.chat(&format!("old-{n}"), Provider::Codex, 99);
    }
    engine.chat("young", Provider::Codex, 1);
    let folder = tempfile::tempdir().unwrap();
    let gone = folder.path().join("gone");
    let with = |folder: &Path| Policy {
        backup_to: Some(folder.to_owned()),
        ..keep(30)
    };
    engine.agree(with(&gone)).await;
    let why = engine.me.pass(true).await.unwrap_err();
    assert!(format!("{why:#}").contains("is not there"), "{why:#}");
    assert_eq!(engine.saved().len(), 5);
    assert!(engine.me.status().await["last_backup"]["problem"].is_string());
    std::fs::create_dir(&gone).unwrap();
    engine.agree(with(&gone)).await;
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.saved(), ["young"]);
    let made = engine.me.conv.keeper().told().last_backup.clone().unwrap();
    assert_eq!((made.chats, made.problem), (4, None));
    assert_eq!(engine.imported(&made.path).await.added, 4);
}

#[tokio::test]
async fn a_file_from_a_killed_engine_is_removed_and_nothing_else() {
    let engine = Engine::new();
    engine.chat("s", Provider::Codex, 1);
    let folder = tempfile::tempdir().unwrap();
    let left = folder.path().join("a.db.partial");
    std::fs::write(&left, "half").unwrap();
    std::fs::write(folder.path().join("mine.partial"), "mine").unwrap();
    let note = left.display().to_string();
    engine
        .me
        .conv
        .set_retention_setting(PARTIAL, Some(&note))
        .unwrap();
    engine.me.drop_partial().unwrap();
    assert!(!left.exists() && folder.path().join("mine.partial").exists());
    let other = folder.path().join("other.db");
    std::fs::write(&other, "a whole one").unwrap();
    let note = other.display().to_string();
    (engine.me.conv)
        .set_retention_setting(PARTIAL, Some(&note))
        .unwrap();
    engine.me.drop_partial().unwrap();
    assert!(other.exists());
}

#[tokio::test]
async fn one_chat_that_cannot_be_deleted_holds_up_no_other() {
    let engine = Engine::new();
    for (id, days) in [("stuck", 99), ("old", 98), ("output", 95), ("young", 1)] {
        engine.chat(id, Provider::Codex, days);
    }
    let folder = tempfile::tempdir().unwrap();
    let policy = Policy {
        keep_days: Some(97),
        tool_output_days: Some(89),
        backup_to: Some(folder.path().to_owned()),
    };
    let hub = Hub {
        stuck: "stuck",
        ..Hub::default()
    };
    let hub = hosted(&engine, hub);
    *hub.wanted.lock().unwrap() = Some(HashSet::new());
    *hub.wish.lock().unwrap() = Some(policy.clone());
    engine.agree(policy).await;
    // The second time there is no other backup, and it is said again.
    for _ in 0..2 {
        let why = engine.me.pass(true).await.unwrap_err();
        assert!(format!("{why:#}").contains("cannot be removed"), "{why:#}");
        assert_eq!(engine.saved(), ["output", "stuck", "young"]);
        assert!(!engine.text("output").contains(OUTPUT));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    }
    assert_eq!(*hub.asked.lock().unwrap(), ["stuck", "old", "stuck"]);
}

#[tokio::test]
async fn a_shorter_period_waits_for_the_import_of_earlier_chats() {
    let engine = Engine::new();
    engine.chat("old", Provider::Codex, 99);
    let me = &engine.me;
    me.conv.set_importing_all(true);
    let asked = post_preview(State(me.clone()), Json(keep(30))).await;
    assert_eq!(asked.status(), StatusCode::CONFLICT);
    let asked = post_agree(State(me.clone()), Json(seen(keep(30)))).await;
    assert_eq!(asked.status(), StatusCode::CONFLICT);
    // Longer is no question.
    let asked = post_agree(
        State(me.clone()),
        Json(seen(Policy {
            tool_output_days: None,
            ..Policy::default()
        })),
    )
    .await;
    assert!(asked.status().is_success());
    me.conv.set_importing_all(false);
    engine.agree(keep(30)).await;
}

#[tokio::test]
async fn a_damaged_chat_is_left_out_of_a_backup_and_stays() {
    let engine = Engine::new();
    for id in ["bad", "good"] {
        engine.chat(id, Provider::Pi, 99);
    }
    engine.chat("young", Provider::Pi, 1);
    engine
        .sql("chats.db")
        .execute(
            "UPDATE items SET body = x'ff' WHERE id = 1
                AND chat = (SELECT rowid FROM chats WHERE session_id = 'bad')",
            [],
        )
        .unwrap();
    let folder = tempfile::tempdir().unwrap();
    engine
        .agree(Policy {
            backup_to: Some(folder.path().to_owned()),
            ..keep(30)
        })
        .await;
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.saved(), ["bad", "young"]);
    let made = engine.me.conv.keeper().told().last_backup.clone().unwrap();
    assert_eq!((made.chats, made.failed, made.problem), (1, 1, None));
    let other = Engine::new();
    assert_eq!(other.imported(&made.path).await.added, 1);
    assert_eq!(other.saved(), ["good"]);

    // Days later it is the only one that is due, and keeps nobody else.
    let yesterday = |kept: &mut Settings, _| kept.backed_up_at = 0;
    engine.me.conv.change_retention(yesterday).unwrap();
    engine.chat("output", Provider::Pi, 20);
    let agreed = engine.agree(Policy {
        backup_to: Some(folder.path().to_owned()),
        tool_output_days: Some(10),
        ..keep(30)
    });
    agreed.await;
    assert!(engine.me.pass(true).await.unwrap());
    assert_eq!(engine.saved(), ["bad", "output", "young"]);
    let made = engine.me.conv.keeper().told().last_backup.clone().unwrap();
    assert!(made.problem.is_some() && made.failed == 1);
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    let last = engine.me.conv.keeper().told().last.clone().unwrap();
    assert_eq!(last.tool_outputs, 1);
}

#[tokio::test]
async fn half_a_deleted_chat_is_never_shown() {
    let engine = Engine::new();
    engine.chat("s", Provider::Pi, 99);
    let chats = engine.sql("chats.db");
    let long = "INSERT INTO items (chat, id, seq, kind, at, body, source)
                SELECT chat, id + 100, seq + 100, kind, at, zeroblob(9000000), source
                  FROM items ORDER BY id LIMIT 3";
    chats.execute(long, []).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE DELETE ON items WHEN old.id <= 102
                  BEGIN SELECT RAISE(ABORT, 'no'); END";
    chats.execute_batch(refuse).unwrap();
    let left = || -> i64 {
        let of = "SELECT COUNT(*) FROM items";
        chats.query_row(of, [], |r| r.get(0)).unwrap()
    };
    let whole = left();
    let deletion = engine.me.conv.delete_chat("s");
    let came = tokio::task::spawn_blocking(move || deletion.finish());
    let came = came.await.unwrap().unwrap();
    assert!(
        matches!(came, crate::session::conversation::Deleted::Later(_)),
        "{came:?}"
    );
    assert!((1..whole).contains(&left()), "{} of {whole}", left());
    assert!(!engine.me.conv.has_saved("s"));
    chats.execute_batch("DROP TRIGGER refuse").unwrap();
    let deadline = Instant::now() + LONG;
    while left() > 0 {
        assert!(Instant::now() < deadline, "the rest stayed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_small_chat_that_is_half_deleted_is_not_shown_empty() {
    let engine = Engine::new();
    engine.chat("s", Provider::Pi, 99);
    let chats = engine.sql("chats.db");
    let refuse = "CREATE TRIGGER refuse BEFORE DELETE ON chats
                  BEGIN SELECT RAISE(ABORT, 'no'); END";
    chats.execute_batch(refuse).unwrap();
    let deletion = engine.me.conv.delete_chat("s");
    let came = tokio::task::spawn_blocking(move || deletion.finish());
    let came = came.await.unwrap().unwrap();
    assert!(
        matches!(came, crate::session::conversation::Deleted::Later(_)),
        "{came:?}"
    );
    assert!(!engine.me.conv.has_saved("s"));
}

#[tokio::test]
async fn what_is_held_goes_only_when_the_user_saw_it() {
    let engine = Engine::new();
    for n in 0..8 {
        engine.chat(&format!("c{n}"), Provider::Pi, 1);
    }
    engine.agree(keep(30)).await;
    for n in 0..6 {
        engine.set_back(&format!("c{n}"), 40);
    }
    // Chats that age all at once: that is what a wrong clock looks like.
    let passed = |kept: &mut Settings, now: i64| kept.went(&keep(30), now - 20 * DAY_MS);
    engine.me.conv.change_retention(passed).unwrap();
    engine.me.pass(true).await.unwrap();
    assert_eq!(engine.me.conv.keeper().told().held.chats, 6);
    engine.agree_as(keep(35), false).await;
    engine.me.pass(true).await.unwrap();
    assert_eq!(engine.saved().len(), 8);
    engine.agree_as(keep(35), true).await;
    engine.me.pass(true).await.unwrap();
    assert_eq!(engine.saved().len(), 2);
}

#[tokio::test]
async fn a_chat_of_a_computer_with_an_old_clock_is_not_dated_back() {
    // To this engine the last pass was in the future, as its clock is behind.
    let told = now_ms() + 40 * DAY_MS;
    let engine = Engine::new();
    let passed = json!({"chats": told - 30 * DAY_MS, "chats_at": told}).to_string();
    let other = engine.sql("chats.db");
    let note = "INSERT OR REPLACE INTO retention (key, value) VALUES ('passed', ?1)";
    other.execute(note, [passed]).unwrap();
    let engine = engine.again();
    engine.say("s", Provider::Pi);
    let of = "SELECT MIN(created_at, updated_at) FROM chats";
    let at: i64 = other.query_row(of, [], |r| r.get(0)).unwrap();
    assert_eq!(at, told + 1);
}

#[tokio::test]
async fn a_plain_copy_of_the_chats_comes_back_into_history() {
    let engine = Engine::new();
    engine.chat("s", Provider::Codex, 9);
    engine.me.conv.close_chats(false, LONG);
    let other = Engine::new();
    let file = engine.dir.path().join("chats.db");
    let found = other.imported(&file.display().to_string()).await;
    assert_eq!((found.added, found.problem), (1, None));
    let row = other.me.db.history_row("s").unwrap().unwrap();
    assert_eq!(row.provider.as_deref(), Some("codex"));
}

#[test]
fn messages_that_wait_for_an_agent_are_seen() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".workspacer/acp-sessions");
    std::fs::create_dir_all(&dir).unwrap();
    for (id, record) in [
        ("waits", r#"{"queue":{"sent":1,"waiting":["hello"]}}"#),
        ("free", r#"{"acp_session_id":"a"}"#),
        ("cut", r#"{"acp_ses"#),
    ] {
        std::fs::write(dir.join(format!("{id}.json")), record).unwrap();
    }
    let has = |id| has_queue(home.path(), id);
    assert!(has("waits") && has("cut"));
    assert!(!has("free") && !has("other"));
}

/// The sessions in which `words` are found, the same with the search index and
/// before it has them.
fn found(engine: &Engine, words: &str) -> Vec<String> {
    use crate::session::conversation::{index_all_for_good, Stop};
    let words = workspacer_kernel::search_text::Words::new(words);
    let look = || {
        let found = engine.me.conv.search(&words, None, 100, &Stop::default());
        let hits = found.unwrap().hits.into_iter();
        let mut ids: Vec<String> = hits.map(|hit| hit.session_id).collect();
        ids.sort();
        ids.dedup();
        ids
    };
    let before = look();
    index_all_for_good(&engine.me.conv);
    assert_eq!(look(), before);
    before
}

fn indexed(engine: &Engine, of: &str) -> i64 {
    let of = format!("SELECT COUNT(*) FROM {of}");
    (engine.sql("chats.db"))
        .query_row(&of, [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn search_finds_what_is_kept_and_nothing_that_expired() {
    let engine = Engine::new();
    for (id, days) in [("old", 200), ("trimmed", 100), ("young", 10)] {
        engine.chat(id, Provider::Codex, days);
    }
    assert_eq!(found(&engine, "question"), ["old", "trimmed", "young"]);
    let folder = tempfile::tempdir().unwrap();
    let made = engine.backed_up(folder.path()).await;

    let policy = Policy {
        tool_output_days: Some(89),
        ..keep(150)
    };
    engine.agree(policy).await;
    assert!(engine.me.pass(true).await.unwrap());
    assert!(engine.text("trimmed").contains("removed"));
    // What was said is still in the index, and nothing of the other one.
    assert_eq!(indexed(&engine, "search_chats"), 2);
    let stray = "WHERE chat NOT IN (SELECT rowid FROM chats)";
    for table in ["search_index", "search_parts", "search_chats"] {
        assert_eq!(indexed(&engine, &format!("{table} {stray}")), 0, "{table}");
    }
    let behind = "chats c JOIN search_chats s ON s.chat = c.rowid WHERE s.seq <> c.seq";
    assert_eq!(indexed(&engine, behind), 0);
    assert_eq!(found(&engine, "question"), ["trimmed", "young"]);
    assert_eq!(found(&engine, "\"of old\""), Vec::<String>::new());

    // Nobody finds one from a backup before all of it is there.
    let back = engine.imported(&made.path).await;
    assert_eq!((back.added, back.there), (1, 2), "{back:?}");
    let hide = "UPDATE chats SET agent_id = char(1) || agent_id WHERE session_id = 'old'";
    engine.sql("chats.db").execute(hide, []).unwrap();
    assert_eq!(found(&engine, "question"), ["trimmed", "young"]);
    let show = "UPDATE chats SET agent_id = substr(agent_id, 2) WHERE session_id = 'old'";
    engine.sql("chats.db").execute(show, []).unwrap();
    assert_eq!(found(&engine, "question"), ["old", "trimmed", "young"]);
}

/// Deleted in parts, with its index and with one that is damaged.
#[tokio::test]
async fn a_long_chat_goes_with_all_that_search_has_of_it() {
    for is_damaged in [false, true] {
        let engine = Engine::new();
        engine.say("other", Provider::Codex);
        let conv = &engine.me.conv;
        conv.open_chat("long", "codex", Some("/work"), None);
        for n in 0..30 {
            let text = format!("needle {n} {}", "many words to keep ".repeat(50_000));
            conv.push(
                "long",
                vec![item(json!({"kind": "user_message", "text": text}))],
            );
        }
        assert!(conv.flush_chats(LONG));
        conv.forget("long");
        assert_eq!(found(&engine, "needle"), ["long"]);
        if is_damaged {
            let of = "SELECT rowid FROM chats WHERE session_id = 'long'";
            let of = format!("UPDATE search_index SET items = x'01ff' WHERE chat = ({of})");
            engine.sql("chats.db").execute(&of, []).unwrap();
            let words = workspacer_kernel::search_text::Words::new("needle");
            let stop = crate::session::conversation::Stop::default();
            assert!(!conv.search(&words, None, 9, &stop).unwrap().hits.is_empty());
        }
        assert!(matches!(
            conv.delete_chat("long").finish().unwrap(),
            crate::session::conversation::Deleted::Gone
        ));
        assert_eq!(engine.text("long"), "");
        assert_eq!(found(&engine, "needle"), Vec::<String>::new());
        assert_eq!(found(&engine, "question"), ["other"]);
    }
}

#[cfg(unix)]
const LONG_AGO: &str = "2026-01-01T00:00:00Z";

/// A Claude chat that was read from its transcript, and is old: the folder of
/// those.
#[cfg(unix)]
async fn read_from_a_file(engine: &Engine, id: &str) -> PathBuf {
    let folder = engine
        .dir
        .path()
        .join(format!("{id}/.claude/projects/-work"));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(format!("{id}.jsonl"));
    std::fs::write(&path, row(id, 1, LONG_AGO)).unwrap();
    let mut state = SessionState::new(id.into(), Some("/work".into()));
    state.mode = SessionMode::Stopped;
    state.user_prompts = 1;
    state.transcript_path = Some(path.display().to_string());
    let facts = crate::store::history::HistoryFacts::from_state(&state);
    engine.me.db.record_history(&[(facts, true)]).unwrap();
    assert!(engine.me.is_up_to_date(id).await);
    assert!(engine.text(id).contains("words 1"));
    engine.set_back(id, 99);
    folder
}

#[cfg(unix)]
fn row(id: &str, n: usize, at: &str) -> String {
    let row = json!({"type": "user", "uuid": format!("{id}-{n}"), "sessionId": id,
        "timestamp": at, "cwd": "/work",
        "message": {"role": "user", "content": format!("words {n}")}});
    format!("{row}\n")
}

#[cfg(unix)]
#[tokio::test]
async fn a_chat_stays_while_its_file_cannot_be_read() {
    let engine = Engine::new();
    for id in ["gone", "shut", "child"] {
        let folder = read_from_a_file(&engine, id).await;
        let shut = match id {
            "gone" => {
                // As Claude does after 30 days: the chat has all of it.
                std::fs::remove_dir_all(&folder).unwrap();
                continue;
            }
            "shut" => folder.join("shut.jsonl"),
            _ => folder.join("child/subagents"),
        };
        let _ = std::fs::remove_file(&shut);
        std::fs::create_dir_all(shut.parent().unwrap()).unwrap();
        // Root may read whatever has no rights for others.
        std::os::unix::fs::symlink(&shut, &shut).unwrap();
    }
    engine.agree(keep(30)).await;
    let _ = engine.me.pass(true).await;
    assert_eq!(engine.saved(), ["child", "shut"]);

    // Once it can be, what it has more is read, and that is not old yet.
    let folder = engine.dir.path().join("shut/.claude/projects/-work");
    std::fs::remove_file(folder.join("shut.jsonl")).unwrap();
    let now = OffsetDateTime::now_utc();
    let now = now.format(&time::format_description::well_known::Rfc3339);
    let now = now.unwrap();
    std::fs::write(
        folder.join("shut.jsonl"),
        row("shut", 1, LONG_AGO) + &row("shut", 2, &now),
    )
    .unwrap();
    let _ = engine.me.pass(true).await;
    assert!(engine.text("shut").contains("words 2"));
    engine.set_back("shut", 99);
    let _ = engine.me.pass(true).await;
    assert_eq!(engine.saved(), ["child"]);
}

/// A Codex thread that was read from its rollout, and is old. Its words are in
/// `folder` by the thread's id.
fn codex_thread(engine: &Engine, id: &str, thread: &str, turns: &[&str]) {
    let path = rollout(engine, thread);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, codex_rows(thread, turns)).unwrap();
    let mut state = SessionState::new(id.into(), Some("/work".into()));
    state.mode = SessionMode::Stopped;
    state.provider = Provider::Codex;
    state.transcript_path = Some(path.display().to_string());
    let facts = crate::store::history::HistoryFacts::from_state(&state);
    engine.me.db.record_history(&[(facts, true)]).unwrap();
}

fn rollout(engine: &Engine, thread: &str) -> PathBuf {
    let name = format!("sessions/2026/01/01/rollout-2026-01-01T00-00-00-{thread}.jsonl");
    engine.dir.path().join(name)
}

fn codex_rows(thread: &str, turns: &[&str]) -> String {
    let row = |kind: &str, payload: Value| {
        let row = json!({"timestamp": "2026-01-01T00:00:00Z", "type": kind, "payload": payload});
        format!("{row}\n")
    };
    let mut rows = row("session_meta", json!({"id": thread}));
    for turn in turns {
        let item = json!({"type": "UserMessage", "id": format!("said-{turn}"),
            "content": [{"type": "text", "text": turn}]});
        rows += &row(
            "event_msg",
            json!({"type": "task_started", "turn_id": turn}),
        );
        rows += &row("event_msg", json!({"type": "item_completed", "item": item}));
        rows += &row(
            "event_msg",
            json!({"type": "task_complete", "turn_id": turn}),
        );
    }
    rows
}

#[cfg(unix)]
#[tokio::test]
async fn a_codex_chat_stays_while_something_of_it_cannot_be_read() {
    let engine = Engine::new();
    let _codex = crate::providers::codex_rollout::HomeInUse::new(engine.dir.path());
    let thread = |n: usize| format!("01a2cc97-58bf-7bd1-854f-00000000000{n}");
    let ids = ["cut", "packed", "parent"];
    for (n, id) in ids.iter().enumerate() {
        codex_thread(&engine, id, &thread(n), &["one"]);
    }
    // Codex was killed as it wrote, and nobody can read more of that.
    let cut = rollout(&engine, &thread(0));
    let mut rows = codex_rows(&thread(0), &["one"]);
    rows += "{\"timestamp\": ";
    std::fs::write(&cut, rows).unwrap();
    let parent = rollout(&engine, &thread(2));
    let starts = json!({"timestamp": "2026-01-01T00:00:00Z", "type": "response_item",
        "payload": {"type": "function_call_output", "call_id": "c1",
            "output": json!({"agent_id": thread(7)}).to_string()}});
    let rows = codex_rows(&thread(2), &["one"]) + &format!("{starts}\n");
    std::fs::write(&parent, rows).unwrap();
    for id in ids {
        assert!(engine.me.is_up_to_date(id).await, "{id}");
        assert!(engine.text(id).contains("one"), "{id}");
        engine.set_back(id, 99);
    }

    // It went on in Codex, which compressed the rollout after that.
    use ruzstd::encoding::{compress_to_vec, CompressionLevel};
    let plain = rollout(&engine, &thread(1));
    let rows = codex_rows(&thread(1), &["one", "two"]);
    let packed = compress_to_vec(rows.as_bytes(), CompressionLevel::Fastest);
    std::fs::write(plain.with_extension("jsonl.zst"), packed).unwrap();
    std::fs::remove_file(&plain).unwrap();
    // An agent's own agent.
    let starts = starts.to_string().replace(&thread(7), &thread(8));
    let rows = codex_rows(&thread(7), &["seven"]) + &format!("{starts}\n");
    std::fs::write(rollout(&engine, &thread(7)), rows).unwrap();
    let child = rollout(&engine, &thread(8));
    let broken = child.with_extension("jsonl.zst");
    std::fs::write(&broken, "no such thing").unwrap();
    assert!(!engine.me.is_up_to_date("parent").await);
    std::fs::remove_file(&broken).unwrap();
    // What could not be unpacked is known until nobody unpacks anything, and
    // other tests do.
    let deadline = Instant::now() + LONG;
    while !engine.me.is_up_to_date("parent").await {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::os::unix::fs::symlink(&child, &child).unwrap();

    assert!(engine.me.is_up_to_date("packed").await);
    assert!(engine.text("packed").contains("two"));
    assert!(!engine.me.is_up_to_date("parent").await);
    engine.set_back("packed", 99);
    engine.agree(keep(30)).await;
    let _ = engine.me.pass(true).await;
    assert_eq!(engine.saved(), ["parent"]);

    // Nor while the folder of all cannot be.
    std::fs::remove_file(&child).unwrap();
    let sessions = engine.dir.path().join("sessions");
    std::fs::rename(&sessions, engine.dir.path().join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(&sessions, &sessions).unwrap();
    assert!(!engine.me.is_up_to_date("parent").await);
    std::fs::remove_file(&sessions).unwrap();
    assert!(engine.me.is_up_to_date("parent").await, "it is gone");
}

#[cfg(unix)]
#[tokio::test]
async fn a_backup_finds_the_files_of_a_session_and_takes_nobody_elses() {
    let engine = Engine::new();
    let account = engine.dir.path().join("account");
    let projects = account.join("projects");
    let at = |folder: &str, id: &str| projects.join(folder).join(format!("{id}.jsonl"));
    for folder in ["-work", "-moved"] {
        std::fs::create_dir_all(projects.join(folder)).unwrap();
    }
    let record = |id: &str, files: &[&str]| {
        let paths = files.iter().map(|file| {
            let path = at("-work", file);
            std::fs::write(&path, row(file, 1, LONG_AGO)).unwrap();
            path.display().to_string()
        });
        let paths: Vec<String> = paths.collect();
        let mut state = SessionState::new(id.into(), Some("/work".into()));
        state.mode = SessionMode::Stopped;
        state.user_prompts = 1;
        state.thread_name = Some(id.into());
        state.config_root = Some(account.display().to_string());
        state.transcript_path = paths.last().cloned();
        state.earlier_transcripts = paths;
        let facts = crate::store::history::HistoryFacts::from_state(&state);
        engine.me.db.record_history(&[(facts, true)]).unwrap();
    };
    let all: [(&str, &[&str]); 4] = [
        ("away", &["away", "later"]),
        ("moved", &["moved", "cleared"]),
        ("taken", &["taken", "others"]),
        ("lost", &["lost"]),
    ];
    for (id, files) in all {
        record(id, files);
        assert!(engine.me.is_up_to_date(id).await);
    }
    let folder = engine.dir.path().join("backups");
    std::fs::create_dir(&folder).unwrap();
    let made = engine.backed_up(&folder).await;
    assert_eq!((made.chats, made.problem), (4, None));
    for (id, _) in all {
        assert!(engine.me.forget(id).await.unwrap());
    }
    std::fs::rename(at("-work", "cleared"), at("-moved", "cleared")).unwrap();
    std::fs::remove_file(at("-work", "lost")).unwrap();
    // The account's folder is put back later.
    let away = ["away", "later"].map(|file| at("-work", file));
    let aside = away.clone().map(|path| path.with_extension("aside"));
    for (path, aside) in away.iter().zip(&aside) {
        std::fs::rename(path, aside).unwrap();
    }
    // Somebody resumed that one from the list of outside conversations.
    record("others", &["others"]);

    let engine = engine.again();
    assert_eq!(engine.imported(&made.path).await.added, 4);
    let of = |id: &str| {
        let row = engine.me.db.history_row(id).unwrap().unwrap();
        (row.transcript_path, row.earlier_transcripts)
    };
    let path = |folder: &str, id: &str| at(folder, id).display().to_string();
    assert_eq!(
        of("moved"),
        (
            Some(path("-moved", "cleared")),
            vec![path("-work", "moved")]
        )
    );
    assert_eq!(of("taken"), (Some(path("-work", "taken")), vec![]));
    assert_eq!(of("lost"), (None, vec![]));
    assert_eq!(
        of("away"),
        (Some(path("-work", "later")), vec![path("-work", "away")])
    );

    // One that moves while it is here is found as well before it goes.
    std::fs::rename(at("-moved", "cleared"), at("-work", "cleared")).unwrap();
    let more = row("cleared", 1, LONG_AGO) + &row("cleared", 2, LONG_AGO);
    std::fs::write(at("-work", "cleared"), more).unwrap();
    assert!(engine.me.is_up_to_date("moved").await);
    assert!(engine.text("moved").contains("words 2"));
}
