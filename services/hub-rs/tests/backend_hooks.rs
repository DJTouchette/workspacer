use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
use serde_json::{Value, json};
use std::time::Duration;
use workspacer_hub::{Options, backend::Backend, client::Client};
/// One engine at a time in a process.
static ENGINE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn legacy(port: u16) -> Value {
    let hook = json!({"hooks":[{"type":"command","command":format!("curl -s -X POST http://127.0.0.1:{port}/hook -H \"content-type: application/json\" -d @- # claudemon-hook")}]});
    json!({
        "theme": "light",
        "hooks": {
            "PreToolUse": [{"matcher":"Bash","hooks":[{"type":"command","command":"echo user-hook"}]}, hook],
            "Stop": [hook],
        },
        "statusLine": {
            "type": "command",
            "command": format!("i=$(cat); printf '%s' \"$i\" | curl -s --max-time 2 -X POST http://127.0.0.1:{port}/statusline -H \"content-type: application/json\" -d @- >/dev/null 2>&1; printf '%s' \"$i\" | printf user-status # claudemon-statusline"),
            "claudemonOriginalCommand": "printf user-status",
            "padding": 3,
        },
    })
}
/// Wait for `file` to have nothing of ours left: the start does not.
async fn cleaned(file: &std::path::Path) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(file).unwrap();
        if !text.contains("claudemon") {
            return text;
        }
        assert!(std::time::Instant::now() < deadline, "{text}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
#[tokio::test]
async fn legacy_strip_keeps_user_hooks_and_status_line_and_touches_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chosen/settings.json");
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    let untouched = dir.path().join("unselected-settings.json");
    std::fs::write(&untouched, "unchanged").unwrap();
    std::fs::write(&path, serde_json::to_vec(&legacy(23456)).unwrap()).unwrap();
    assert!(claudemon::daemon::init::strip_legacy_at(&path).unwrap());
    let settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        settings,
        json!({
            "theme": "light",
            "hooks": {"PreToolUse": [{"matcher":"Bash","hooks":[{"type":"command","command":"echo user-hook"}]}]},
            "statusLine": {"type":"command","command":"printf user-status","padding":3},
        })
    );
    assert_eq!(std::fs::read_to_string(untouched).unwrap(), "unchanged");
}
/// Every configured Claude profile's settings file is cleaned at startup, not
/// only the default one; nothing is created for a profile that has none, and
/// a file that does not parse is left alone and stops nothing.
#[tokio::test]
async fn startup_strips_every_claude_profiles_settings() {
    let _engine = ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let dirty = serde_json::to_string(&legacy(7890)).unwrap();
    let write = |root: &std::path::Path, text: &str| {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("settings.json"), text).unwrap();
    };
    let (primary, work, broken, codex) = (
        home.join(".claude"),
        home.join(".claude-work"),
        dir.path().join("broken"),
        dir.path().join("codex"),
    );
    let malformed = "{ malformed # claudemon-hook";
    write(&primary, &dirty);
    write(&work, &dirty);
    write(&broken, malformed);
    write(&codex, &dirty);
    std::fs::write(
        config.join("claude-profiles.json"),
        json!({"profiles":[
            {"id":"default","name":"Default","isDefault":true},
            {"id":"broken","name":"Broken","configDir":broken},
            {"id":"new","name":"New","configDir":"~/.claude-new"},
            {"id":"work","name":"Work","configDir":"~/.claude-work"},
            {"id":"codex","name":"Codex","provider":"codex","configDir":codex},
        ]})
        .to_string(),
    )
    .unwrap();
    let start = async |hooks: Option<std::path::PathBuf>| {
        let mut options = Options::default();
        options.home_dir = Some(home.clone());
        options.config_dir = Some(config.clone());
        options.claude_hook_settings = hooks;
        let owner = Backend::start(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("sessions.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
            options,
        )
        .await
        .unwrap();
        owner.shutdown().await.unwrap();
    };
    let read = |root: &std::path::Path| std::fs::read_to_string(root.join("settings.json"));
    // Asked not to: none is.
    start(None).await;
    assert_eq!(read(&work).unwrap(), dirty);
    start(Some(primary.join("settings.json"))).await;
    for root in [&primary, &work] {
        let text = cleaned(&root.join("settings.json")).await;
        assert!(text.contains("echo user-hook") && text.contains("printf user-status"));
    }
    assert_eq!(read(&broken).unwrap(), malformed);
    assert_eq!(read(&codex).unwrap(), dirty, "not a Claude account");
    assert!(!home.join(".claude-new").exists());
}
#[tokio::test]
async fn backend_strips_legacy_hooks_without_writing_its_own_and_still_ingests_hooks() {
    let _engine = ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let settings = home.join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "{\"theme\":\"keep\"}").unwrap();
    let config = |port| ServeConfig {
        host: "127.0.0.1".into(),
        hook_port: port,
        api_port: 0,
        db_path: dir.path().join("sessions.db"),
    };
    let engine = || EngineOptions {
        usage_poll_on_boot: Some(false),
    };
    // A clean file is never rewritten, with or without the option.
    let mut options = Options::default();
    options.home_dir = Some(home.clone());
    options.claude_hook_settings = Some(settings.clone());
    let owner = Backend::start(config(0), engine(), options).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        "{\"theme\":\"keep\"}"
    );
    owner.shutdown().await.unwrap();

    let legacy_path = home.join(".claude/legacy-settings.json");
    std::fs::write(&legacy_path, serde_json::to_vec(&legacy(7890)).unwrap()).unwrap();
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let mut options = Options::default();
    options.home_dir = Some(home);
    options.claude_hook_settings = Some(legacy_path.clone());
    let owner = Backend::start(config(port), engine(), options)
        .await
        .unwrap();
    cleaned(&legacy_path).await;
    reqwest::Client::new().post(format!("http://127.0.0.1:{port}/hook")).json(&json!({"hook_event_name":"SessionStart","session_id":"native-hook-fixture","cwd":dir.path()})).send().await.unwrap().error_for_status().unwrap();
    let client = Client::connect(&owner.handle()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let Ok(row) = client
                .call(
                    "sessions.snapshot",
                    json!({"sessionId":"native-hook-fixture"}),
                )
                .await
                && row["sessionId"] == "native-hook-fixture"
            {
                assert_eq!(row["status"], "active");
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    owner.shutdown().await.unwrap();
    // Malformed optional Claude settings warn, but do not prevent unrelated
    // stream/Codex capabilities from starting.
    let malformed = dir.path().join("malformed-settings.json");
    std::fs::write(&malformed, "{ malformed # claudemon-hook").unwrap();
    let mut options = Options::default();
    options.claude_hook_settings = Some(malformed.clone());
    let owner = Backend::start(config(0), engine(), options).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&malformed).unwrap(),
        "{ malformed # claudemon-hook"
    );
    let client = Client::connect(&owner.handle()).await.unwrap();
    assert!(
        client
            .call("sessions.snapshots", json!({}))
            .await
            .unwrap()
            .is_array()
    );
    owner.shutdown().await.unwrap();
}
/// A settings file that never answers (a dead network mount) holds up neither
/// the start, the other profiles nor the shutdown.
#[tokio::test]
async fn a_settings_file_that_does_not_answer_holds_nothing_up() {
    let _engine = ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (home, config) = (root.join("home"), root.join("config"));
    let dirty = serde_json::to_string(&legacy(7890)).unwrap();
    let [dead, work] = [home.join(".claude"), home.join(".claude-work")].map(|folder| {
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("settings.json"), &dirty).unwrap();
        folder.join("settings.json")
    });
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("claude-profiles.json"),
        json!({"profiles":[{"id":"work","name":"Work","configDir":"~/.claude-work"}]}).to_string(),
    )
    .unwrap();
    let lock = claudemon::daemon::init::settings_file_lock(&dead);
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (hold, held) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _lock = lock.lock().unwrap();
        hold.send(()).unwrap();
        let _ = released.recv();
    });
    held.recv().unwrap();
    let mut options = Options::default();
    options.home_dir = Some(home);
    options.config_dir = Some(config);
    options.claude_hook_settings = Some(dead.clone());
    let started = std::time::Instant::now();
    let owner = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.join("sessions.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    cleaned(&work).await;
    owner.shutdown().await.unwrap();
    // It used to wait ten seconds for the file.
    let took = started.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert_eq!(std::fs::read_to_string(&dead).unwrap(), dirty);
    drop(release);
    holder.join().unwrap();
    cleaned(&dead).await;
}
/// A launch cleans the file its own child reads, one no profile names
/// included, before the child runs. Opted out, neither the start nor a launch
/// touches any.
#[cfg(unix)]
#[tokio::test]
async fn a_launch_cleans_its_own_settings_unless_the_cleanup_is_off() {
    use std::os::unix::fs::PermissionsExt;
    let _engine = ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let primary = home.join(".claude/settings.json");
    std::fs::create_dir_all(primary.parent().unwrap()).unwrap();
    let dirty = serde_json::to_string(&legacy(7890)).unwrap();
    std::fs::write(&primary, &dirty).unwrap();
    let claude = dir.path().join("claude");
    std::fs::write(
        &claude,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo '2.1.100 (Claude Code)' && exit\ncp \"$CLAUDE_CONFIG_DIR/settings.json\" \"$CLAUDE_CONFIG_DIR/partial\"\nmv \"$CLAUDE_CONFIG_DIR/partial\" \"$CLAUDE_CONFIG_DIR/seen\"\nsleep 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    for clean in [false, true] {
        let profile = dir.path().join(format!("profile-{clean}"));
        std::fs::create_dir(&profile).unwrap();
        std::fs::write(profile.join("settings.json"), &dirty).unwrap();
        let mut options = Options::default();
        options.home_dir = Some(home.clone());
        options.claude_hook_settings = clean.then(|| primary.clone());
        let owner = Backend::start(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("sessions.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
            options,
        )
        .await
        .unwrap();
        let api = owner.engine_endpoints().unwrap().api_addr;
        reqwest::Client::new()
            .post(format!("http://{api}/sessions/spawn"))
            .json(&json!({"argv":[claude],"cwd":dir.path(),"env":{"CLAUDE_CONFIG_DIR":profile}}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !profile.join("seen").exists() {
            assert!(std::time::Instant::now() < deadline, "the agent never ran");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        owner.shutdown().await.unwrap();
        let seen = std::fs::read_to_string(profile.join("seen")).unwrap();
        if clean {
            assert!(!seen.contains("claudemon"), "{seen}");
            cleaned(&primary).await;
        } else {
            assert_eq!(seen, dirty);
            assert_eq!(std::fs::read_to_string(&primary).unwrap(), dirty);
        }
    }
}
