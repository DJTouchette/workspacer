#![cfg(unix)]
//! `agents.binaries.<provider>` reaches the engine's own probes: the
//! model-picker's `providers.listModels` runs the configured launcher, picks
//! up a changed or cleared override without a restart, and never runs a path
//! a bus caller supplied.
use claudemon::{
    child_env::SanitizeChildEnvironment,
    daemon::{ServeConfig, embedded::Options as EngineOptions},
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use workspacer_hub::{Options, backend::Backend, client::Client, services::shell::config::Config};

const FIXTURE: &str = "WKS_HARNESS_BINARIES_FIXTURE";

/// An `opencode models` stand-in that records it ran and prints one model.
fn script(path: &Path, model: &str) {
    let marker = path.with_extension("ran");
    std::fs::write(
        path,
        format!("#!/bin/sh\ntouch '{}'\necho {model}\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn list_models_honours_the_configured_binary_live_and_ignores_the_caller() {
    if let Some(root) = std::env::var_os(FIXTURE) {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(PathBuf::from(root)));
        return;
    }
    // A child process, so PATH can hold only the fixtures and the engine's
    // process-wide lease cannot collide with another test.
    let root = tempfile::tempdir().unwrap();
    for dir in ["bin", "custom", "home"] {
        std::fs::create_dir(root.path().join(dir)).unwrap();
    }
    script(&root.path().join("bin/opencode"), "path/model");
    script(&root.path().join("custom/opencode-first"), "custom/first");
    script(&root.path().join("custom/opencode-second"), "custom/second");
    script(&root.path().join("custom/attacker"), "evil/model");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "list_models_honours_the_configured_binary_live_and_ignores_the_caller",
            "--nocapture",
        ])
        .scrub_host_authority()
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.path().join("bin").display()),
        )
        .env("HOME", root.path().join("home"))
        .env("XDG_CONFIG_HOME", root.path().join("xdg"))
        .env(FIXTURE, root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated harness-binaries fixture failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn run(root: PathBuf) {
    let config_dir = root.join("config");
    std::fs::create_dir(&config_dir).unwrap();
    let config = Config::open(config_dir.join("config.yaml"));
    let set = |binary: &str| {
        config
            // A second entry keeps a cleared override from being refused as
            // "bare defaults over a populated file".
            .save(
                json!({"agents":{"binaries":{"opencode":binary,"pi":"/unused/pi"}}}),
                true,
            )
            .unwrap();
    };
    set(&root.join("custom/opencode-first").to_string_lossy());
    let mut options = Options::default();
    options.token = "fixture-owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.config_dir = Some(config_dir.clone());
    options.data_dir = Some(root.join("data"));
    options.home_dir = Some(root.join("home"));
    let backend = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.join("state.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    let address = backend.handle().ready().await.unwrap().unwrap();
    let client = Client::connect_remote(&format!("ws://{address}/bus"), "fixture-owner")
        .await
        .unwrap();
    let attacker = root.join("custom/attacker");
    let list = async || -> Vec<String> {
        let rows: Value = client
            .call(
                "providers.listModels",
                json!({"provider":"opencode","cwd":root,"bin":attacker}),
            )
            .await
            .unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    };

    assert_eq!(
        list().await,
        ["custom/first"],
        "the override is the launcher"
    );

    // Editing the override applies to the next probe, no restart.
    set(&root.join("custom/opencode-second").to_string_lossy());
    assert_eq!(list().await, ["custom/second"]);

    // Clearing it goes back to PATH.
    set("");
    assert_eq!(list().await, ["path/model"]);

    assert!(
        !root.join("custom/attacker.ran").exists(),
        "a caller-supplied binary must never run"
    );
    tokio::time::timeout(Duration::from_secs(20), backend.shutdown())
        .await
        .unwrap()
        .unwrap();
}
