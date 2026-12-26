#![cfg(unix)]
use base64::Engine;
use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
use serde_json::{Value, json};
use std::time::Duration;
use workspacer_hub::{Options, backend::Backend, client::Client, protocol::Event};
async fn bytes_until(
    events: &mut tokio::sync::broadcast::Receiver<Event>,
    session: &str,
    needle: &[u8],
) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut output = Vec::new();
        loop {
            let event = events.recv().await.unwrap();
            if event.topic != format!("pty.bytes.{session}") {
                continue;
            }
            output.extend(
                base64::engine::general_purpose::STANDARD
                    .decode(event.data.as_ref().and_then(Value::as_str).unwrap())
                    .unwrap(),
            );
            if output.windows(needle.len()).any(|w| w == needle) {
                return output;
            }
        }
    })
    .await
    .unwrap()
}
/// `terminals.create { profileId }` runs the configured provider binary, not
/// a shell, with that profile's config root, and refuses a shell beside it.
#[tokio::test]
async fn profile_sign_in_terminal_runs_the_provider_under_the_profile_root() {
    let _engine = crate::ENGINE.lock().await;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    // Named `claude`, as the real one is: claudemon treats that name as an
    // agent session (launch hooks on argv, task-tool env) unless the spawn
    // is plain, which a sign-in must be.
    std::fs::create_dir_all(dir.path().join("bin")).unwrap();
    let fake = dir.path().join("bin").join("claude");
    std::fs::write(
        &fake,
        "#!/bin/sh\nprintf 'ROOT=%s TODO=%s ARGS=%s END\\n' \"$CLAUDE_CONFIG_DIR\" \"$CLAUDE_CODE_ENABLE_TODO_TOOLS\" \"$*\"\nsleep 5\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        config.join("config.yaml"),
        format!("agents:\n  binaries:\n    claude: {}\n", fake.display()),
    )
    .unwrap();
    std::fs::write(
        config.join("claude-profiles.json"),
        serde_json::to_vec(&json!({"profiles":[
            {"id":"default","name":"Default","isDefault":true},
            {"id":"work","name":"Work","configDir":"~/.claude-work"},
            {"id":"pilot","name":"Pilot","configDir":"~/.copilot-w","provider":"copilot"}
        ]}))
        .unwrap(),
    )
    .unwrap();
    let mut options = Options::default();
    options.home_dir = Some(home.clone());
    options.config_dir = Some(config.clone());
    let backend = Backend::start(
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
    let client = Client::connect(&backend.handle()).await.unwrap();
    for (params, refusal) in [
        (json!({"profileId":"work","shell":"/bin/sh"}), "not both"),
        (json!({"profileId":"missing"}), "not found"),
        (json!({"profileId":"pilot"}), "own login"),
    ] {
        let error = client
            .call("terminals.create", params.clone())
            .await
            .unwrap_err();
        assert!(error.to_string().contains(refusal), "{params}: {error}");
    }
    let spawned = client
        .call(
            "terminals.create",
            json!({"profileId":"work","cols":120,"rows":24}),
        )
        .await
        .unwrap();
    let id = spawned["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(
        spawned["profileId"], "work",
        "the hub says it ran the sign-in"
    );
    let mut events = client.events();
    client
        .topics([format!("pty.bytes.{id}")].into())
        .await
        .unwrap();
    client
        .call("sessions.attachTerminal", json!({"sessionId":id}))
        .await
        .unwrap();
    let output = bytes_until(&mut events, &id, b"END").await;
    let text = String::from_utf8_lossy(&output);
    let root = home.join(".claude-work");
    assert!(
        text.contains(&format!("ROOT={} TODO= ARGS= END", root.display())),
        "{text}"
    );
    assert!(
        root.is_dir(),
        "the profile root is made before the CLI signs in"
    );
    backend.shutdown().await.unwrap();
}
