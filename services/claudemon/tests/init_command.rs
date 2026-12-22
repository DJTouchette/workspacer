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

/// `--remove` also cleans the folder `CLAUDE_CONFIG_DIR` names, and one file
/// it must leave alone does not stop the other.
#[test]
#[cfg(unix)] // The home folder is not read from the environment on Windows.
fn remove_cleans_the_config_dir_too() {
    let dir = tempfile::tempdir().unwrap();
    let (home, profile) = (dir.path().join("home"), dir.path().join("profile"));
    let files = [home.join(".claude"), profile.clone()].map(|folder| {
        std::fs::create_dir_all(&folder).unwrap();
        folder.join("settings.json")
    });
    let ours = "curl -s -X POST http://127.0.0.1:7890/hook -H 'content-type: application/json' -d @- # claudemon-hook";
    let with = json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": ours}]}]}});
    let write = |file: &Path| {
        let _ = std::fs::remove_file(file);
        std::fs::write(file, with.to_string()).unwrap();
    };
    let remove = || {
        Command::new(env!("CARGO_BIN_EXE_claudemon"))
            .args(["init", "--remove"])
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", &profile)
            .output()
            .unwrap()
    };
    files.iter().for_each(|file| write(file));
    let out = remove();
    assert!(out.status.success(), "{out:?}");
    for file in &files {
        assert_eq!(std::fs::read_to_string(file).unwrap(), r#"{"hooks":{}}"#);
    }

    use std::os::unix::fs::PermissionsExt;
    files.iter().for_each(|file| write(file));
    std::fs::set_permissions(&files[0], std::fs::Permissions::from_mode(0o444)).unwrap();
    let out = remove();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("read-only"));
    assert_eq!(
        std::fs::read_to_string(&files[0]).unwrap(),
        with.to_string()
    );
    assert_eq!(
        std::fs::read_to_string(&files[1]).unwrap(),
        r#"{"hooks":{}}"#
    );
}
