use serde_json::json;
use std::sync::Arc;
use workspacer_hub::{
    auth,
    services::{
        launch::agent_lifecycle::LaunchPreparation,
        launch::session_facade::{SessionFacade, compose_instructions},
        launch::spawn_plan,
    },
};

#[tokio::test]
async fn verified_facade_injects_generation_bound_credentials_and_revokes_only_its_generation() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route("/health", axum::routing::get(move |headers: axum::http::HeaderMap| async move {
            assert!(headers.get("authorization").is_none());
        axum::Json(json!({"status":"ok","service":"workspacer-mcp-facade","hubConnected":true,"pluginCatalogReady":true,"listenAddr":address.to_string(),"hubUrl":"in-process"}))
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let facade = SessionFacade {
        endpoint: Some(format!("http://{address}/mcp").parse().unwrap()),
        expected_hub: "in-process".into(),
        readiness: workspacer_hub::services::launch::session_facade::Readiness::Legacy,
        tokens: dir.path().join("tokens.json"),
        directory: dir.path().join("mcp"),
        home: dir.path().join("unused-home"),
        instructions: "Read the installed collaboration skill.".into(),
        memory: None,
    };
    let mut plan = spawn_plan::resolve(
        &json!({"cwd":dir.path(),"provider":"codex"}),
        &json!({}),
        None,
        dir.path(),
        "agent",
        false,
    )
    .unwrap();
    facade.prepare(&mut plan, "one").await.unwrap();
    let record = auth::load(&facade.tokens).unwrap().remove(0);
    assert_eq!(record.scope, "operator");
    assert_eq!(record.label, "session:agent");
    assert_eq!(record.metadata["plugins"], json!(["*"]));
    assert!(!record.metadata.contains_key("lookout"));
    assert!(
        plan.request["mcp"]
            .as_str()
            .unwrap()
            .contains(&record.token)
    );
    facade.prepare(&mut plan, "two").await.unwrap();
    facade.revoke("agent", "one").await.unwrap();
    assert_eq!(auth::load(&facade.tokens).unwrap().len(), 1);
    facade.revoke("agent", "two").await.unwrap();
    assert!(auth::load(&facade.tokens).unwrap().is_empty());
    // The assistant's credential says so: its catalog loads some tools at once.
    let mut assistant = spawn_plan::resolve(
        &json!({"cwd":dir.path(),"transport":"stream"}),
        &json!({}),
        None,
        dir.path(),
        "assistant",
        false,
    )
    .unwrap();
    spawn_plan::lookout_role(&mut assistant, "Juno").unwrap();
    facade.prepare(&mut assistant, "one").await.unwrap();
    let record = auth::load(&facade.tokens).unwrap().remove(0);
    assert_eq!(record.metadata["lookout"], json!(true));
    facade.revoke("assistant", "one").await.unwrap();
    // One that reads what strangers wrote: only the reading tools are allowed
    // ahead, and a provider that would not ask goes without them.
    for provider in ["claude", "codex", "copilot"] {
        let mut plan = spawn_plan::resolve(
            &json!({"cwd":dir.path(),"provider":provider,"transport":"stream","toolsAsk":true}),
            &json!({}),
            None,
            dir.path(),
            "careful",
            false,
        )
        .unwrap();
        facade.prepare(&mut plan, "one").await.unwrap();
        assert_eq!(plan.metadata["settings"]["toolsAsk"], true);
        assert_eq!(plan.request["mcp"].is_string(), provider == "codex");
        if provider == "codex" {
            let args = plan.request["extra_args"].to_string();
            assert!(!args.contains("approval_mode"), "{args}");
        }
        if provider == "claude" {
            let args: Vec<_> = plan.request["extra_args"].as_array().unwrap().to_vec();
            let at = args.iter().position(|arg| arg == "--allowedTools").unwrap();
            let allowed: Vec<_> = args[at + 1].as_str().unwrap().split(',').collect();
            assert!(args.contains(&json!("--mcp-config")));
            assert!(allowed.contains(&"mcp__workspacer__help"));
            for tool in [
                "",
                "__spawn_agent",
                "__send_message",
                "__run_job",
                "__read_file",
            ] {
                let tool = format!("mcp__workspacer{tool}");
                assert!(!allowed.contains(&tool.as_str()), "{tool}");
            }
        }
        facade.revoke("careful", "one").await.unwrap();
    }
    let mut claude = spawn_plan::resolve(
        &json!({"cwd":dir.path()}),
        &json!({}),
        None,
        dir.path(),
        "claude",
        false,
    )
    .unwrap();
    workspacer_hub::services::workspace::library::Library::new(dir.path().to_owned()).save(&json!({"scope":"global","id":"custom","kind":"mcp","mcp":{"type":"stdio","command":"fixture","env":{"SECRET":"library-secret"}}})).unwrap();
    claude.mcp_item_ids = vec!["custom".into()];
    facade.prepare(&mut claude, "three").await.unwrap();
    let content: serde_json::Value =
        serde_json::from_slice(&std::fs::read(facade.directory.join("claude.json")).unwrap())
            .unwrap();
    let claude_token = auth::load(&facade.tokens)
        .unwrap()
        .into_iter()
        .find(|row| row.label == "session:claude")
        .unwrap();
    assert!(
        !claude.request["extra_args"]
            .to_string()
            .contains(&claude_token.token)
    );
    assert_eq!(
        content["mcpServers"]["workspacer"]["headers"]["Authorization"],
        format!("Bearer {}", claude_token.token)
    );
    assert!(
        content["mcpServers"]["workspacer"]["headers"]["Authorization"]
            .as_str()
            .unwrap()
            .starts_with("Bearer ")
    );
    // Without it Claude gives up on a tool after a minute.
    assert_eq!(
        content["mcpServers"]["workspacer"]["timeout"],
        workspacer_kernel::AGENT_TOOL_SECONDS * 1000
    );
    assert_eq!(
        content["mcpServers"]["custom"]["env"]["SECRET"],
        "library-secret"
    );
    assert!(
        !serde_json::to_string(&content)
            .unwrap()
            .contains("private-owner-health")
    );
    assert!(
        claude.request["extra_args"]
            .as_array()
            .unwrap()
            .contains(&json!("--strict-mcp-config"))
    );
    // Other users can read a terminal's command line too: the credential is in
    // the config file it names, never on it.
    let mut terminal = spawn_plan::resolve(
        &json!({"cwd":dir.path(),"transport":"pty"}),
        &json!({}),
        None,
        dir.path(),
        "terminal",
        false,
    )
    .unwrap();
    facade.prepare(&mut terminal, "four").await.unwrap();
    let argv = terminal.request["argv"].to_string();
    assert!(argv.contains("--mcp-config"), "{argv}");
    let record = auth::load(&facade.tokens)
        .unwrap()
        .into_iter()
        .find(|row| row.label == "session:terminal")
        .unwrap();
    assert!(!argv.contains(&record.token), "{argv}");
    facade.revoke("terminal", "four").await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(facade.directory.join("claude.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    auth::mint(&facade.tokens, auth::Scope::Operator, "owner-pairing").unwrap();
    auth::mint(&facade.tokens, auth::Scope::Operator, "session:legacy-live").unwrap();
    auth::mint(&facade.tokens, auth::Scope::Operator, "session:legacy-dead").unwrap();
    facade
        .sweep(&["legacy-live".to_string()].into_iter().collect())
        .await
        .unwrap();
    let remaining = auth::load(&facade.tokens).unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(remaining.iter().any(|r| r.label == "owner-pairing"));
    let mut manager = spawn_plan::resolve(
        &json!({"cwd":dir.path(),"provider":"codex","manager":true,"parentSessionId":"accidental-parent"}),
        &json!({"agents":{"fleetFullAccess":true}}), None, dir.path(), "manager", false,
    ).unwrap();
    facade
        .prepare(&mut manager, "manager-generation")
        .await
        .unwrap();
    let record = auth::load(&facade.tokens)
        .unwrap()
        .into_iter()
        .find(|row| row.label == "session:manager")
        .unwrap();
    assert_eq!(record.scope, "operator");
    assert_eq!(record.metadata["role"], "manager");
    assert_eq!(record.metadata["plugins"], json!(["*"]));
    assert!(!record.metadata.contains_key("yoloAllowed"));
    assert!(!record.metadata.contains_key("profilesAllowed"));
    assert_eq!(manager.request["yolo"], true);
    assert!(
        !manager.request["instructions"]
            .as_str()
            .unwrap()
            .contains("STRUCTURED WORKER ESCALATION CONTRACT")
    );
    task.abort();
}
#[tokio::test]
async fn mismatched_listener_cannot_mint_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener,axum::Router::new().route("/health",axum::routing::get(|headers:axum::http::HeaderMap| async move { assert!(headers.get("authorization").is_none()); axum::Json(json!({"status":"ok","service":"workspacer-rust-mcp-migration","hubConnected":true,"pluginCatalogReady":false})) }))).await.unwrap();
    });
    let facade = SessionFacade {
        endpoint: Some(format!("http://{address}/mcp").parse().unwrap()),
        expected_hub: "in-process".into(),
        readiness: workspacer_hub::services::launch::session_facade::Readiness::Legacy,
        tokens: dir.path().join("tokens.json"),
        directory: dir.path().join("mcp"),
        home: dir.path().join("unused-home"),
        instructions: "ready".into(),
        memory: None,
    };
    let mut plan = spawn_plan::resolve(
        &json!({"cwd":dir.path()}),
        &json!({}),
        None,
        dir.path(),
        "agent",
        false,
    )
    .unwrap();
    assert!(facade.prepare(&mut plan, "one").await.is_err());
    assert!(!facade.tokens.exists());
    task.abort();
}
#[test]
fn prompt_fragments_are_additive() {
    let mut args = vec![
        json!("claude"),
        json!("--append-system-prompt=profile"),
        json!("--model"),
        json!("opus"),
        json!("--append-system-prompt"),
        json!("facade"),
    ];
    compose_instructions(&mut args).unwrap();
    assert_eq!(
        args,
        vec![
            json!("claude"),
            json!("--model"),
            json!("opus"),
            json!("--append-system-prompt"),
            json!("profile\n\nfacade")
        ]
    );
}

#[test]
fn malformed_profile_prompt_pins_cannot_consume_host_flags() {
    let mut args = vec![
        json!("claude"),
        json!("--append-system-prompt"),
        json!("--model"),
        json!("opus"),
        json!("--append-system-prompt="),
        json!("--append-system-prompt=profile"),
        json!("--append-system-prompt"),
        json!("host contract"),
        json!("--session-id"),
        json!("owned-id"),
        json!("--append-system-prompt"),
    ];
    compose_instructions(&mut args).unwrap();
    assert_eq!(
        args,
        vec![
            json!("claude"),
            json!("--model"),
            json!("opus"),
            json!("--session-id"),
            json!("owned-id"),
            json!("--append-system-prompt"),
            json!("profile\n\nhost contract")
        ]
    );
    // A split-form empty value is a supplied fragment in the legacy helper;
    // only an empty inline spelling is omitted.
    let mut args = vec![
        json!("claude"),
        json!("--append-system-prompt"),
        json!(""),
        json!("--append-system-prompt=host"),
    ];
    compose_instructions(&mut args).unwrap();
    assert_eq!(
        args,
        vec![
            json!("claude"),
            json!("--append-system-prompt"),
            json!("\n\nhost")
        ]
    );
    let mut invalid = vec![json!("claude"), json!("--append-system-prompt"), json!(42)];
    assert!(compose_instructions(&mut invalid).is_err());
}

#[tokio::test]
async fn deliberately_disabled_facade_keeps_selected_servers_and_contracts_without_credentials() {
    use workspacer_hub::services::{
        launch::session_facade::Readiness, workspace::library::Library,
    };
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let mut facade = SessionFacade {
        endpoint: None,
        expected_hub: String::new(),
        readiness: Readiness::Disabled,
        tokens: root.path().join("tokens.json"),
        directory: root.path().join("session-mcp"),
        home: root.path().join("home"),
        instructions: "Owner-supplied instruction.".into(),
        memory: None,
    };
    Library::new(root.path().into()).save(&json!({"scope":"global","id":"custom","kind":"mcp","mcp":{"type":"stdio","command":"fixture-mcp","env":{"LIBRARY_ONLY":"preserved"}}})).unwrap();
    let mut plan=spawn_plan::resolve(&json!({"cwd":project,"provider":"claude","transport":"stream","mcpItemIds":["custom"],"resultSchema":{"type":"object"}}),&json!({}),None,root.path(),"disabled-agent",false).unwrap();
    plan.request["extra_args"] = json!(["--append-system-prompt", "Profile instruction."]);
    facade.prepare(&mut plan, "generation").await.unwrap();
    let servers: serde_json::Value = serde_json::from_slice(
        &std::fs::read(facade.directory.join("disabled-agent.json")).unwrap(),
    )
    .unwrap();
    assert!(servers["mcpServers"].get("workspacer").is_none());
    assert_eq!(
        servers["mcpServers"]["custom"]["env"]["LIBRARY_ONLY"],
        "preserved"
    );
    let args = plan.request["extra_args"].as_array().unwrap();
    assert!(args.contains(&json!("mcp__custom")));
    assert!(args.contains(&json!("--strict-mcp-config")));
    assert!(args.iter().any(|arg| {
        arg.as_str().is_some_and(|text| {
            text.contains("Profile instruction.") && text.contains("Owner-supplied instruction.")
        })
    }));
    assert!(
        plan.request["instructions"]
            .as_str()
            .unwrap()
            .contains("STRUCTURED RESULT CONTRACT")
    );
    assert!(
        !plan
            .request
            .to_string()
            .contains("with access to the local workspacer MCP facade")
    );
    assert!(!project.join(".workspacer/skills").exists());
    facade.sweep(&Default::default()).await.unwrap();
    facade.revoke("disabled-agent", "generation").await.unwrap();
    assert!(!facade.tokens.exists());
    let mut codex = spawn_plan::resolve(
        &json!({"cwd":project,"provider":"codex"}),
        &json!({}),
        None,
        root.path(),
        "codex-disabled",
        false,
    )
    .unwrap();
    facade.prepare(&mut codex, "two").await.unwrap();
    assert!(codex.request.get("mcp").is_none());
    facade.readiness = Readiness::Legacy;
    assert!(
        facade
            .prepare(&mut codex, "missing-configured-endpoint")
            .await
            .is_err()
    );
    assert!(!facade.tokens.exists());
    assert!(
        spawn_plan::resolve(
            &json!({"cwd":project,"provider":"pi"}),
            &json!({}),
            None,
            root.path(),
            "pi-disabled",
            false
        )
        .is_err()
    );
}
/// A Claude stream launch gets the facade's instructions exactly once: as
/// its system prompt. The `instructions` field (which the engine used to
/// prepend to the first user message) carries only the launch's contracts.
#[tokio::test]
async fn claude_stream_launch_carries_its_instructions_once() {
    use workspacer_hub::services::launch::session_facade::Readiness;
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let facade = SessionFacade {
        endpoint: None,
        expected_hub: String::new(),
        readiness: Readiness::Disabled,
        tokens: root.path().join("tokens.json"),
        directory: root.path().join("session-mcp"),
        home: root.path().join("home"),
        instructions: "Owner-supplied instruction.\n\nWith a blank line.".into(),
        memory: None,
    };
    for contract in [false, true] {
        let mut request = json!({"cwd":project,"provider":"claude","transport":"stream"});
        if contract {
            request["resultSchema"] = json!({"type":"object"});
        }
        let mut plan =
            spawn_plan::resolve(&request, &json!({}), None, root.path(), "once", false).unwrap();
        facade.prepare(&mut plan, "generation").await.unwrap();
        let wire = plan.request.to_string();
        assert_eq!(
            wire.matches("Owner-supplied instruction.").count(),
            1,
            "{wire}"
        );
        let args = plan.request["extra_args"].as_array().unwrap();
        let at = args
            .iter()
            .position(|arg| arg == "--append-system-prompt")
            .unwrap();
        assert!(
            args[at + 1]
                .as_str()
                .unwrap()
                .contains("Owner-supplied instruction.")
        );
        match plan.request["instructions"].as_str() {
            Some(rest) => {
                assert!(contract);
                assert!(rest.contains("STRUCTURED RESULT CONTRACT"));
            }
            None => assert!(!contract),
        }
    }
    // A provider with no system-prompt channel still gets them to prepend.
    let mut codex = spawn_plan::resolve(
        &json!({"cwd":project,"provider":"codex"}),
        &json!({}),
        None,
        root.path(),
        "codex-once",
        false,
    )
    .unwrap();
    facade.prepare(&mut codex, "generation").await.unwrap();
    assert!(
        codex.request["instructions"]
            .as_str()
            .unwrap()
            .contains("Owner-supplied instruction.")
    );
}

#[test]
fn concurrent_token_mutations_preserve_other_pairings() {
    let dir = tempfile::tempdir().unwrap();
    let path = Arc::new(dir.path().join("tokens.json"));
    let threads: Vec<_> = (0..12)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                auth::mint(&path, auth::Scope::Operator, &format!("pair-{i}")).unwrap()
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(auth::load(&path).unwrap().len(), 12);
    assert!(
        auth::update_records(&path, |records| -> anyhow::Result<()> {
            records.clear();
            anyhow::bail!("rollback")
        })
        .is_err()
    );
    assert_eq!(auth::load(&path).unwrap().len(), 12);
}

#[test]
fn credential_lock_child() {
    let Some(path) = std::env::var_os("WKS_TEST_CREDENTIAL_LOCK_PATH") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    auth::update_records(&path, |_| -> anyhow::Result<()> {
        std::fs::write(path.with_extension("ready"), "locked")?;
        std::thread::sleep(std::time::Duration::from_secs(300));
        Ok(())
    })
    .unwrap();
}
#[test]
fn killed_credential_writer_releases_advisory_lock_without_age_stealing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tokens.json");
    auth::mint(&path, auth::Scope::Operator, "before").unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &exact_name!("credential_lock_child"),
            "--nocapture",
        ])
        .env("WKS_TEST_CREDENTIAL_LOCK_PATH", &path)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !path.with_extension("ready").exists() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("credential helper failed to acquire lock");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    auth::mint(&path, auth::Scope::Operator, "after").unwrap();
    assert_eq!(auth::load(&path).unwrap().len(), 2);
    assert!(dir.path().join("tokens.json.lock").exists());
}

#[tokio::test]
async fn exact_health_status_and_identity_are_rechecked_before_mint_and_recover_without_cache() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode, Uri},
        routing::get,
    };
    use serde_json::Value;
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let good = json!({"status":"ok","service":"workspacer-mcp-facade","hubConnected":true,"pluginCatalogReady":true,"listenAddr":address.to_string(),"hubUrl":"expected-hub"});
    let state = Arc::new(Mutex::new((StatusCode::OK, good.clone())));
    let calls = Arc::new(AtomicUsize::new(0));
    let served = state.clone();
    let counted = calls.clone();
    let app = Router::new().route(
        "/health",
        get(move |headers: HeaderMap, uri: Uri| {
            let (status, body) = served.lock().unwrap().clone();
            counted.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(headers.get("authorization").is_none());
                assert!(uri.query().is_none());
                (status, Json(body))
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let facade = SessionFacade {
        endpoint: Some(
            format!("http://{address}/mcp?keep=1&t=old-credential#fragment")
                .parse()
                .unwrap(),
        ),
        expected_hub: "expected-hub".into(),
        readiness: workspacer_hub::services::launch::session_facade::Readiness::Legacy,
        tokens: root.path().join("tokens.json"),
        directory: root.path().join("mcp"),
        home: root.path().join("unused-home"),
        instructions: String::new(),
        memory: None,
    };
    let plan = |id: &str| {
        spawn_plan::resolve(
            &json!({"cwd":root.path(),"provider":"codex"}),
            &json!({}),
            None,
            root.path(),
            id,
            false,
        )
        .unwrap()
    };
    for status in [
        StatusCode::CREATED,
        StatusCode::ACCEPTED,
        StatusCode::FOUND,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        *state.lock().unwrap() = (status, good.clone());
        let mut candidate = plan("bad-status");
        assert!(
            facade.prepare(&mut candidate, "bad-status").await.is_err(),
            "{status}"
        );
        assert!(!facade.tokens.exists());
        assert!(candidate.request.get("mcp").is_none());
    }
    for (key, bad) in [
        ("status", json!("starting")),
        ("service", json!("different-service")),
        ("hubConnected", json!(false)),
        ("pluginCatalogReady", json!(false)),
        ("listenAddr", json!("127.0.0.1:1")),
        ("hubUrl", json!("other-hub")),
    ] {
        let mut body = good.clone();
        body[key] = bad;
        *state.lock().unwrap() = (StatusCode::OK, body);
        assert!(
            facade
                .prepare(&mut plan("bad-identity"), "bad-identity")
                .await
                .is_err(),
            "{key}"
        );
        assert!(!facade.tokens.exists());
    }
    *state.lock().unwrap() = (StatusCode::OK, good.clone());
    let mut first = plan("first");
    facade.prepare(&mut first, "first").await.unwrap();
    let records = auth::load(&facade.tokens).unwrap();
    assert_eq!(records.len(), 1);
    let endpoint: url::Url = first.request["mcp"].as_str().unwrap().parse().unwrap();
    assert_eq!(endpoint.query_pairs().filter(|(k, _)| k == "t").count(), 1);
    assert!(
        endpoint
            .query_pairs()
            .any(|(k, v)| k == "t" && v == records[0].token)
    );
    assert!(endpoint.query_pairs().any(|(k, v)| k == "keep" && v == "1"));
    let before = std::fs::read(&facade.tokens).unwrap();
    let mut down = good.clone();
    down["pluginCatalogReady"] = Value::Bool(false);
    *state.lock().unwrap() = (StatusCode::OK, down);
    assert!(facade.prepare(&mut plan("down"), "down").await.is_err());
    assert_eq!(std::fs::read(&facade.tokens).unwrap(), before);
    *state.lock().unwrap() = (StatusCode::OK, good);
    facade
        .prepare(&mut plan("recovered"), "recovered")
        .await
        .unwrap();
    assert_eq!(auth::load(&facade.tokens).unwrap().len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 13);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn failed_launch_and_retrying_end_cleanup_use_real_generation_credentials() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use workspacer_hub::services::launch::agent_lifecycle::{LaunchEngine, Lifecycle, Operation};
    struct Engine {
        fail: AtomicBool,
        tokens: std::path::PathBuf,
    }
    impl LaunchEngine for Engine {
        fn sessions(&self) -> Operation<'_, serde_json::Value> {
            Box::pin(async { Ok(json!([])) })
        }
        fn spawn<'a>(&'a self, plan: &'a spawn_plan::Plan) -> Operation<'a, serde_json::Value> {
            Box::pin(async move {
                let records = auth::load(&self.tokens)?;
                assert!(
                    records
                        .iter()
                        .any(|r| r.label == format!("session:{}", plan.session_id))
                );
                if self.fail.load(Ordering::SeqCst) {
                    anyhow::bail!("injected engine failure after credential mint");
                }
                Ok(json!({"session_id":plan.session_id}))
            })
        }
        fn stop<'a>(&'a self, _: &'a str) -> Operation<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().route("/health", axum::routing::get(move || async move {
            axum::Json(json!({"status":"ok","service":"workspacer-mcp-facade","hubConnected":true,"pluginCatalogReady":true,"listenAddr":address.to_string(),"hubUrl":"in-process"}))
        }))).await.unwrap();
    });
    for provider in ["claude", "codex"] {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens.json");
        let facade = Arc::new(SessionFacade {
            endpoint: Some(format!("http://{address}/mcp").parse().unwrap()),
            expected_hub: "in-process".into(),
            readiness: workspacer_hub::services::launch::session_facade::Readiness::Legacy,
            tokens: tokens.clone(),
            directory: dir.path().join("mcp"),
            home: dir.path().join("unused-home"),
            instructions: String::new(),
            memory: None,
        });
        let engine = Arc::new(Engine {
            fail: AtomicBool::new(true),
            tokens: tokens.clone(),
        });
        let lifecycle =
            Lifecycle::open(dir.path().join("journal.json"), engine.clone(), facade).unwrap();
        let plan = || {
            spawn_plan::resolve(
                &json!({"cwd":dir.path(),"provider":provider}),
                &json!({}),
                None,
                dir.path(),
                "agent",
                false,
            )
            .unwrap()
        };
        assert!(
            lifecycle
                .launch(plan())
                .await
                .unwrap_err()
                .to_string()
                .contains("engine failure")
        );
        assert!(auth::load(&tokens).unwrap().is_empty());
        engine.fail.store(false, Ordering::SeqCst);
        lifecycle.launch(plan()).await.unwrap();
        let generation = lifecycle.records()["agent"].generation.clone();
        let bytes = std::fs::read(&tokens).unwrap();
        assert_eq!(auth::load(&tokens).unwrap().len(), 1);
        let backup = dir.path().join("tokens-backup.json");
        std::fs::rename(&tokens, &backup).unwrap();
        std::fs::create_dir(&tokens).unwrap();
        assert!(lifecycle.stopped("agent", &generation).await.is_err());
        assert!(lifecycle.records()["agent"].revocation_pending);
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        std::fs::remove_dir(&tokens).unwrap();
        std::fs::rename(&backup, &tokens).unwrap();
        assert!(lifecycle.stopped("agent", &generation).await.unwrap());
        assert!(!lifecycle.records()["agent"].revocation_pending);
        assert!(auth::load(&tokens).unwrap().is_empty());
        // A duplicate stop after durable success must not revisit the store.
        std::fs::remove_file(&tokens).unwrap();
        std::fs::create_dir(&tokens).unwrap();
        assert!(lifecycle.stopped("agent", &generation).await.unwrap());
    }
    server.abort();
}

/// `agents.sharedMemory`: Claude and Codex launch with the shared notes in
/// place of their own memory; terminals, other Providers, the Lookout and a
/// checkout of somebody else's code launch as before.
#[tokio::test]
async fn shared_memory_replaces_the_providers_own_only_where_it_is_given() {
    use workspacer_hub::services::workspace::memory::Memory;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().route("/health", axum::routing::get(move || async move {
            axum::Json(json!({"status":"ok","service":"workspacer-mcp-facade","hubConnected":true,"pluginCatalogReady":true,"listenAddr":address.to_string(),"hubUrl":"in-process"}))
        }))).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    let project = folder
        .to_str()
        .unwrap()
        .trim_start_matches(r"\\?\")
        .to_owned();
    let tokens = dir.path().join("tokens.json");
    let file = dir.path().join("project-memory.json");
    let note = |project: &str, text: &str| json!({"id":"n1","key":"tests","text":text,"project":project,"at":0,"provider":"codex","sessionId":"s"});
    std::fs::write(
        &file,
        json!({"version":2,"notes":[
            note(&project, "Run make fixtures first."),
            note("/elsewhere", "Not here."),
            json!({"id":"n2","key":"style","text":"Short answers.","at":0,"provider":"claude","sessionId":"s"}),
        ]}).to_string(),
    )
    .unwrap();
    let facade = |memory: Option<Arc<Memory>>| SessionFacade {
        endpoint: Some(format!("http://{address}/mcp").parse().unwrap()),
        expected_hub: "in-process".into(),
        readiness: workspacer_hub::services::launch::session_facade::Readiness::Legacy,
        tokens: tokens.clone(),
        directory: dir.path().join("mcp"),
        home: dir.path().join("unused-home"),
        instructions: String::new(),
        memory,
    };
    let given = facade(Some(Memory::open(dir.path(), tokens.clone(), || true)));
    let resolve = |params: serde_json::Value, on: serde_json::Value| {
        let mut params = params;
        params["cwd"] = json!(dir.path());
        let config = json!({"agents": {"sharedMemory": on}});
        spawn_plan::resolve(&params, &config, None, dir.path(), "agent", false).unwrap()
    };
    // What the launch carries, and what its credential lets it use.
    let launch = async |facade: &SessionFacade, mut plan: spawn_plan::Plan| {
        facade.prepare(&mut plan, "one").await.unwrap();
        let record = auth::load(&tokens).unwrap().pop().unwrap();
        let access = record.metadata.get("memory").cloned();
        (plan.request.to_string(), access)
    };
    for (provider, off) in [
        ("claude", "CLAUDE_CODE_DISABLE_AUTO_MEMORY\":\"1"),
        ("codex", "features.memories=false"),
    ] {
        let plan = |on| resolve(json!({"provider": provider}), on);
        let (request, access) = launch(&given, plan(json!(true))).await;
        assert!(request.contains(off), "{request}");
        // Codex would ask before every note; Claude is allowed the facade.
        assert_eq!(
            request.matches(r#".approval_mode=\"approve\""#).count(),
            if provider == "codex" { 3 } else { 0 },
            "{request}"
        );
        assert_eq!(request.matches("# Shared memory").count(), 1, "{request}");
        assert!(request.contains("- tests: Run make fixtures first. (id n1, 1970-01-01)"));
        assert!(request.contains("- style: Short answers. (id n2, 1970-01-01)"));
        assert!(!request.contains("Not here."));
        assert_eq!(
            access.unwrap(),
            json!({"project": project, "provider": provider})
        );

        let mut lookout = plan(json!(true));
        lookout.metadata["lookout"] = json!(true);
        let mut isolated = plan(json!(true));
        isolated.isolated = true;
        let mut without = vec![
            ("off", launch(&given, plan(json!(false))).await),
            ("not a yes", launch(&given, plan(json!("true"))).await),
            ("the Lookout", launch(&given, lookout).await),
            ("someone else's code", launch(&given, isolated).await),
        ];
        let terminal = resolve(
            json!({"provider": provider, "transport": "pty"}),
            json!(true),
        );
        without.push(("a terminal", launch(&given, terminal).await));
        // Notes that cannot be had leave the Provider's own memory on.
        let unknown = tempfile::tempdir().unwrap();
        std::fs::write(
            unknown.path().join("project-memory.json"),
            r#"{"version":9,"notes":[]}"#,
        )
        .unwrap();
        let broken = facade(Some(Memory::open(unknown.path(), tokens.clone(), || true)));
        without.push(("unreadable", launch(&broken, plan(json!(true))).await));
        for (why, (request, access)) in without {
            assert!(!request.contains(off), "{provider}, {why}: {request}");
            assert!(!request.contains("Shared memory"), "{provider}, {why}");
            assert_eq!(access, None, "{provider}, {why}");
        }
    }
    let other = resolve(json!({"provider": "copilot"}), json!(true));
    assert!(!other.shared_memory);
    server.abort();
}

#[tokio::test]
async fn worker_escalation_survives_facade_preparation_and_profile_prompt_forms() {
    let captured: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/worker-escalation-prompt.json")).unwrap();
    let expected = captured["prompt"].as_str().unwrap();
    assert!(expected.len() > 900);
    assert!(captured["literalCount"].as_u64().unwrap() > 5);
    assert_eq!(
        workspacer_hub::services::fleet::worker_results::ESCALATION_CONTRACT,
        expected
    );
    let mut checked = 0;
    use workspacer_hub::services::{
        accounts::profiles::Profile, launch::session_facade::Readiness,
    };
    let dir = tempfile::tempdir().unwrap();
    let facade = SessionFacade {
        endpoint: None,
        expected_hub: String::new(),
        readiness: Readiness::Disabled,
        tokens: dir.path().join("tokens.json"),
        directory: dir.path().join("mcp"),
        home: dir.path().join("home"),
        instructions: "Additional host instruction".into(),
        memory: None,
    };
    for (provider, transport) in [
        ("codex", "stream"),
        ("copilot", "stream"),
        ("claude", "pty"),
    ] {
        for extras in [
            vec!["--append-system-prompt", "PROFILE"],
            vec!["--append-system-prompt=PROFILE"],
        ] {
            let profile = Profile {
                extra_args: extras.into_iter().map(str::to_owned).collect(),
                ..Default::default()
            };
            let mut plan = spawn_plan::resolve(&json!({"cwd":dir.path(),"provider":provider,"transport":transport,"parentSessionId":"manager"}), &json!({}), Some(&profile), dir.path(), "worker", false).unwrap();
            facade.prepare(&mut plan, "generation").await.unwrap();
            let instructions = if provider == "claude" {
                let argv = plan.request["argv"].as_array().unwrap();
                assert_eq!(
                    argv.iter()
                        .filter(|arg| arg
                            .as_str()
                            .is_some_and(|s| s.starts_with("--append-system-prompt")))
                        .count(),
                    1
                );
                let position = argv
                    .iter()
                    .position(|arg| arg == "--append-system-prompt")
                    .unwrap();
                let prompt = argv[position + 1].as_str().unwrap();
                assert!(prompt.find("PROFILE").unwrap() < prompt.find("wks-escalation").unwrap());
                assert!(prompt.contains("Additional host instruction"));
                prompt
            } else {
                plan.request["instructions"].as_str().unwrap()
            };
            assert!(instructions.contains("wks-escalation"));
            assert!(instructions.contains("requiredAuthorityOrDecision"));
            assert!(
                instructions.contains(expected),
                "full captured prompt must survive facade preparation"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 6);
    assert!(!facade.tokens.exists());
}

#[tokio::test]
async fn ignore_external_mcp_makes_every_claude_launch_strict() {
    let dir = tempfile::tempdir().unwrap();
    let facade = SessionFacade {
        endpoint: None,
        expected_hub: "in-process".into(),
        readiness: workspacer_hub::services::launch::session_facade::Readiness::Disabled,
        tokens: dir.path().join("tokens.json"),
        directory: dir.path().join("mcp"),
        home: dir.path().join("unused-home"),
        instructions: String::new(),
        memory: None,
    };
    let strict = |plan: &spawn_plan::Plan, arguments: &str| {
        plan.request[arguments]
            .as_array()
            .is_some_and(|argv| argv.contains(&json!("--strict-mcp-config")))
    };
    for (config, provider, expected) in [
        (json!({}), "claude", false),
        (
            json!({"agents":{"ignoreExternalMcp":false}}),
            "claude",
            false,
        ),
        (json!({"agents":{"ignoreExternalMcp":true}}), "claude", true),
        (json!({"agents":{"ignoreExternalMcp":true}}), "codex", false),
    ] {
        for (transport, arguments) in [("stream", "extra_args"), ("pty", "argv")] {
            let mut plan = spawn_plan::resolve(
                &json!({"cwd":dir.path(),"provider":provider,"transport":transport}),
                &config,
                None,
                dir.path(),
                "session",
                false,
            )
            .unwrap();
            let case = format!("{config} {provider} {transport}");
            assert_eq!(plan.strict_mcp, expected, "{case}");
            facade.prepare(&mut plan, "one").await.unwrap();
            assert_eq!(strict(&plan, arguments), expected, "{case}");
        }
    }
}
/// Preparation's file steps run side by side; a failed one still fails the
/// launch before anything is handed to the provider. Multi-thread, as in the
/// hub: the steps then run with the worker's other tasks moved off it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_preparation_step_fails_the_launch_and_adds_no_arguments() {
    use workspacer_hub::services::{
        launch::session_facade::Readiness, workspace::library::Library,
    };
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    // The session MCP directory cannot be made: a file has its name.
    let directory = root.path().join("session-mcp");
    std::fs::write(&directory, b"").unwrap();
    let facade = SessionFacade {
        endpoint: None,
        expected_hub: String::new(),
        readiness: Readiness::Disabled,
        tokens: root.path().join("tokens.json"),
        directory: directory.clone(),
        home: root.path().join("home"),
        instructions: String::new(),
        memory: None,
    };
    Library::new(root.path().into())
        .save(&json!({"scope":"global","id":"custom","kind":"mcp","mcp":{"type":"stdio","command":"fixture-mcp"}}))
        .unwrap();
    let resolve = || {
        spawn_plan::resolve(&json!({"cwd":project,"provider":"claude","transport":"stream","mcpItemIds":["custom"]}),&json!({}),None,root.path(),"agent",false).unwrap()
    };
    let mut plan = resolve();
    let before = plan.request.clone();
    assert!(facade.prepare(&mut plan, "generation").await.is_err());
    assert_eq!(plan.request, before);
    // The same launch with a writable directory carries its MCP file.
    std::fs::remove_file(&directory).unwrap();
    let mut plan = resolve();
    facade.prepare(&mut plan, "generation").await.unwrap();
    let args = plan.request["extra_args"].as_array().unwrap();
    let path = facade.directory.join("agent.json");
    assert!(args.contains(&json!("--mcp-config")) && args.contains(&json!(path)));
    assert!(path.is_file());
}

/// Preparation mints the session's credential and writes its MCP file side
/// by side. When the write fails after the mint succeeded, the launch fails
/// before the provider is asked, and the credential that was minted is
/// revoked: nothing outlives a launch that never happened.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_credential_minted_beside_a_failed_mcp_write_is_revoked() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use workspacer_hub::services::launch::agent_lifecycle::{LaunchEngine, Lifecycle, Operation};
    struct Engine(AtomicUsize);
    impl LaunchEngine for Engine {
        fn sessions(&self) -> Operation<'_, serde_json::Value> {
            Box::pin(async { Ok(json!([])) })
        }
        fn spawn<'a>(&'a self, plan: &'a spawn_plan::Plan) -> Operation<'a, serde_json::Value> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(json!({"session_id":plan.session_id})) })
        }
        fn stop<'a>(&'a self, _: &'a str) -> Operation<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().route("/health", axum::routing::get(move || async move {
            axum::Json(json!({"status":"ok","service":"workspacer-mcp-facade","hubConnected":true,"pluginCatalogReady":true,"listenAddr":address.to_string(),"hubUrl":"in-process"}))
        }))).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    // The session MCP directory cannot be made: a file has its name.
    let directory = dir.path().join("mcp");
    std::fs::write(&directory, b"").unwrap();
    let facade = || SessionFacade {
        endpoint: Some(format!("http://{address}/mcp").parse().unwrap()),
        expected_hub: "in-process".into(),
        readiness: workspacer_hub::services::launch::session_facade::Readiness::Legacy,
        tokens: tokens.clone(),
        directory: directory.clone(),
        home: dir.path().join("unused-home"),
        instructions: String::new(),
        memory: None,
    };
    let plan = || {
        spawn_plan::resolve(
            &json!({"cwd":dir.path(),"provider":"claude","transport":"stream"}),
            &json!({}),
            None,
            dir.path(),
            "agent",
            false,
        )
        .unwrap()
    };
    // Preparation alone: the mint went through beside the write that failed.
    let mut prepared = plan();
    let before = prepared.request.clone();
    assert!(facade().prepare(&mut prepared, "one").await.is_err());
    assert_eq!(prepared.request, before, "a failed step adds no arguments");
    let minted = auth::load(&tokens).unwrap();
    assert_eq!(minted.len(), 1, "the credential step ran and succeeded");
    assert_eq!(minted[0].label, "session:agent");
    facade().revoke("agent", "one").await.unwrap();
    assert!(auth::load(&tokens).unwrap().is_empty());

    // The launch around it: the provider is never asked, and the credential
    // its preparation minted is gone again.
    let engine = Arc::new(Engine(AtomicUsize::new(0)));
    let lifecycle = Lifecycle::open(
        dir.path().join("journal.json"),
        engine.clone(),
        Arc::new(facade()),
    )
    .unwrap();
    assert!(lifecycle.launch(plan()).await.is_err());
    assert_eq!(engine.0.load(Ordering::SeqCst), 0);
    assert!(
        auth::load(&tokens).unwrap().is_empty(),
        "a failed preparation revokes what it minted"
    );

    // With the directory writable the same launch goes through.
    std::fs::remove_file(&directory).unwrap();
    lifecycle.launch(plan()).await.unwrap();
    assert_eq!(engine.0.load(Ordering::SeqCst), 1);
    assert_eq!(auth::load(&tokens).unwrap().len(), 1);
    assert!(directory.join("agent.json").is_file());
    server.abort();
    let _ = server.await;
}

/// A resume is not written to the launch journal until its preparation is
/// done. A hub that dies in between has minted a credential the journal
/// knows nothing about. The restart's reconcile sweeps it against the live
/// set, and the session's earlier record still stands, so it resumes again.
#[tokio::test]
async fn a_crash_during_a_resumes_preparation_leaves_a_credential_the_restart_sweeps() {
    use workspacer_hub::services::launch::agent_lifecycle::{
        LaunchEngine, LaunchPreparation, Lifecycle, Operation, Phase,
    };
    struct Engine;
    impl LaunchEngine for Engine {
        // Nothing is live: after the restart, and before any launch here.
        fn sessions(&self) -> Operation<'_, serde_json::Value> {
            Box::pin(async { Ok(json!([])) })
        }
        fn spawn<'a>(&'a self, plan: &'a spawn_plan::Plan) -> Operation<'a, serde_json::Value> {
            Box::pin(async move { Ok(json!({"session_id":plan.session_id})) })
        }
        fn stop<'a>(&'a self, _: &'a str) -> Operation<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    /// The real preparation, in a hub that stops right after it.
    struct DiesAfterPreparing(SessionFacade);
    impl LaunchPreparation for DiesAfterPreparing {
        fn prepare<'a>(
            &'a self,
            plan: &'a mut spawn_plan::Plan,
            generation: &'a str,
        ) -> Operation<'a, ()> {
            Box::pin(async move {
                self.0.prepare(plan, generation).await?;
                std::future::pending().await
            })
        }
        fn revoke<'a>(&'a self, session: &'a str, generation: &'a str) -> Operation<'a, ()> {
            self.0.revoke(session, generation)
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().route("/health", axum::routing::get(move || async move {
            axum::Json(json!({"status":"ok","service":"workspacer-mcp-facade","hubConnected":true,"pluginCatalogReady":true,"listenAddr":address.to_string(),"hubUrl":"in-process"}))
        }))).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    let journal = dir.path().join("journal.json");
    let facade = || SessionFacade {
        endpoint: Some(format!("http://{address}/mcp").parse().unwrap()),
        expected_hub: "in-process".into(),
        readiness: workspacer_hub::services::launch::session_facade::Readiness::Legacy,
        tokens: tokens.clone(),
        directory: dir.path().join("mcp"),
        home: dir.path().join("unused-home"),
        instructions: String::new(),
        memory: None,
    };
    // No admission evidence: what a resume's plan looks like to the journal.
    let plan = || {
        spawn_plan::resolve(
            &json!({"cwd":dir.path(),"provider":"codex"}),
            &json!({}),
            None,
            dir.path(),
            "agent",
            false,
        )
        .unwrap()
    };

    // The session's first life: launched, then stopped, credential revoked.
    let first = Lifecycle::open(journal.clone(), Arc::new(Engine), Arc::new(facade())).unwrap();
    first.launch(plan()).await.unwrap();
    let generation = first.records()["agent"].generation.clone();
    assert!(first.stopped("agent", &generation).await.unwrap());
    assert!(auth::load(&tokens).unwrap().is_empty());
    let on_disk = std::fs::read(&journal).unwrap();
    drop(first);

    // The resume, in a hub that dies once preparation has minted.
    let dying = Lifecycle::open(
        journal.clone(),
        Arc::new(Engine),
        Arc::new(DiesAfterPreparing(facade())),
    )
    .unwrap();
    let resume = tokio::spawn({
        let dying = dying.clone();
        let plan = plan();
        async move { dying.launch(plan).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while auth::load(&tokens).is_ok_and(|records| records.is_empty()) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("preparation mints the resume's credential");
    let minted = auth::load(&tokens).unwrap();
    assert_eq!(minted.len(), 1);
    assert_ne!(minted[0].metadata["generation"], json!(generation));
    assert_eq!(
        std::fs::read(&journal).unwrap(),
        on_disk,
        "the resume's attempt is not on disk: the earlier record stands"
    );
    resume.abort();

    // The restart: the journal knows the stopped session only, the engine
    // has nothing live, and the stray credential is swept.
    let restarted = Lifecycle::open(journal.clone(), Arc::new(Engine), Arc::new(facade())).unwrap();
    let record = restarted.record("agent").unwrap();
    assert_eq!(record.generation, generation);
    assert!(matches!(record.phase, Phase::Stopped));
    restarted.reconcile().await.unwrap();
    assert!(
        auth::load(&tokens).unwrap().is_empty(),
        "the credential of a launch nobody recorded is swept"
    );
    // And the session resumes.
    restarted.launch(plan()).await.unwrap();
    assert!(matches!(
        restarted.record("agent").unwrap().phase,
        Phase::Running
    ));
    assert_eq!(auth::load(&tokens).unwrap().len(), 1);
    server.abort();
    let _ = server.await;
}
