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

    assert!(fixture.service.forget("secret-id").unwrap());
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

    // A pass that read the session's row before the delete, one after a
    // restart, and the same id running again: none brings it back.
    assert_eq!(fixture.observe(&rows)["totals"], before["totals"]);
    let Fixture { dir, root, service } = fixture;
    drop(service);
    let service = open(dir.path());
    let again = Fixture { dir, root, service };
    let grown = again.claude(
        "secret-id",
        &[("a", "2026-12-01T09:00:00Z"), ("b", "2026-12-03T09:00:00Z")],
    );
    let summary = again.observe(&[grown, codex("other", 0.3)]);
    assert_eq!(summary["totals"], before["totals"]);
    assert_eq!(again.read("analytics.recent"), recent);
    assert!(!again.service.forget("secret-id").unwrap());
    assert!(!again.service.forget("never-seen").unwrap());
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
        scope.spawn(|| assert!(fixture.service.forget("busy").unwrap()));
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
    fixture.service.forget("first").unwrap();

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
    // Only running totals are known of another provider's copy.
    let mut other = codex("third", 0.3);
    other["copiedFrom"] = json!({"sessionId":"original","at":1});
    assert_eq!(cost(&fixture.observe(&[other])), one * 2.0);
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
    fixture.service.forget("other").unwrap();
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
