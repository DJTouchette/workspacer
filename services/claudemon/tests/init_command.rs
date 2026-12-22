//! `claudemon init` as a user runs it, in a home of its own.
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Output};

fn init(home: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_claudemon"))
        .arg("init")
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    out
}

/// Deprecated, and says so and what replaces it; still works this release;
/// and `--remove` takes out exactly what it put in.
#[test]
#[cfg(unix)] // The home folder is not read from the environment on Windows.
fn init_warns_still_works_and_remove_undoes_it() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let settings = home.join(".claude/settings.json");
    let read =
        || -> Value { serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap() };
    // Removing where there is nothing creates nothing.
    init(home, &["--remove"]);
    assert!(!home.join(".claude").exists());

    std::fs::create_dir(home.join(".claude")).unwrap();
    let theirs = json!({
        "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo mine"}]}]},
        "statusLine": {"type": "command", "command": "mine.sh"},
    });
    std::fs::write(&settings, theirs.to_string()).unwrap();
    let out = init(home, &[]);
    let warning = String::from_utf8(out.stderr).unwrap();
    for said in ["deprecated", "use no hooks", "init --remove"] {
        assert!(warning.contains(said), "{said}: {warning}");
    }
    assert!(read()["hooks"]["PreToolUse"].is_array());
    assert_ne!(read()["statusLine"], theirs["statusLine"]);

    let installed = std::fs::read_to_string(&settings).unwrap();
    init(home, &["--remove", "--dry-run"]);
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), installed);
    let out = init(home, &["--remove"]);
    assert!(!String::from_utf8(out.stderr)
        .unwrap()
        .contains("deprecated"));
    assert_eq!(read(), theirs);
}
