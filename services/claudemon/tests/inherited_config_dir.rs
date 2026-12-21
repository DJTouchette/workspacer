//! An engine started with `CLAUDE_CONFIG_DIR` set: a session that names no
//! config dir of its own writes there, not under `~/.claude`. A binary of its
//! own, because the environment is the whole process's.
use claudemon::session::evidence::{look, Trace};
use claudemon::session::SessionState;

#[test]
fn the_default_root_is_the_one_the_engine_inherited() {
    let dir = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(dir.path()).unwrap();
    let inherited = dir.join("inherited");
    std::env::set_var("HOME", dir.join("home"));
    std::env::set_var("CLAUDE_CONFIG_DIR", &inherited);
    std::fs::create_dir_all(dir.join("home/.claude/projects")).unwrap();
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
}
