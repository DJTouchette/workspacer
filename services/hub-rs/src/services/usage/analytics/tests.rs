//! Deleting a session from History, and opening a store an older hub used.
use super::*;

const INDEXES: &str = "SELECT name FROM sqlite_master WHERE type='index' AND name LIKE 'idx_%'";

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    service: Analytics,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("projects");
        std::fs::create_dir_all(root.join("p")).unwrap();
        let service = open(dir.path());
        Self { dir, root, service }
    }
    /// A Claude session whose transcript has these turns: (message id, time).
    fn claude(&self, id: &str, turns: &[(&str, &str)]) -> Value {
        let lines: String = turns
            .iter()
            .map(|(message, at)| {
                let usage = json!({"input_tokens":1_000_000,"output_tokens":3});
                let message = json!({"id":message,"model":"claude-opus-5-6","usage":usage});
                json!({"type":"assistant","timestamp":at,"message":message}).to_string() + "\n"
            })
            .collect();
        let path = self.root.join(format!("p/{id}.jsonl"));
        std::fs::write(&path, lines).unwrap();
        json!({"session_id":id,"provider":"claude","mode":"stopped","label":"Secret name",
            "cwd":"/work/secret","started_at":"2026-12-01T09:00:00Z","transcript_path":path,
            "status_line":{"git_branch":"secret-branch"}})
    }
    fn observe(&self, rows: &[Value]) -> Value {
        let roots = std::slice::from_ref(&self.root);
        let (method, now) = ("analytics.summary", 1_796_000_000_000);
        self.service
            .observe_and_read(method, &json!({}), rows, roots, now)
            .unwrap()
    }
    fn reopened(self) -> Self {
        let Self { dir, root, service } = self;
        drop(service);
        let service = open(dir.path());
        Self { dir, root, service }
    }
    /// The store as an older hub leaves it, whose own changes are `sql`.
    fn after_an_older_hub(self, sql: &str) -> Self {
        let path = self.dir.path().join("history.sqlite");
        let older = rusqlite::Connection::open(path).unwrap();
        older
            .execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_session_history_cwd ON session_history(cwd)",
            )
            .unwrap();
        older.execute_batch(sql).unwrap();
        drop(older);
        self.reopened()
    }
    fn read(&self, method: &str) -> Value {
        self.service.read(method, &json!({})).unwrap()
    }
}

fn open(dir: &Path) -> Analytics {
    let pricing = Arc::new(Pricing::new(dir.into()));
    Analytics::open(dir.join("history.sqlite"), pricing).unwrap()
}
fn codex(id: &str, cost: f64) -> Value {
    json!({"session_id":id,"provider":"codex","mode":"stopped","cwd":"/work/other",
        "started_at":"2026-12-02T09:00:00Z",
        "status_line":{"model_display":"gpt-5","total_input_tokens":500,"cost_usd":cost}})
}
fn cost(summary: &Value) -> f64 {
    summary["totals"]["costUSD"].as_f64().unwrap()
}

#[test]
fn a_deleted_session_keeps_its_cost_and_nothing_that_names_it() {
    let fixture = Fixture::new();
    let secret = fixture.claude("secret-id", &[("a", "2026-12-01T09:00:00Z")]);
    let rows = [secret.clone(), codex("other", 0.3)];
    let before = fixture.observe(&rows);
    assert_eq!(cost(&before), 4.000_06 + 0.3);

    assert!(fixture.service.forget("secret-id", true).unwrap());
    let after = fixture.read("analytics.summary");
    for part in ["totals", "byDay", "byModel", "byProvider"] {
        assert_eq!(after[part], before[part], "{part}");
    }
    let projects: Vec<&str> = after["byProject"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| text(&row["key"]))
        .collect();
    assert_eq!(projects, ["", "/work/other"]);
    let recent = fixture.read("analytics.recent");
    assert_eq!(recent.as_array().unwrap().len(), 1);
    assert_eq!(recent[0]["sessionId"], "other");
    let named = fixture
        .service
        .read("analytics.recent", &json!({"provider":"claude"}))
        .unwrap();
    assert_eq!(named, json!([]));

    // A pass that read the session's row before the delete, or one after a
    // restart: neither brings it back.
    assert_eq!(fixture.observe(&rows)["totals"], before["totals"]);
    let again = fixture.reopened();
    assert_eq!(again.observe(&rows)["totals"], before["totals"]);
    assert_eq!(again.read("analytics.recent"), recent);
    assert!(!again.service.forget("secret-id", true).unwrap());
    assert!(!again.service.forget("never-seen", false).unwrap());
    assert_eq!(again.read("analytics.summary")["totals"], before["totals"]);

    // Nothing in the file says it either.
    drop(again.service);
    for file in std::fs::read_dir(again.dir.path()).unwrap().flatten() {
        if file.file_type().unwrap().is_file() {
            let bytes = std::fs::read(file.path()).unwrap();
            for word in [
                "Secret name",
                "/work/secret",
                "secret-branch",
                "secret-id.jsonl",
            ] {
                let found = bytes
                    .windows(word.len())
                    .any(|part| part == word.as_bytes());
                assert!(!found, "{word} in {}", file.path().display());
            }
        }
    }
}

/// A pass holds the store while it reads transcripts: the delete waits for
/// it, and one that starts from rows read before the delete skips the session.
#[test]
fn a_pass_beside_the_delete_leaves_one_copy_of_the_cost() {
    let fixture = Fixture::new();
    let row = fixture.claude("busy", &[("a", "2026-12-01T09:00:00Z")]);
    let rows = [row, codex("other", 0.3)];
    let before = fixture.observe(&rows)["totals"].clone();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..20 {
                    assert_eq!(fixture.observe(&rows)["totals"], before);
                }
            });
        }
        scope.spawn(|| assert!(fixture.service.forget("busy", true).unwrap()));
    });
    assert_eq!(fixture.read("analytics.summary")["totals"], before);
    let recent = fixture.read("analytics.recent");
    assert_eq!(recent.as_array().unwrap().len(), 1);
}

/// An outside conversation is continued in a copy, which starts with all of
/// its history. The copy is deleted, and the original continued once more.
#[test]
fn a_second_copy_of_a_deleted_conversation_counts_only_what_is_new() {
    let fixture = Fixture::new();
    let (old, new) = ("2026-12-01T09:00:00Z", "2026-12-05T09:00:00Z");
    let at = |time: &str| {
        chrono::DateTime::parse_from_rfc3339(time)
            .unwrap()
            .timestamp_millis()
    };
    let mut first = fixture.claude("first", &[("a", old)]);
    first["copiedFrom"] = json!({"sessionId":"original","at":at("2026-12-02T09:00:00Z")});
    let one = cost(&fixture.observe(&[first.clone()]));
    // It keeps its whole cost, refolded or not.
    first["status_line"]["cost_usd"] = json!(0.5);
    assert_eq!(cost(&fixture.observe(&[first])), one);
    fixture.service.forget("first", true).unwrap();

    let again = |turns: &[(&str, &str)]| {
        let mut row = fixture.claude("second", turns);
        row["copiedFrom"] = json!({"sessionId":"original","at":at("2026-12-04T09:00:00Z")});
        // Claude's own total and the engine's count hold the old part too.
        row["status_line"]["cost_usd"] = json!(9.0);
        row["usage"] = json!({"totalInputTokens":1_000_000,"costUSD":9.0});
        row
    };
    assert_eq!(cost(&fixture.observe(&[again(&[("a", old)])])), one);
    let both = again(&[("a", old), ("b", new)]);
    let summary = fixture.observe(std::slice::from_ref(&both));
    assert_eq!(cost(&summary), one * 2.0);
    assert_eq!(summary["byModel"].as_array().unwrap().len(), 1);
    std::fs::remove_file(text(&both["transcript_path"])).unwrap();
    assert_eq!(cost(&fixture.observe(&[both])), one * 2.0);
}

/// Of a Codex session only the running totals are known: what a second copy
/// first reports is what the conversation had used before.
#[test]
fn a_second_copy_without_a_transcript_counts_from_its_first_totals_on() {
    let fixture = Fixture::new();
    let copy = |id: &str, tokens: i64, cost: f64| {
        let mut row = codex(id, cost);
        row["status_line"]["total_input_tokens"] = json!(tokens);
        row["copiedFrom"] = json!({"sessionId":"original","at":1});
        row
    };
    let total = |row: Value| {
        let summary = fixture.observe(&[row]);
        let totals = &summary["totals"];
        let models: f64 = summary["byModel"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["costUSD"].as_f64().unwrap())
            .sum();
        assert_eq!(models, cost(&summary));
        (totals["inputTokens"].as_f64().unwrap(), cost(&summary))
    };
    assert_eq!(total(copy("first", 500, 0.5)), (500., 0.5));
    fixture.service.forget("first", true).unwrap();
    // Nothing said yet, then the old conversation, then more of its own.
    assert_eq!(total(copy("second", 0, 0.)), (500., 0.5));
    assert_eq!(total(copy("second", 400, 0.25)), (500., 0.5));
    assert_eq!(total(copy("second", 700, 0.75)), (800., 1.));
    // A start over from zero takes nothing back, and a row without totals
    // changes nothing.
    assert_eq!(total(copy("second", 0, 0.)), (800., 1.));
    assert_eq!(total(copy("second", 800, 1.)), (900., 1.25));
}

/// `at` minutes from now, as a transcript and the engine write it.
fn minute(at: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::minutes(at)).to_rfc3339()
}

/// Resumed in a terminal, or under an older hub: what it used before the
/// delete is in the totals already, and only what comes after counts.
#[test]
fn a_deleted_session_that_runs_again_counts_from_then_on() {
    let mut fixture = Fixture::new();
    let turns = [("a", minute(-60)), ("b", minute(5)), ("c", minute(6))];
    let used = |fixture: &Fixture, count: usize| {
        let turns: Vec<_> = turns[..count].iter().map(|(id, at)| (*id, &**at)).collect();
        let mut row = fixture.claude("s", &turns);
        row["updated_at"] = json!(turns[count - 1].1);
        row
    };
    let one = cost(&fixture.observe(&[used(&fixture, 1)]));
    fixture.service.forget("s", true).unwrap();
    assert_eq!(cost(&fixture.observe(&[used(&fixture, 1)])), one);
    assert_eq!(fixture.read("analytics.recent"), json!([]));
    let again = fixture.observe(&[used(&fixture, 2)]);
    assert_eq!(cost(&again), one * 2.);
    assert_eq!(again["totals"]["sessions"], 2);
    let recent = fixture.read("analytics.recent");
    assert_eq!(recent[0]["costUSD"].as_f64().unwrap(), one);

    // An older hub counts all of it, in the row that is there or in one of
    // its own; whichever of the two the next pass finds, it puts right.
    let whole =
        "UPDATE session_history SET cost_usd=12.00018,input_tokens=3000000 WHERE session_id='s';
        DELETE FROM session_model_usage WHERE session_id='s';";
    fixture = fixture.after_an_older_hub(whole);
    // Its own stamp of the transcript as it is then.
    let grown = used(&fixture, 3);
    let files = fold::files(
        Path::new(text(&grown["transcript_path"])),
        std::slice::from_ref(&fixture.root),
    );
    let stamp = fold::fingerprint(&files.unwrap()).unwrap();
    let stamped = format!("INSERT OR REPLACE INTO analytics_sources VALUES('s','{stamp}');");
    fixture = fixture.after_an_older_hub(&stamped);
    assert_eq!(cost(&fixture.observe(&[grown])), one * 3.);
    let forgotten = format!("DELETE FROM copied_sessions; {whole} {stamped}");
    fixture = fixture.after_an_older_hub(&forgotten);
    assert_eq!(cost(&fixture.read("analytics.summary")), one, "never twice");
    assert_eq!(cost(&fixture.observe(&[used(&fixture, 3)])), one * 3.);
    // Deleted again, all of it stays.
    fixture.service.forget("s", true).unwrap();
    assert_eq!(cost(&fixture.observe(&[used(&fixture, 1)])), one * 3.);
}

#[test]
fn a_deleted_codex_session_that_runs_again_counts_from_its_first_totals_on() {
    let fixture = Fixture::new();
    let row = |cost: f64| {
        let mut row = codex("s", cost);
        row["updated_at"] = json!(minute(5));
        row
    };
    assert_eq!(cost(&fixture.observe(&[row(0.5)])), 0.5);
    fixture.service.forget("s", true).unwrap();
    assert_eq!(cost(&fixture.observe(&[row(0.75)])), 0.5);
    assert_eq!(cost(&fixture.observe(&[row(1.)])), 0.75);
    // An older hub that takes the totals as they are.
    let fixture =
        fixture.after_an_older_hub("UPDATE session_history SET cost_usd=1.25 WHERE session_id='s'");
    assert_eq!(cost(&fixture.observe(&[row(1.25)])), 1.);
    let fixture = fixture.after_an_older_hub("DELETE FROM copied_sessions; UPDATE session_history SET cost_usd=1.25 WHERE session_id='s'");
    assert_eq!(cost(&fixture.read("analytics.summary")), 0.5);
    assert_eq!(cost(&fixture.observe(&[row(1.5)])), 0.75);
}

/// Rows from before tokens without a price were counted, at a known price or
/// at one the provider named: opening them once is enough, and the next start
/// needs no write lock. The start may be missing too.
#[test]
fn old_rows_are_settled_by_one_open() {
    let fixture = Fixture::new();
    let fixture = fixture.after_an_older_hub(
        "INSERT INTO session_history(session_id,provider,model,started_at,cost_usd,input_tokens,updated_at)
          VALUES('priced','claude','claude-opus-5-6',NULL,4,1000000,'x'),('bare','opencode','',NULL,2,5,'x');
         INSERT INTO session_model_usage(session_id,model,cost_usd,input_tokens,updated_at)
          VALUES('priced','claude-opus-5-6',4,1000000,'x');",
    );
    let before = fixture.read("analytics.summary");
    assert_eq!(
        (cost(&before), &before["totals"]["unpricedTokens"]),
        (6., &json!(0))
    );
    assert!(fixture.service.forget("priced", true).unwrap());
    assert_eq!(cost(&fixture.read("analytics.summary")), 6.);
    let path = fixture.dir.path().join("history.sqlite");
    let mut other = rusqlite::Connection::open(path).unwrap();
    let held = other
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let pricing = Arc::new(Pricing::new(fixture.dir.path().into()));
    let path = fixture.dir.path().join("history.sqlite");
    Analytics::open(path, pricing).expect("nothing is left to write");
    drop(held);
}

/// Nobody wrote in the first copy, so its CLI wrote no transcript: none of the
/// conversation was counted with it.
#[test]
fn an_unused_copy_leaves_the_conversation_uncounted() {
    let fixture = Fixture::new();
    let copy = json!({"session_id":"unused","provider":"claude","mode":"stopped",
        "copiedFrom":{"sessionId":"original","at":1_796_000_000_000_i64}});
    assert_eq!(cost(&fixture.observe(&[copy])), 0.);
    assert!(fixture.service.forget("unused", true).unwrap());
    let mut next = fixture.claude("next", &[("a", "2026-12-01T09:00:00Z")]);
    next["copiedFrom"] = json!({"sessionId":"original","at":1_796_000_000_001_i64});
    assert_eq!(cost(&fixture.observe(&[next])), 4.000_06);
}

/// What the original went through between the two copies is in neither the
/// kept rows nor anywhere else: it counts, though it is older than the copy.
#[test]
fn a_second_copy_brings_what_the_original_used_since_the_first() {
    let fixture = Fixture::new();
    let copied = |id: &str, turns: &[(&str, &str)], at: &str| {
        let mut row = fixture.claude(id, turns);
        let at = chrono::DateTime::parse_from_rfc3339(at).unwrap();
        row["copiedFrom"] = json!({"sessionId":"original","at":at.timestamp_millis()});
        row
    };
    let (old, between) = ("2026-12-01T09:00:00Z", "2026-12-03T09:00:00Z");
    let first = copied("first", &[("a", old)], "2026-12-02T09:00:00Z");
    let one = cost(&fixture.observe(&[first]));
    fixture.service.forget("first", true).unwrap();
    let turns = [("a", old), ("b", between)];
    let second = copied("second", &turns, "2026-12-04T09:00:00Z");
    assert_eq!(cost(&fixture.observe(&[second])), one * 2.);
}

/// A name nobody here knew is not remembered: that conversation, continued
/// later, counts in full.
#[test]
fn deleting_an_unknown_session_changes_nothing_for_it_later() {
    let fixture = Fixture::new();
    assert!(!fixture.service.forget("original", false).unwrap());
    let turns = [("a", "2026-12-01T09:00:00Z")];
    let mut copy = fixture.claude("copy", &turns);
    copy["copiedFrom"] = json!({"sessionId":"original","at":1_796_000_000_000_i64});
    assert_eq!(cost(&fixture.observe(&[copy])), 4.000_06);
    let itself = fixture.claude("original", &turns);
    assert_eq!(cost(&fixture.observe(&[itself])), 4.000_06 * 2.);
}

#[test]
fn a_last_count_reads_what_a_pass_left_or_fails() {
    let fixture = Fixture::new();
    let roots = std::slice::from_ref(&fixture.root);
    let turn = ("a", "2026-12-01T09:00:00Z");
    let one = cost(&fixture.observe(&[fixture.claude("s", &[turn])]));
    let row = fixture.claude("s", &[turn, ("b", "2026-12-01T09:01:00Z")]);
    let last = |row: &Value| fixture.service.count_last(row, roots, 1_796_000_000_000);
    last(&row).unwrap();
    let now = || cost(&fixture.read("analytics.summary"));
    assert_eq!(now(), one * 2.);
    // A transcript that is gone will never say more; one that cannot be read
    // now (a folder has no lines) may.
    let path = PathBuf::from(text(&row["transcript_path"]));
    std::fs::remove_file(&path).unwrap();
    last(&row).unwrap();
    std::fs::create_dir(&path).unwrap();
    let error = format!("{:#}", last(&row).unwrap_err());
    assert!(error.contains("transcript cannot be read"), "{error}");
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(now(), one * 2.);
    // Somebody else writes to the store.
    let store = fixture.dir.path().join("history.sqlite");
    let mut other = rusqlite::Connection::open(store).unwrap();
    let held = other
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    assert!(last(&row).is_err());
    drop(held);
    last(&row).unwrap();
}

/// An older hub deleted rows without wiping them, and its indexes hold
/// folders too.
#[test]
fn the_first_open_after_an_older_hub_removes_what_it_only_marked_as_free() {
    let fixture = Fixture::new();
    let path = fixture.dir.path().join("history.sqlite");
    drop(fixture.service);
    let older = rusqlite::Connection::open(&path).unwrap();
    older
        .execute_batch(
            "PRAGMA secure_delete=OFF;
             CREATE INDEX idx_session_history_cwd ON session_history(cwd);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<500)
             INSERT INTO session_history(session_id,cwd,updated_at) SELECT 's'||i,'/freed/'||i,'' FROM n;
             DELETE FROM session_history;",
        )
        .unwrap();
    drop(older);
    let says = || {
        let bytes = std::fs::read(&path).unwrap();
        bytes.windows(7).any(|part| part == b"/freed/")
    };
    assert!(says());
    let service = open(fixture.dir.path());
    assert!(!says());
    assert!(!store::has_retired(&service.db.lock().unwrap()).unwrap());
}

/// `cargo test --release --lib -- --ignored --nocapture the_upgrade_of_a_large`
#[test]
#[ignore = "a measurement"]
fn the_upgrade_of_a_large_store_is_measured() {
    let fixture = Fixture::new();
    let path = fixture.dir.path().join("history.sqlite");
    drop(fixture.service);
    let older = rusqlite::Connection::open(&path).unwrap();
    older
        .execute_batch(
            "CREATE INDEX idx_session_history_cwd ON session_history(cwd);
             CREATE INDEX idx_session_history_model ON session_history(model);
             CREATE INDEX idx_session_history_provider ON session_history(provider);
             CREATE INDEX idx_session_model_usage_model ON session_model_usage(model);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000)
             INSERT INTO session_history(session_id,cwd,agent_name,model,git_branch,started_at,cost_usd,provider,updated_at)
             SELECT printf('0197a1b2-0000-4000-8000-%012d',i),'/home/someone/work/project-'||(i%40),'A session about the thing number '||i,'claude-opus-5-6','feature/branch-'||i,'2026-12-01T09:00:00.000Z',1.5,'claude','2026-12-01T09:00:00.000Z' FROM n;
             INSERT INTO session_model_usage(session_id,model,cost_usd,updated_at)
             SELECT session_id,m,0.5,updated_at FROM session_history,(SELECT 'claude-opus-5-6' m UNION SELECT 'claude-haiku-5' UNION SELECT 'claude-sonnet-5');
             INSERT INTO analytics_sources SELECT session_id,printf('%.300c','x') FROM session_history;",
        )
        .unwrap();
    drop(older);
    let size = std::fs::metadata(&path).unwrap().len();
    let mut took = Vec::new();
    for _ in 0..2 {
        let started = Instant::now();
        drop(open(fixture.dir.path()));
        took.push(started.elapsed());
    }
    let after = std::fs::metadata(&path).unwrap().len();
    println!(
        "{size} bytes: first open {:?}, next {:?}, then {after} bytes",
        took[0], took[1]
    );
}

#[test]
fn opening_drops_the_indexes_an_older_hub_makes_and_else_takes_no_lock() {
    let fixture = Fixture::new();
    fixture.observe(&[codex("other", 0.3)]);
    let path = fixture.dir.path().join("history.sqlite");
    let indexes = |service: &Analytics| store::query(&service.db.lock().unwrap(), INDEXES, vec![]);
    let kept = json!([{"name":"idx_session_history_started"}]);
    assert_eq!(json!(indexes(&fixture.service).unwrap()), kept);
    let limit: i64 = fixture
        .service
        .db
        .lock()
        .unwrap()
        .pragma_query_value(None, "journal_size_limit", |row| row.get(0))
        .unwrap();
    assert_eq!(limit, 8 * 1024 * 1024);
    fixture.service.forget("other", true).unwrap();
    let Fixture { dir, service, .. } = fixture;
    drop(service);

    // An older hub runs its schema again, and reads and writes the store.
    let older = rusqlite::Connection::open(&path).unwrap();
    older
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_session_history_cwd ON session_history(cwd);
             CREATE INDEX IF NOT EXISTS idx_session_history_model ON session_history(model);
             CREATE INDEX IF NOT EXISTS idx_session_history_provider ON session_history(provider);
             CREATE INDEX IF NOT EXISTS idx_session_model_usage_model ON session_model_usage(model);
             INSERT OR REPLACE INTO analytics_sources VALUES('x','y');",
        )
        .unwrap();
    let total: f64 = older
        .query_row("SELECT SUM(cost_usd) FROM session_history", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(total, 0.3);
    drop(older);
    let service = open(dir.path());
    assert_eq!(json!(indexes(&service).unwrap()), kept);
    drop(service);

    // Another process is writing: a settled store still opens at once.
    let mut writer = rusqlite::Connection::open(&path).unwrap();
    let held = writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let started = Instant::now();
    let service = open(dir.path());
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(
        cost(&service.read("analytics.summary", &json!({})).unwrap()),
        0.3
    );
    drop(held);
}
