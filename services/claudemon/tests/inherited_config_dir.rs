//! An engine started with `CLAUDE_CONFIG_DIR` set: a session that names no
//! config dir of its own writes there, not under `~/.claude`. A binary of its
//! own, because the environment is the whole process's.
use std::collections::HashMap;

use claudemon::daemon::init::user_settings_path;
use claudemon::session::evidence::{look, row_unused, Trace};
use claudemon::session::{SessionMode, SessionState};
use claudemon::store::history::HistoryFacts;
use claudemon::store::{Db, SpawnFacts};

#[test]
fn the_default_root_is_the_one_the_engine_inherited() {
    let dir = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(dir.path()).unwrap();
    let inherited = dir.join("inherited");
    std::env::set_var("HOME", dir.join("home"));
    std::env::set_var("CLAUDE_CONFIG_DIR", &inherited);
    std::fs::create_dir_all(dir.join("home/.claude/projects")).unwrap();
    // The settings a launch that names no folder reads, and so cleans.
    assert_eq!(
        user_settings_path(&HashMap::new()),
        Some(inherited.join("settings.json"))
    );
    let ask = |id: &str| {
        let mut state = SessionState::new(id.into(), Some("/work".into()));
        // The default account, as rows record it.
        state.config_root = Some(String::new());
        look(&[state]).remove(0)
    };
    assert_eq!(ask("unused"), Trace::Unsure, "its folder is not there");
    let project = inherited.join("projects/-elsewhere");
    std::fs::create_dir_all(&project).unwrap();
    let file = project.join("used.jsonl");
    std::fs::write(&file, "{}\n").unwrap();
    assert_eq!(ask("used"), Trace::Found(file.clone()));
    // Nor does a row that names no account at all miss it.
    let unnamed = SessionState::new("used".into(), Some("/work".into()));
    assert_eq!(look(&[unnamed]), [Trace::Found(file)]);
    assert_eq!(ask("unused"), Trace::Absent);

    // What the history keeps for that account is the folder itself: an engine
    // started later without the variable must not look under `~/.claude`,
    // find nothing there and call a used session unused.
    let db = Db::open(dir.join("sessions.db")).unwrap();
    let mut state = SessionState::new("used".into(), Some("/work".into()));
    state.mode = SessionMode::Stopped;
    state.config_root = Some(String::new());
    db.record_history(&[(HistoryFacts::from_state(&state), true)])
        .unwrap();
    let hook = serde_json::from_value(serde_json::json!({
        "session_id": "hooked", "hook_event_name": "SessionStart", "cwd": "/work"
    }))
    .unwrap();
    db.record_event_with_spawn_facts(
        &hook,
        SpawnFacts {
            config_root: Some(""),
            ..Default::default()
        },
    )
    .unwrap();
    let roots = || {
        let mut rows: Vec<_> = db
            .load_recent_sessions(10)
            .unwrap()
            .into_iter()
            .map(|row| row.config_root.unwrap())
            .collect();
        rows.push(
            db.history_row("used")
                .unwrap()
                .unwrap()
                .config_root
                .unwrap(),
        );
        rows
    };
    assert_eq!(roots(), ["", "", ""], "to this engine it is the default");
    std::env::remove_var("CLAUDE_CONFIG_DIR");
    let inherited = inherited.to_str().unwrap();
    assert_eq!(roots(), [inherited; 3], "to another it is that folder");
    assert!(!row_unused(&db.history_row("used").unwrap().unwrap()));
}
