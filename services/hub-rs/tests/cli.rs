use clap::{CommandFactory, Parser};
use serde_json::{Value, json};
use workspacer_hub::{
    Hub, Options, Status,
    auth::{self, Scope},
    cli::{
        Command, CommandLine, execute, load_or_create_host_token, load_or_create_host_token_after,
        plan_serve,
    },
};
#[test]
fn cli_preserves_flag_order_and_requires_explicit_database_for_alternate_ports() {
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "serve",
        "--claudemon-api-port",
        "9001",
        "--config-dir",
        "/tmp/fixture",
    ])
    .unwrap();
    let Command::Serve(serve) = &args.command else {
        panic!()
    };
    assert!(plan_serve(&args, serve).is_err());
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "serve",
        "--claudemon-api-port",
        "9001",
        "--claudemon-db-path",
        "/tmp/fixture.sqlite",
        "--config-dir",
        "/tmp/fixture",
    ])
    .unwrap();
    let Command::Serve(serve) = &args.command else {
        panic!()
    };
    assert_eq!(plan_serve(&args, serve).unwrap().api_port, 9001);
    assert!(plan_serve(&args, serve).unwrap().tls.is_none());
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "jobs",
        "enable",
        "job-prefix",
        "--hub-port",
        "9010",
    ])
    .unwrap();
    assert_eq!(args.hub_port, 9010);
    assert!(
        CommandLine::try_parse_from([
            "workspacer-rust",
            "token",
            "facade-authority",
            "--label",
            "service"
        ])
        .is_err()
    );
}
fn serve_plan(argv: &[&str]) -> anyhow::Result<workspacer_hub::cli::ServePlan> {
    let mut full = vec!["workspacer-rust", "serve", "--hub-only"];
    full.extend_from_slice(argv);
    let args = CommandLine::try_parse_from(full)?;
    let Command::Serve(serve) = &args.command else {
        panic!()
    };
    plan_serve(&args, serve)
}
#[test]
fn plain_http_off_this_machine_is_refused_unless_encrypted_or_explicitly_allowed() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().to_str().unwrap();
    // This machine and the tailnet (WireGuard-encrypted) need nothing.
    for host in [
        "127.0.0.1",
        "localhost",
        "::1",
        "100.101.102.103",
        "fd7a:115c:a1e0::1",
    ] {
        assert!(
            serve_plan(&["--host", host, "--config-dir", config]).is_ok(),
            "{host}"
        );
    }
    // Every interface, a LAN address or a public one: refused, and the
    // refusal says what to do instead.
    for host in ["0.0.0.0", "::", "192.168.1.20", "100.128.0.1", "8.8.8.8"] {
        let error = serve_plan(&["--host", host, "--config-dir", config])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("refusing to serve plain HTTP"),
            "{host}: {error}"
        );
        assert!(error.contains("--allow-insecure-remote"), "{error}");
        assert!(error.contains("--tls-cert"), "{error}");
    }
    let allowed = serve_plan(&[
        "--host",
        "0.0.0.0",
        "--config-dir",
        config,
        "--allow-insecure-remote",
    ])
    .unwrap();
    assert!(allowed.listen.ip().is_unspecified());
    assert!(allowed.tls.is_none());
    // TLS lifts the refusal; the two TLS flags only travel together.
    let tls = serve_plan(&[
        "--host",
        "0.0.0.0",
        "--config-dir",
        config,
        "--tls-cert",
        "/certs/hub.pem",
        "--tls-key",
        "/certs/hub.key",
    ])
    .unwrap();
    assert_eq!(
        tls.tls,
        Some(("/certs/hub.pem".into(), "/certs/hub.key".into()))
    );
    assert!(serve_plan(&["--tls-cert", "/certs/hub.pem", "--config-dir", config]).is_err());
    assert!(serve_plan(&["--tls-key", "/certs/hub.key", "--config-dir", config]).is_err());
    // The config keys stand in for the flags, also only as a pair.
    std::fs::write(
        root.path().join("config.yaml"),
        "remote:\n  tlsCert: /etc/hub/cert.pem\n  tlsKey: /etc/hub/key.pem\n",
    )
    .unwrap();
    let configured = serve_plan(&["--host", "0.0.0.0", "--config-dir", config]).unwrap();
    assert_eq!(
        configured.tls,
        Some(("/etc/hub/cert.pem".into(), "/etc/hub/key.pem".into()))
    );
    std::fs::write(
        root.path().join("config.yaml"),
        "remote:\n  tlsCert: /etc/hub/cert.pem\n  tlsKey: ''\n",
    )
    .unwrap();
    assert!(
        serve_plan(&["--config-dir", config])
            .unwrap_err()
            .to_string()
            .contains("must be set together")
    );
}
#[test]
fn host_identity_first_run_empty_directories_state_loss_and_concurrent_creation() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("plugins")).unwrap();
    let token = load_or_create_host_token(root.path(), false).unwrap();
    assert_eq!(
        token,
        load_or_create_host_token(root.path(), false).unwrap()
    );
    std::fs::write(root.path().join("config.yaml"), "{}").unwrap();
    std::fs::remove_file(root.path().join("remote-token")).unwrap();
    assert!(
        load_or_create_host_token(root.path(), false)
            .unwrap_err()
            .to_string()
            .contains("STATE LOSS")
    );
    assert_ne!(token, load_or_create_host_token(root.path(), true).unwrap());
    let root = tempfile::tempdir().unwrap();
    let results = std::thread::scope(|scope| {
        let mut workers = vec![];
        for _ in 0..6 {
            workers.push(scope.spawn(|| load_or_create_host_token(root.path(), false).unwrap()));
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
    });
    assert_eq!(results.len(), 1);
}
#[test]
fn host_identity_judges_state_loss_by_the_directory_before_this_start() {
    use workspacer_hub::state_loss::Snapshot;
    // Fresh: whatever this start writes after its snapshot is not evidence.
    let root = tempfile::tempdir().unwrap();
    let before = Snapshot::take(root.path());
    std::fs::write(root.path().join("config.yaml"), "{}").unwrap();
    std::fs::write(root.path().join("hub-port"), "7895\n").unwrap();
    load_or_create_host_token_after(root.path(), false, &before).unwrap();
    // Established: state from an earlier start still refuses a new identity.
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("tokens.json"), "[]").unwrap();
    let before = Snapshot::take(root.path());
    let error = load_or_create_host_token_after(root.path(), false, &before).unwrap_err();
    assert!(error.to_string().contains("STATE LOSS"), "{error:#}");
}

/// The desktop app's data folder: a configuration written before the first
/// start (by hand, an installer, a test harness) is no evidence that an
/// identity ever existed, so the first start mints one. A server keeps
/// counting it, since its bootstrap re-seeds config on every boot. Any file
/// a start that had an identity leaves behind still refuses on both, and the
/// refusal names what it found and the ways forward.
#[test]
fn a_preseeded_config_alone_is_a_lost_identity_only_off_the_desktop() {
    use workspacer_hub::{cli::load_or_create_desktop_host_token_after, state_loss::Snapshot};
    let seeded = || {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("config.yaml"),
            "claude:\n  defaultModel: haiku\n",
        )
        .unwrap();
        std::fs::write(root.path().join("config.yaml.lock"), "").unwrap();
        root
    };
    let root = seeded();
    let before = Snapshot::take(root.path());
    let error = load_or_create_host_token_after(root.path(), false, &before)
        .unwrap_err()
        .to_string();
    assert!(error.contains("STATE LOSS"), "{error}");
    assert!(error.contains("config.yaml"), "names the evidence: {error}");
    assert!(
        error.contains("--allow-new-token"),
        "serve's own flag: {error}"
    );
    assert!(error.contains("wrote config.yaml yourself"), "{error}");
    let root = seeded();
    let before = Snapshot::take(root.path());
    let token = load_or_create_desktop_host_token_after(root.path(), false, &before).unwrap();
    assert!(!token.is_empty());
    assert_eq!(
        std::fs::read_to_string(root.path().join("remote-token"))
            .unwrap()
            .trim(),
        token
    );
    // The same folder later restored without its token: refused.
    for evidence in ["tokens.json", "hub-port", "vapid.json", "peers.json"] {
        let root = seeded();
        std::fs::write(root.path().join(evidence), "[]").unwrap();
        let before = Snapshot::take(root.path());
        let error = load_or_create_desktop_host_token_after(root.path(), false, &before)
            .unwrap_err()
            .to_string();
        assert!(error.contains("STATE LOSS"), "{error}");
        assert!(error.contains(evidence), "names the evidence: {error}");
        assert!(!error.contains("config.yaml"), "{error}");
        // The app takes no flags: only its environment's escape is named.
        assert!(!error.contains("--allow-new-token"), "{error}");
        assert!(!error.contains("--token"), "{error}");
        assert!(error.contains("WORKSPACER_ALLOW_NEW_TOKEN=1"), "{error}");
        assert!(!root.path().join("remote-token").exists());
        load_or_create_desktop_host_token_after(root.path(), true, &before).unwrap();
    }
}
#[tokio::test]
async fn token_commands_redact_lists_and_reject_session_facade_authority() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tokens.json");
    let path = path.to_str().unwrap();
    let mut out = vec![];
    let mut err = vec![];
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "token",
        "create",
        "--scope",
        "operator",
        "--label",
        "service",
        "--tokens-file",
        path,
    ])
    .unwrap();
    execute(&args, &mut out, &mut err).await.unwrap();
    let token = String::from_utf8(out.clone()).unwrap().trim().to_owned();
    assert!(!token.is_empty());
    out.clear();
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "token",
        "list",
        "--tokens-file",
        path,
        "--json",
    ])
    .unwrap();
    execute(&args, &mut out, &mut err).await.unwrap();
    assert!(!String::from_utf8(out.clone()).unwrap().contains(&token));
    out.clear();
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "token",
        "facade-authority",
        "--label",
        "service",
        "--enabled=true",
        "--tokens-file",
        path,
    ])
    .unwrap();
    execute(&args, &mut out, &mut err).await.unwrap();
    assert!(auth::load(std::path::Path::new(path)).unwrap()[0].facade_authority);
    auth::mint(
        std::path::Path::new(path),
        Scope::Operator,
        "session:worker",
    )
    .unwrap();
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "token",
        "facade-authority",
        "--label",
        "session:worker",
        "--enabled=true",
        "--tokens-file",
        path,
    ])
    .unwrap();
    assert!(execute(&args, &mut out, &mut err).await.is_err());
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "token",
        "revoke",
        &token,
        "--tokens-file",
        path,
    ])
    .unwrap();
    execute(&args, &mut out, &mut err).await.unwrap();
    assert!(
        auth::load(std::path::Path::new(path))
            .unwrap()
            .iter()
            .all(|record| record.token != token)
    );
}
#[tokio::test]
async fn jobs_approval_uses_host_authority_and_does_not_enable_proposals_implicitly() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let capture = seen.clone();
    let mut options=Options::default().handler("jobs.list",|_,_|async{Ok(json!({"jobs":[{"id":"job-long-id","name":"fixture","enabled":false,"proposedBy":"session:worker","trigger":{"kind":"manual"},"action":{"kind":"shell","command":"true"},"nextRunAt":12,"running":false}]}))}).handler("jobs.upsert",move|caller,params|{let capture=capture.clone();async move{capture.lock().unwrap().push((caller.authenticated_host,params.clone()));Ok(params)}});
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "fixture-host".into();
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let port = match *hub.handle().status().borrow() {
        Status::Ready {
            address: Some(address),
            ..
        } => address.port().to_string(),
        _ => panic!(),
    };
    let root = tempfile::tempdir().unwrap();
    let config = root.path().to_str().unwrap();
    let mut out = vec![];
    let mut err = vec![];
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "jobs",
        "enable",
        "job",
        "--hub-port",
        &port,
        "--token",
        "fixture-host",
        "--config-dir",
        config,
    ])
    .unwrap();
    assert!(execute(&args, &mut out, &mut err).await.is_err());
    assert!(seen.lock().unwrap().is_empty());
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "jobs",
        "approve",
        "job",
        "--hub-port",
        &port,
        "--token",
        "fixture-host",
        "--config-dir",
        config,
    ])
    .unwrap();
    execute(&args, &mut out, &mut err).await.unwrap();
    let saved = seen.lock().unwrap();
    assert!(saved[0].0);
    assert_eq!(saved[0].1["enabled"], true);
    assert_eq!(saved[0].1["proposedBy"], "");
    assert!(saved[0].1.get("nextRunAt").is_none());
    drop(saved);
    hub.shutdown().unwrap();
}
/// A port below the range systems hand out for port 0 and outgoing connections
/// (Linux 32768 up, macOS and Windows 49152 up). The smoke test binds its ports
/// again at the end, and a test beside it could have been given one of those.
fn listen_outside_ephemeral_range() -> std::net::TcpListener {
    use std::sync::atomic::{AtomicU32, Ordering};
    // Its own stretch for each call, as two tests can share this process.
    static CALLS: AtomicU32 = AtomicU32::new(0);
    let start = std::process::id() + CALLS.fetch_add(1, Ordering::Relaxed) * 3_000;
    (0..12_000)
        .map(|step| 20_000 + ((start + step) % 12_000) as u16)
        .find_map(|port| std::net::TcpListener::bind(("127.0.0.1", port)).ok())
        .expect("a free port")
}
fn standalone_smoke(parent_pipe: bool) {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let xdg = root.path().join("xdg");
    let config = if parent_pipe {
        xdg.join("workspacer")
    } else {
        root.path().join("config")
    };
    let historical = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/workspacer-hub")
    } else {
        xdg.join("workspacer-hub")
    };
    std::fs::create_dir_all(&historical).unwrap();
    use base64::Engine as _;
    use web_push_native::p256::elliptic_curve::sec1::ToEncodedPoint;
    let key = web_push_native::jwt_simple::algorithms::ES256KeyPair::generate();
    let secret = web_push_native::p256::SecretKey::from_slice(&key.to_bytes()).unwrap();
    let vapid=serde_json::to_vec(&json!({"privateKey":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key.to_bytes()),"publicKey":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret.public_key().to_encoded_point(false).as_bytes())})).unwrap();
    std::fs::write(historical.join("vapid.json"), &vapid).unwrap();
    std::fs::write(
        historical.join("layout.json"),
        json!({"version":7,"data":{"migrationFixture":true}}).to_string(),
    )
    .unwrap();
    std::fs::write(historical.join("jobs.json"),json!({"jobs":[{"id":"retained-job","name":"Retained job","enabled":false,"trigger":{"kind":"manual"},"action":{"kind":"call","call":{"method":"config.get"}}}]}).to_string()).unwrap();
    let db = root.path().join("engine.sqlite");
    let api = listen_outside_ephemeral_range();
    let hook = listen_outside_ephemeral_range();
    let api_port = api.local_addr().unwrap().port();
    let hook_port = hook.local_addr().unwrap().port();
    drop(api);
    drop(hook);
    let settings = home.join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let left_behind = json!({"theme":"dark","hooks":{"Stop":[{"hooks":[
        {"type":"command","command":"curl -s -X POST http://127.0.0.1:7890/hook -H \"content-type: application/json\" -d @- # claudemon-hook"}]}]}})
    .to_string();
    std::fs::write(&settings, &left_behind).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_workspacer-rust"));
    command.arg("serve");
    if parent_pipe {
        command.arg("--no-claudemon-init");
    }
    let mut child = Child(
        command
            .args([
                "--json",
                "--hub-port",
                "0",
                "--mcp-port",
                "0",
                "--claudemon-api-port",
                &api_port.to_string(),
                "--claudemon-hook-port",
                &hook_port.to_string(),
            ])
            .arg("--config-dir")
            .arg(&config)
            .arg("--home-dir")
            .arg(&home)
            .arg("--claudemon-db-path")
            .arg(&db)
            .env(
                "WORKSPACER_PARENT_PID",
                if parent_pipe {
                    std::process::id().to_string()
                } else {
                    String::new()
                },
            )
            .stdin(Stdio::piped())
            .env_remove("HUB_TOKEN")
            .env_remove("WORKSPACER_ALLOW_NEW_TOKEN")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", &xdg)
            .env("XDG_CONFIG_HOME", &xdg)
            .env("WORKSPACER_USAGE_POLL_ON_BOOT", "0")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let output = child.0.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(output).read_line(&mut line).unwrap();
        tx.send(line).unwrap();
    });
    let banner = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("Rust launcher did not become ready");
    let banner: Value =
        serde_json::from_str(&banner).expect("launcher stdout should contain only JSON banner");
    assert_eq!(banner["service"], "workspacer-rust");
    // Serve strips the hooks an earlier version left, unless told not to. The
    // start does not wait for it.
    if parent_pipe {
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), left_behind);
    } else {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let settings = std::fs::read_to_string(&settings).unwrap();
            if !settings.contains("claudemon-hook") {
                assert!(settings.contains("dark"));
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{settings}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(banner["busUrl"].as_str().unwrap().starts_with("ws://"));
    assert_eq!(
        std::fs::read_to_string(config.join("remote-token"))
            .unwrap()
            .trim(),
        banner["token"].as_str().unwrap()
    );
    assert_eq!(
        std::fs::read(historical.join("vapid.json")).unwrap(),
        vapid,
        "historical VAPID identity must not rotate"
    );
    assert_eq!(
        config.join("vapid.json").exists(),
        !parent_pipe,
        "standard CLI uses historical hub state; custom config remains isolated"
    );
    if !parent_pipe {
        assert_ne!(std::fs::read(config.join("vapid.json")).unwrap(), vapid);
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let bus = workspacer_hub::client::Client::connect_remote(
                banner["busUrl"].as_str().unwrap(),
                banner["token"].as_str().unwrap(),
            )
            .await
            .unwrap();
            let layout = bus.call("layout.get", json!({})).await.unwrap();
            let jobs = bus.call("jobs.list", json!({})).await.unwrap();
            if parent_pipe {
                assert_eq!(layout["version"], 7);
                assert_eq!(layout["data"]["migrationFixture"], true);
                assert_eq!(jobs["jobs"][0]["id"], "retained-job");
            } else {
                assert_eq!(layout["version"], 0);
                assert!(jobs["jobs"].as_array().unwrap().is_empty());
            }
            bus.close();
        });
    if parent_pipe {
        drop(child.0.stdin.take());
    } else {
        #[cfg(unix)]
        unsafe {
            libc::kill(child.0.id() as libc::pid_t, libc::SIGTERM);
        }
        #[cfg(not(unix))]
        panic!("SIGTERM fixture is Unix-only");
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "launcher failed to reap backend on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::net::TcpListener::bind(("127.0.0.1", api_port)).unwrap();
    std::net::TcpListener::bind(("127.0.0.1", hook_port)).unwrap();
}

#[cfg(unix)]
#[test]
fn standalone_rust_serve_reports_ready_and_handles_sigterm_without_other_binaries() {
    standalone_smoke(false);
}
#[test]
fn standalone_rust_serve_handles_parent_pipe_eof_even_while_parent_pid_lives() {
    standalone_smoke(true);
}

#[tokio::test]
async fn fleet_exit_codes_distinguish_busy_rest_and_unreachable() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let quiet = Arc::new(AtomicBool::new(false));
    let state = quiet.clone();
    let mut options = Options::default().handler("fleet.quiescence", move |_, _| {
        let state = state.clone();
        async move { Ok(json!({"quiescent":state.load(Ordering::Acquire),"blockers":[]})) }
    });
    options.token = "host-fixture".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let port = match *hub.handle().status().borrow() {
        Status::Ready {
            address: Some(address),
            ..
        } => address.port().to_string(),
        _ => panic!(),
    };
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "fleet",
        "quiescence",
        "--quiet",
        "--hub-port",
        &port,
        "--token",
        "host-fixture",
    ])
    .unwrap();
    let mut out = vec![];
    let mut err = vec![];
    assert_eq!(execute(&args, &mut out, &mut err).await.unwrap(), 1);
    quiet.store(true, Ordering::Release);
    assert_eq!(execute(&args, &mut out, &mut err).await.unwrap(), 0);
    hub.shutdown().unwrap();
    assert_eq!(execute(&args, &mut out, &mut err).await.unwrap(), 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());
}

#[test]
fn hub_only_flags_and_worker_roles_are_explicit() {
    // A bare control plane (a hub with workers registering into it).
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "serve",
        "--hub-only",
        "--quiet",
        "--no-mcp",
        "--no-jobs",
        "--uploads-to-worker",
        "--plugins-dir",
        "/plugins",
        "--examples-dir",
        "/examples",
        "--claudemon-api-port",
        "9009",
        "--config-dir",
        "/fixture/config",
    ])
    .unwrap();
    let Command::Serve(serve) = &args.command else {
        panic!()
    };
    assert!(serve.quiet && serve.hub_only && serve.no_jobs && serve.uploads_to_worker);
    let plan = plan_serve(&args, serve).unwrap();
    assert!(plan.hub_only && plan.mcp.is_none());
    // Only the Electron app borrowed a separately run claudemon; the option
    // went with it.
    assert!(
        CommandLine::try_parse_from([
            "workspacer-rust",
            "serve",
            "--hub-only",
            "--external-claudemon",
            "http://127.0.0.1:7891",
        ])
        .is_err()
    );
    for flags in [
        vec!["--hub-only", "--upstream", "ws://localhost:7899/bus"],
        vec!["--upstream", "ws://localhost:7899/bus", "--no-mcp"],
    ] {
        let mut command = vec!["workspacer-rust", "serve"];
        command.extend(flags);
        let Ok(args) = CommandLine::try_parse_from(command) else {
            continue;
        };
        let Command::Serve(serve) = &args.command else {
            panic!()
        };
        assert!(plan_serve(&args, serve).is_err());
    }
}

#[test]
fn quiet_control_plane_starts_without_engine_or_hook_side_effects() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    assert!(
        CommandLine::try_parse_from(["workspacer", "serve", "--tokens-file", ""]).is_err(),
        "owned launcher must not disable its session credential store implicitly"
    );
    // The /app web client is gone, but a deployed launcher or Fly supervisor
    // that still passes its directory (or an empty one, the old "disabled")
    // must keep starting: the option parses, hidden, and is ignored.
    for value in ["web", ""] {
        let args = CommandLine::try_parse_from(["workspacer", "serve", "--webapp-dir", value])
            .expect("--webapp-dir still parses");
        let workspacer_hub::cli::Command::Serve(serve) = &args.command else {
            panic!()
        };
        assert_eq!(
            serve.webapp_dir.as_deref(),
            Some(std::path::Path::new(value))
        );
        assert!(plan_serve(&args, serve).is_ok());
    }
    let mut command = CommandLine::command();
    let serve_help = command
        .find_subcommand_mut("serve")
        .unwrap()
        .render_long_help()
        .to_string();
    assert!(!serve_help.contains("webapp"), "the option stays hidden");
    assert!(workspacer_hub::cli::webapp_dir_notice(None, None).is_none());
    assert!(workspacer_hub::cli::webapp_dir_notice(None, Some("".into())).is_none());
    assert!(workspacer_hub::cli::webapp_dir_notice(None, Some("web".into())).is_some());
    assert!(workspacer_hub::cli::webapp_dir_notice(Some(std::path::Path::new("")), None).is_some());
    for (origin_override, expected_origin) in [
        (None, "https://environment.fixture:8443"),
        (Some(""), ""),
        (
            Some("https://explicit.fixture:8443/path"),
            "https://explicit.fixture:8443",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let home = root.path().join("home");
        std::fs::create_dir(&home).unwrap();
        if origin_override == Some("") {
            std::fs::create_dir(&config).unwrap();
            for name in ["nodes.json", "peers.json"] {
                std::fs::write(config.join(name), "invalid default must not be read").unwrap();
            }
        }
        // The full web client (/app) is gone: a leftover environment setting
        // or flag that used to point at it is ignored with one warning and
        // serves nothing.
        let env_web = root.path().join("env-web");
        std::fs::create_dir(&env_web).unwrap();
        std::fs::write(env_web.join("index.html"), "environment web fixture").unwrap();
        // An empty examples path must not become a relative CWD seed source.
        std::fs::create_dir(root.path().join("editor")).unwrap();
        std::fs::write(
            root.path().join("editor/plugin.json"),
            r#"{"id":"workspacer.editor","name":"CWD canary","version":"1.0.0"}"#,
        )
        .unwrap();
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        drop(socket);
        let db = root.path().join("must-not-create.sqlite");
        let mut command = Command::new(env!("CARGO_BIN_EXE_workspacer-rust"));
        command
            .args([
                "serve",
                "--hub-only",
                "--quiet",
                "--json",
                "--no-mcp",
                "--trusted-host",
                "client.fixture",
                "--hub-port",
                &port.to_string(),
            ])
            .arg("--config-dir")
            .arg(&config)
            .arg("--home-dir")
            .arg(&home)
            .arg("--claudemon-db-path")
            .arg(&db)
            .env("HUB_TOKEN", "SUPERVISED_HOST_SECRET")
            .env("WORKSPACER_WEBAPP_DIR", &env_web)
            .env(
                "WORKSPACER_PLUGIN_ORIGIN",
                "https://environment.fixture:8443/path",
            )
            .env("WORKSPACER_PARENT_PID", std::process::id().to_string())
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", root.path().join("xdg"))
            .env("XDG_CONFIG_HOME", root.path().join("xdg"))
            .current_dir(root.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(origin) = origin_override {
            command.arg("--plugin-origin").arg(origin);
        }
        if origin_override.is_none() {
            command.arg("--webapp-dir").arg(&env_web);
        }
        if origin_override == Some("") {
            for flag in [
                "--nodes-file",
                "--push-dir",
                "--examples-dir",
                "--jobs-file",
                "--peers-file",
            ] {
                command.arg(flag).arg("");
            }
        }
        let mut child = Child(command.spawn().unwrap());
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(300))
            .build()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if client
                .get(format!("http://127.0.0.1:{port}/health"))
                .send()
                .is_ok_and(|r| r.status().is_success())
            {
                break;
            }
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "control plane exited before readiness"
            );
            assert!(Instant::now() < deadline, "control plane readiness timeout");
            std::thread::sleep(Duration::from_millis(25));
        }
        // The short timeout is for polling. A page's first request also
        // compresses it, which a debug build on a busy runner can take longer
        // than that to do (`/m` is over 300 KB).
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        assert!(
            client
                .get(format!("http://127.0.0.1:{port}/health"))
                .header("host", "client.fixture")
                .send()
                .unwrap()
                .status()
                .is_success()
        );
        assert_eq!(
            client
                .get(format!("http://127.0.0.1:{port}/health"))
                .header("host", "untrusted.fixture")
                .send()
                .unwrap()
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
        let origin_response = client
            .get(format!("http://127.0.0.1:{port}/plugins/origin"))
            .send()
            .unwrap();
        assert_eq!(origin_response.headers()["cache-control"], "no-cache");
        let origin: Value = origin_response.json().unwrap();
        assert_eq!(origin["origin"], expected_origin);
        let app = client
            .get(format!("http://127.0.0.1:{port}/app/"))
            .bearer_auth("SUPERVISED_HOST_SECRET")
            .send()
            .unwrap();
        let anonymous_app = client
            .get(format!("http://127.0.0.1:{port}/app/"))
            .send()
            .unwrap();
        assert_eq!(anonymous_app.status(), reqwest::StatusCode::NOT_FOUND);
        assert_eq!(app.status(), reqwest::StatusCode::NOT_FOUND);
        if origin_override.is_none() {
            assert_eq!(
                client
                    .get(format!("http://127.0.0.1:{port}/remote"))
                    .send()
                    .unwrap()
                    .status(),
                reqwest::StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                client
                    .get(format!("http://127.0.0.1:{port}/remote"))
                    .bearer_auth("SUPERVISED_HOST_SECRET")
                    .send()
                    .unwrap()
                    .status(),
                reqwest::StatusCode::OK
            );
            for (route, mime, cache) in [
                ("/m", "text/html", "no-cache"),
                (
                    "/manifest.webmanifest",
                    "application/manifest+json",
                    "no-cache",
                ),
                ("/sw.js", "text/javascript", "no-cache"),
                ("/icon-192.png", "image/png", "public, max-age=86400"),
                ("/icon-512.png", "image/png", "public, max-age=86400"),
                (
                    "/icon-maskable-512.png",
                    "image/png",
                    "public, max-age=86400",
                ),
                (
                    "/apple-touch-icon.png",
                    "image/png",
                    "public, max-age=86400",
                ),
                (
                    "/xterm.js",
                    "application/javascript",
                    "public, max-age=86400",
                ),
                ("/xterm.css", "text/css", "public, max-age=86400"),
                (
                    "/addon-fit.js",
                    "application/javascript",
                    "public, max-age=86400",
                ),
                (
                    "/plugins/sdk.js",
                    "application/javascript",
                    "public, max-age=300",
                ),
            ] {
                let asset = client
                    .get(format!("http://127.0.0.1:{port}{route}"))
                    .send()
                    .unwrap();
                assert_eq!(asset.status(), reqwest::StatusCode::OK, "{route}");
                assert!(
                    asset.headers()["content-type"]
                        .to_str()
                        .unwrap()
                        .starts_with(mime),
                    "{route}"
                );
                assert_eq!(asset.headers()["cache-control"], cache, "{route}");
                if route == "/sw.js" {
                    assert_eq!(asset.headers()["service-worker-allowed"], "/");
                }
                assert!(!asset.bytes().unwrap().is_empty(), "{route}");
            }
        }
        assert!(config.join("plugins").is_dir());
        let health: Value = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .bearer_auth("SUPERVISED_HOST_SECRET")
            .send()
            .unwrap()
            .json()
            .unwrap();
        let names = health["methodNames"].as_array().unwrap();
        assert!(names.iter().any(|name| name == "nodes.list"));
        if origin_override == Some("") {
            assert!(!names.iter().any(|name| {
                name.as_str()
                    .is_some_and(|name| name.starts_with("jobs.") || name.starts_with("push."))
            }));
            assert!(
                !config.join("plugins/editor").exists(),
                "disabled examples seeded from CWD"
            );
            assert!(!config.join("vapid.json").exists());
        } else {
            assert!(names.iter().any(|name| name == "jobs.list"));
            assert!(names.iter().any(|name| name == "push.key"));
        }
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let bus = workspacer_hub::client::Client::connect_remote(
                &format!("ws://127.0.0.1:{port}/bus"),
                "SUPERVISED_HOST_SECRET",
            )
            .await
            .unwrap();
            assert_eq!(bus.call("nodes.list", json!({})).await.unwrap(), json!([]));
            bus.close();
        });
        assert!(!db.exists());
        assert!(!home.join(".claude/settings.json").exists());
        drop(child.0.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(25));
        }
        use std::io::Read;
        let mut output = String::new();
        child
            .0
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .unwrap();
        assert!(output.is_empty(), "quiet mode must emit no startup banner");
        child
            .0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .unwrap();
        assert!(!output.contains("SUPERVISED_HOST_SECRET"));
        assert_eq!(
            output.matches("the /app web client was removed").count(),
            1,
            "one warning for the ignored web client directory: {output}"
        );
    }
}

#[tokio::test]
async fn explicit_worker_identity_migration_preserves_existing_key_and_never_prints_it() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("config.yaml"), "{}\n").unwrap();
    let parse = |allow: bool| {
        let mut args = vec![
            "workspacer-rust",
            "--config-dir",
            root.path().to_str().unwrap(),
            "token",
            "init-host",
        ];
        if allow {
            args.push("--allow-new-token");
        }
        CommandLine::try_parse_from(args).unwrap()
    };
    let (mut out, mut err) = (vec![], vec![]);
    assert!(execute(&parse(false), &mut out, &mut err).await.is_err());
    execute(&parse(true), &mut out, &mut err).await.unwrap();
    let token = std::fs::read_to_string(root.path().join("remote-token")).unwrap();
    assert!(!String::from_utf8_lossy(&out).contains(token.trim()));
    out.clear();
    execute(&parse(false), &mut out, &mut err).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("remote-token")).unwrap(),
        token
    );
    let reply: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(reply["prefix"].as_str().unwrap().len(), 8);
}

#[test]
fn facade_flags_remain_separate_from_the_hub_owner_credential() {
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "serve",
        "--no-jobs",
        "--uploads-to-worker",
        "--untokened",
        "view",
        "--mcp-token",
        "separate-facade",
        "--token",
        "hub-owner",
    ])
    .unwrap();
    assert_eq!(args.token.as_deref(), Some("hub-owner"));
    let Command::Serve(serve) = args.command else {
        panic!()
    };
    assert_eq!(serve.mcp_token.as_deref(), Some("separate-facade"));
    assert!(serve.untokened.is_some() && serve.no_jobs && serve.uploads_to_worker);
    assert!(
        CommandLine::try_parse_from(["workspacer-rust", "serve", "--untokened", "allow"]).is_err()
    );
}

#[tokio::test]
async fn status_preserves_string_details_counts_and_rejects_a_different_http_service() {
    use axum::{Json, Router, routing::get};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daemon_address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route(
                    "/health",
                    get(|| async { Json(json!({"service":"fixture-daemon"})) }),
                )
                .route(
                    "/sessions",
                    get(|| async { Json(json!([{"id":"one"},{"id":"two"}])) }),
                ),
        )
        .await
        .unwrap();
    });
    let root = tempfile::tempdir().unwrap();
    let mut options = Options::default();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "status-fixture-owner".into();
    options = options.handler("brain.info", |_, _| async {
        Ok(json!({"scope":"full","implementation":"rust"}))
    });
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let base = vec![
        "workspacer-rust".to_owned(),
        "status".into(),
        "--hub-port".into(),
        address.port().to_string(),
        "--claudemon-api-port".into(),
        daemon_address.port().to_string(),
        "--config-dir".into(),
        root.path().to_string_lossy().into_owned(),
        "--token".into(),
        "status-fixture-owner".into(),
    ];
    let mut args = base.clone();
    args.push("--json".into());
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        execute(
            &CommandLine::try_parse_from(args).unwrap(),
            &mut out,
            &mut err
        )
        .await
        .unwrap(),
        0
    );
    let report: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["claudemon"]["detail"], "healthy, 2 session(s)");
    assert!(
        report["hub"]["detail"]
            .as_str()
            .unwrap()
            .contains("capability method(s)")
    );
    assert_eq!(
        report["brain"]["detail"],
        "registered (brain.info answered)"
    );
    out.clear();
    assert_eq!(
        execute(
            &CommandLine::try_parse_from(base).unwrap(),
            &mut out,
            &mut err
        )
        .await
        .unwrap(),
        0
    );
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains(&format!("http://{address}")));
    assert!(text.contains(&format!("http://{daemon_address}")));
    let args = CommandLine::try_parse_from([
        "workspacer-rust",
        "status",
        "--hub-port",
        &daemon_address.port().to_string(),
        "--claudemon-api-port",
        &daemon_address.port().to_string(),
        "--config-dir",
        root.path().to_str().unwrap(),
        "--json",
    ])
    .unwrap();
    let mut out = Vec::new();
    assert_eq!(execute(&args, &mut out, &mut err).await.unwrap(), 1);
    let report: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["hub"]["detail"], "unexpected /health answer");
    assert_eq!(report["brain"]["detail"], "not checked (hub is down)");
    hub.shutdown().unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn invalid_plugin_dev_manifest_has_no_identity_or_hook_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("plugin");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("plugin.json"), "{}").unwrap();
    let config = root.path().join("config");
    let home = root.path().join("home");
    let args = CommandLine::try_parse_from([
        "workspacer",
        "plugin",
        "dev",
        source.to_str().unwrap(),
        "--config-dir",
        config.to_str().unwrap(),
        "--home-dir",
        home.to_str().unwrap(),
    ])
    .unwrap();
    assert!(
        execute(&args, &mut Vec::new(), &mut Vec::new())
            .await
            .is_err()
    );
    assert!(!config.exists());
    assert!(!home.exists());
}

#[test]
fn launcher_refuses_an_inferred_relative_database() {
    let root = tempfile::tempdir().unwrap();
    for xdg in ["", "relative-data"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_workspacer-rust"))
            .args(["serve", "--no-claudemon-init", "--config-dir"])
            .arg(root.path().join("config"))
            .arg("--home-dir")
            .arg(root.path())
            .env("XDG_DATA_HOME", xdg)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(
            message.contains("XDG_DATA_HOME") && message.contains("--claudemon-db-path"),
            "{message}"
        );
        assert!(!root.path().join("config").exists());
    }
    assert!(
        CommandLine::try_parse_from(["workspacer", "plugin", "dev", ".", "--debounce", "400ms"])
            .is_ok()
    );
}

#[test]
fn disposable_declared_parent_fixture() {
    let Some(marker) = std::env::var_os("WKS_DISPOSABLE_PARENT_MARKER") else {
        return;
    };
    std::fs::write(marker, "ready").unwrap();
    use std::io::Read;
    let mut byte = [0];
    let _ = std::io::stdin().read(&mut byte);
}

#[test]
fn standalone_parent_death_stops_hub_even_while_its_stdin_writer_remains_open() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let marker = root.path().join("parent-ready");
    let mut parent = Child(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &exact_name!("disposable_declared_parent_fixture"),
                "--nocapture",
            ])
            .env("WKS_DISPOSABLE_PARENT_MARKER", &marker)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !marker.exists() {
        assert!(Instant::now() < deadline);
        assert!(parent.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(10));
    }
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let mut launcher = Child(
        Command::new(env!("CARGO_BIN_EXE_workspacer-rust"))
            .args([
                "serve",
                "--hub-only",
                "--quiet",
                "--no-mcp",
                "--no-jobs",
                "--plugins-dir",
                "",
                "--hub-port",
                &port.to_string(),
                "--token",
                "parent-fixture",
                "--config-dir",
            ])
            .arg(root.path().join("config"))
            .arg("--home-dir")
            .arg(&home)
            .env("WORKSPACER_PARENT_PID", parent.0.id().to_string())
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", root.path().join("appdata"))
            .env("XDG_CONFIG_HOME", root.path().join("xdg"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let held_writer = launcher.0.stdin.take().unwrap();
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(500))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(25);
    while !client
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .is_ok_and(|response| response.status().is_success())
    {
        assert!(launcher.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(parent.0.stdin.take());
    assert!(parent.0.wait().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = launcher.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "parent PID death did not stop launcher while stdin stayed open"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(held_writer);
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
}

#[tokio::test]
async fn hub_only_refuses_an_occupied_owned_port_before_writing_config() {
    use std::time::Duration;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port().to_string();
    for mcp_collision in [false, true] {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_workspacer-rust"));
        command
            .args([
                "serve",
                "--hub-only",
                "--token",
                "collision-fixture",
                "--config-dir",
            ])
            .arg(root.path().join("collision-config"))
            .arg("--home-dir")
            .arg(&home)
            .env_remove("WORKSPACER_PARENT_PID")
            .kill_on_drop(true);
        if mcp_collision {
            command.args(["--hub-port", "0", "--mcp-port", &port]);
        } else {
            command.args(["--hub-port", &port, "--no-mcp"]);
        }
        let output = tokio::time::timeout(Duration::from_secs(10), command.output())
            .await
            .unwrap()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("refusing to kill"));
        assert!(!root.path().join("collision-config").exists());
    }
    drop(occupied);
}

#[test]
fn launcher_environment_precedence_uses_explicit_token_clear_and_raw_config_poll_choice() {
    const KEY: &str = "WKS_CLI_SELECTION_FIXTURE";
    if let Some(root) = std::env::var_os(KEY) {
        let root = std::path::PathBuf::from(root);
        let args = CommandLine::try_parse_compatible_from([
            "workspacer",
            "-config-dir",
            root.to_str().unwrap(),
            "-token",
            "",
            "serve",
        ])
        .unwrap();
        assert_eq!(args.credential().unwrap(), "persisted-fixture");
        let Command::Serve(serve) = &args.command else {
            panic!()
        };
        assert_eq!(
            plan_serve(&args, serve).unwrap().usage_poll_on_boot,
            Some(false)
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("remote-token"), "persisted-fixture").unwrap();
    std::fs::write(
        root.path().join("config.yaml"),
        "usage: {pollOnBoot: false}",
    )
    .unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &exact_name!("launcher_environment_precedence_uses_explicit_token_clear_and_raw_config_poll_choice"),
            "--nocapture",
        ])
        .env(KEY, root.path())
        .env("HUB_TOKEN", "ambient-fixture")
        .env("WORKSPACER_USAGE_POLL_ON_BOOT", "1")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .env("XDG_DATA_HOME", root.path().join("data"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let help = std::process::Command::new(env!("CARGO_BIN_EXE_workspacer-rust"))
        .args(["serve", "-help"])
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let unsupported = std::process::Command::new(env!("CARGO_BIN_EXE_workspacer-rust"))
        .args(["serve", "-brain-bin", "obsolete"])
        .output()
        .unwrap();
    assert!(!unsupported.status.success());
    assert!(String::from_utf8_lossy(&unsupported.stderr).contains("in process"));
    let lost = root.path().join("lost");
    std::fs::create_dir(&lost).unwrap();
    std::fs::write(lost.join("existing-state"), "retain").unwrap();
    let refused = std::process::Command::new(env!("CARGO_BIN_EXE_workspacer-rust"))
        .args([
            "serve",
            "--hub-only",
            "--hub-port",
            "0",
            "--no-mcp",
            "--allow-new-token=false",
            "--config-dir",
        ])
        .arg(&lost)
        .env("WORKSPACER_ALLOW_NEW_TOKEN", "1")
        .env_remove("HUB_TOKEN")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("STATE LOSS"));
    assert!(!lost.join("remote-token").exists());
}

#[test]
fn launcher_home_fallback_is_read_only_and_explicit_home_still_wins() {
    const KEY: &str = "WKS_CLI_HOME_FIXTURE";
    if let Some(root) = std::env::var_os(KEY) {
        let root = std::path::PathBuf::from(root);
        let mut args = CommandLine::try_parse_compatible_from([
            "workspacer",
            "serve",
            "--config-dir",
            root.to_str().unwrap(),
        ])
        .unwrap();
        let Command::Serve(serve) = &args.command else {
            panic!()
        };
        match directories::UserDirs::new() {
            Some(os) => {
                let plan = plan_serve(&args, serve).unwrap();
                assert_eq!(plan.home, os.home_dir());
                assert!(plan.home.is_absolute());
                assert_eq!(plan.database, plan.home.join(".claudemon/state.db"));
            }
            None => {
                // The reference accepts a named lookup error when the OS itself
                // cannot resolve a profile; it must never guess a relative home.
                let error = plan_serve(&args, serve).unwrap_err().to_string();
                assert!(error.contains("home directory unavailable"), "{error}");
            }
        }
        if let Command::Serve(serve) = &mut args.command {
            serve.home_dir = Some(root.join("selected-home"));
        }
        let Command::Serve(serve) = &args.command else {
            panic!()
        };
        let explicit = plan_serve(&args, serve).unwrap();
        assert_eq!(explicit.home, root.join("selected-home"));
        assert_eq!(explicit.database, explicit.home.join(".claudemon/state.db"));
        assert!(
            !root.join("selected-home").exists(),
            "planning must not create home data"
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    for empty in [false, true] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                &exact_name!("launcher_home_fallback_is_read_only_and_explicit_home_still_wins"),
                "--nocapture",
            ])
            .env(KEY, root.path())
            .env_remove("HOME")
            .env_remove("USERPROFILE")
            .env_remove("XDG_DATA_HOME");
        if empty {
            child.env("HOME", "").env("USERPROFILE", "");
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}\\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }
}

#[test]
fn isolated_plugin_build_fixture() {
    let Some(root) = std::env::var_os("WKS_CLI_PLUGIN_BUILD_FIXTURE") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("builds.txt"))
        .unwrap();
    writeln!(file, "build").unwrap();
    assert!(
        !root.join("fail-build").exists(),
        "isolated fixture build failure"
    );
}

#[tokio::test]
async fn plugin_dev_isolates_source_reloads_after_build_and_preserves_live_plugin_on_failed_build()
{
    use std::{process::Stdio, time::Duration};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let config = root.path().join("config");
    let home = root.path().join("home");
    std::fs::create_dir_all(config.join("plugins/other")).unwrap();
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&home).unwrap();
    std::fs::write(
        config.join("plugins/other/plugin.json"),
        json!({"id":"other","name":"Other","apiVersion":"1"}).to_string(),
    )
    .unwrap();
    let install = json!([
        std::env::current_exe().unwrap(),
        "--exact",
        &exact_name!("isolated_plugin_build_fixture"),
        "--nocapture"
    ]);
    // Renamed into place: the watcher must never build a half-written manifest
    // or count one edit as two.
    let write = |name: &str| {
        let staged = root.path().join("plugin.json.new");
        std::fs::write(
            &staged,
            json!({"id":"fixture.dev","name":name,"apiVersion":"1","install":install}).to_string(),
        )
        .unwrap();
        std::fs::rename(staged, source.join("plugin.json")).unwrap();
    };
    write("Initial");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_workspacer-rust"))
        .args(["plugin", "dev"])
        .arg(&source)
        .args([
            "--hub-only",
            "--no-mcp",
            "--no-jobs",
            "--hub-port",
            "0",
            "--debounce",
            "20ms",
            "--json",
            "--token",
            "dev-fixture",
            "--config-dir",
        ])
        .arg(&config)
        .arg("--home-dir")
        .arg(&home)
        .env("WKS_CLI_PLUGIN_BUILD_FIXTURE", root.path())
        .env("WORKSPACER_PARENT_PID", std::process::id().to_string())
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("APPDATA", root.path().join("appdata"))
        .env("XDG_CONFIG_HOME", root.path().join("xdg"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut stderr = BufReader::new(child.stderr.take().unwrap()).lines();
    let banner = tokio::time::timeout(Duration::from_secs(30), stdout.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let banner: Value = serde_json::from_str(&banner).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(line) = stderr.next_line().await.unwrap() {
            if line.contains("[plugin-dev] watching ") {
                return;
            }
        }
        panic!("watcher never became ready")
    })
    .await
    .unwrap();
    let client = workspacer_hub::client::Client::connect_remote(
        banner["busUrl"].as_str().unwrap(),
        "dev-fixture",
    )
    .await
    .unwrap();
    let listed = client.call("plugins.list", json!({})).await.unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["id"], "fixture.dev");
    write("Updated by successful build");
    // The hub lists the new plugin before the watcher's reload returns, and
    // an edit made until then is taken as part of that reload.
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(line) = stderr.next_line().await.unwrap() {
            if line.starts_with("reloaded ") {
                return;
            }
        }
        panic!("the successful build was not reloaded")
    })
    .await
    .unwrap();
    let list = client.call("plugins.list", json!({})).await.unwrap();
    assert_eq!(list[0]["name"], "Updated by successful build");
    assert_eq!(
        std::fs::read_to_string(root.path().join("builds.txt")).unwrap(),
        "build\n"
    );
    std::fs::write(root.path().join("fail-build"), "fail").unwrap();
    write("Must not replace live plugin");
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(line) = stderr.next_line().await.unwrap() {
            if line.contains("plugin build failed; keeping current sidecar") {
                return;
            }
        }
        panic!("failed build was not reported")
    })
    .await
    .unwrap();
    let list = client.call("plugins.list", json!({})).await.unwrap();
    assert_eq!(list[0]["name"], "Updated by successful build");
    assert_eq!(
        std::fs::read_to_string(root.path().join("builds.txt")).unwrap(),
        "build\nbuild\n"
    );
    client.close();
    drop(child.stdin.take());
    assert!(
        tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(source.join("plugin.json").exists());
    assert!(config.join("plugins/other/plugin.json").exists());
}

#[path = "mcp/cli.rs"]
mod mcp_cli_contract;

/// The low-level `wks-hub` binary had the same option; a launch that still
/// passes it parses, warns once, and carries on.
#[test]
fn wks_hub_still_accepts_the_removed_webapp_directory() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_wks-hub"))
        .args([
            "--webapp-dir",
            "/usr/local/share/workspacer/web",
            "--mcp-inventory",
        ])
        .env_remove("WORKSPACER_WEBAPP_DIR")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("the /app web client was removed").count(),
        1,
        "{stderr}"
    );
    assert!(serde_json::from_slice::<Value>(&output.stdout).is_ok());
}

/// Showing browsers to a linked hub is said out loud, listed, and only for a
/// credential with Full control.
#[tokio::test]
async fn token_browsers_lets_one_link_and_takes_it_back() {
    let root = tempfile::tempdir().unwrap();
    let tokens = root.path().join("tokens.json");
    let run = |words: &[&str]| {
        let mut argv = vec!["workspacer-rust", "token"];
        argv.extend(words);
        argv.extend(["--tokens-file", tokens.to_str().unwrap()]);
        CommandLine::try_parse_from(argv).unwrap()
    };
    let (mut out, mut err) = (vec![], vec![]);
    let link = auth::mint(&tokens, Scope::Operator, "for desk").unwrap();
    let narrow = auth::mint(&tokens, Scope::View, "for tv").unwrap();
    let id: String = link.id().chars().take(12).collect();
    let narrow_id: String = narrow.id().chars().take(12).collect();
    let refused = execute(&run(&["browsers", &narrow_id]), &mut out, &mut err).await;
    assert!(refused.is_err());
    let wrong = ["create", "--scope", "view", "--label", "tv", "--browsers"];
    assert!(execute(&run(&wrong), &mut out, &mut err).await.is_err());
    assert_eq!(auth::load(&tokens).unwrap().len(), 2);
    for (words, now) in [
        (vec!["browsers", id.as_str()], true),
        (vec!["browsers", id.as_str(), "--off"], false),
    ] {
        out.clear();
        execute(&run(&words), &mut out, &mut err).await.unwrap();
        out.clear();
        let list = run(&["list", "--json"]);
        execute(&list, &mut out, &mut err).await.unwrap();
        let rows: Value = serde_json::from_slice(&out).unwrap();
        let rows = rows.as_array().unwrap();
        let shown = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap()["browsers"].clone();
        assert_eq!(shown(&id), json!(now));
        assert_eq!(shown(&narrow_id), json!(false));
    }
    let create = [
        "create",
        "--scope",
        "operator",
        "--label",
        "lab",
        "--browsers",
    ];
    execute(&run(&create), &mut out, &mut err).await.unwrap();
    let records = auth::load(&tokens).unwrap();
    assert!(
        records
            .iter()
            .any(|r| r.label == "lab" && r.shows_browsers())
    );
}

/// `wks-hub` has no TLS, so it refuses a plain-HTTP listener off this
/// machine and the tailnet unless explicitly allowed, like `serve`.
#[test]
fn wks_hub_refuses_plain_http_off_loopback_unless_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "owner-key").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_wks-hub"))
        .args(["--listen", "0.0.0.0:0", "--token-file"])
        .arg(&token)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("refusing to serve plain HTTP"), "{stderr}");
    assert!(stderr.contains("--allow-insecure-remote"), "{stderr}");
}
#[tokio::test]
async fn token_bind_peer_records_the_links_credential_and_list_shows_it() {
    let root = tempfile::tempdir().unwrap();
    let tokens = root.path().join("tokens.json");
    let peers = root.path().join("peers.json");
    std::fs::write(root.path().join("desk.token"), "desk-out\n").unwrap();
    std::fs::write(
        &peers,
        json!([{"name": "desk", "url": "ws://desk.test/bus", "tokenFile": "desk.token"}])
            .to_string(),
    )
    .unwrap();
    let run = |words: Vec<&str>| {
        let mut argv = vec!["workspacer-rust", "token"];
        argv.extend(words);
        argv.extend(["--tokens-file", tokens.to_str().unwrap()]);
        CommandLine::try_parse_from(argv).unwrap()
    };
    let (mut out, mut err) = (vec![], vec![]);
    // A link that does not exist mints nothing.
    let missing = run(vec![
        "create",
        "--scope",
        "operator",
        "--label",
        "for desk",
        "--peer",
        "nope",
        "--config-dir",
        root.path().to_str().unwrap(),
    ]);
    assert!(execute(&missing, &mut out, &mut err).await.is_err());
    assert!(auth::load(&tokens).unwrap().is_empty());
    let record = auth::mint(&tokens, Scope::Operator, "for desk").unwrap();
    let id: String = record.id().chars().take(12).collect();
    let bind = run(vec![
        "bind-peer",
        &id,
        "desk",
        "--peers-file",
        peers.to_str().unwrap(),
    ]);
    execute(&bind, &mut out, &mut err).await.unwrap();
    assert!(
        String::from_utf8(out.clone())
            .unwrap()
            .contains("links to as desk")
    );
    let bound = auth::load(&tokens).unwrap()[0].peer_link().unwrap();
    assert_eq!(bound.name, "desk");
    assert_eq!(bound.credential, auth::fingerprint("desk-out"));
    out.clear();
    execute(&run(vec!["list", "--json"]), &mut out, &mut err)
        .await
        .unwrap();
    let listed: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(listed[0]["peer"], "desk");
    // An unknown link is refused; no link name unbinds.
    let unknown = run(vec![
        "bind-peer",
        &id,
        "lab",
        "--peers-file",
        peers.to_str().unwrap(),
    ]);
    assert!(execute(&unknown, &mut out, &mut err).await.is_err());
    execute(&run(vec!["bind-peer", &id]), &mut out, &mut err)
        .await
        .unwrap();
    assert!(auth::load(&tokens).unwrap()[0].peer_link().is_none());
    // A paired device's session is never a Peer's credential.
    let (_, session) = auth::mint_session(&tokens, Scope::Triage, &record.id()).unwrap();
    let session_id: String = session.id().chars().take(12).collect();
    let refused = run(vec![
        "bind-peer",
        &session_id,
        "desk",
        "--peers-file",
        peers.to_str().unwrap(),
    ]);
    assert!(execute(&refused, &mut out, &mut err).await.is_err());
    // Created bound in one write, from a named peers file.
    let before = auth::load(&tokens).unwrap().len();
    out.clear();
    let create = run(vec![
        "create",
        "--scope",
        "operator",
        "--label",
        "for desk again",
        "--peer",
        "desk",
        "--peers-file",
        peers.to_str().unwrap(),
    ]);
    execute(&create, &mut out, &mut err).await.unwrap();
    let records = auth::load(&tokens).unwrap();
    assert_eq!(records.len(), before + 1);
    let created = records
        .iter()
        .find(|r| r.label == "for desk again")
        .unwrap();
    assert_eq!(
        created.peer_link().unwrap().credential,
        auth::fingerprint("desk-out")
    );
    // A provider credential is never a Peer's: refused, nothing minted.
    let provider = run(vec![
        "create",
        "--scope",
        "provider",
        "--label",
        "relay",
        "--peer",
        "desk",
        "--peers-file",
        peers.to_str().unwrap(),
    ]);
    assert!(execute(&provider, &mut out, &mut err).await.is_err());
    assert_eq!(auth::load(&tokens).unwrap().len(), before + 1);
    // The list shows the link's current name, found by its credential: the
    // link was renamed `desk-mini` since.
    std::fs::write(
        &peers,
        json!([{"name": "desk-mini", "url": "ws://desk.test/bus", "tokenFile": "desk.token"}])
            .to_string(),
    )
    .unwrap();
    let list = |json: bool| {
        let mut words = vec!["list", "--config-dir", root.path().to_str().unwrap()];
        if json {
            words.push("--json");
        }
        run(words)
    };
    out.clear();
    execute(&list(false), &mut out, &mut err).await.unwrap();
    let text = String::from_utf8(out.clone()).unwrap();
    let line = text.lines().find(|l| l.contains("for desk again")).unwrap();
    assert!(line.ends_with("peer desk-mini"), "{text}");
    out.clear();
    execute(&list(true), &mut out, &mut err).await.unwrap();
    let listed: Value = serde_json::from_slice(&out).unwrap();
    let row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["label"] == "for desk again")
        .unwrap();
    assert_eq!(
        (row["peer"].as_str(), row["peerNow"].as_str()),
        (Some("desk"), Some("desk-mini"))
    );
    // A link re-pointed at a different hub no longer presents it.
    std::fs::write(root.path().join("desk.token"), "other-out\n").unwrap();
    out.clear();
    execute(&list(false), &mut out, &mut err).await.unwrap();
    let text = String::from_utf8(out.clone()).unwrap();
    assert!(
        text.contains("peer desk (no link presents the bound credential now)"),
        "{text}"
    );
}

#[tokio::test]
async fn import_chats_waits_for_the_end_and_names_what_could_not_be_read() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let looks = Arc::new(AtomicUsize::new(0));
    let status = |running: bool, failed: serde_json::Value| {
        json!({"running": running, "summary": if running { "3 to go." } else { "All done." },
            "failed": failed})
    };
    let counted = looks.clone();
    let mut options = Options::default()
        .handler("sessions.importChats", move |_, _| async move {
            Ok(status(true, json!([])))
        })
        .handler("sessions.chatImport", move |_, _| {
            let look = counted.fetch_add(1, Ordering::SeqCst);
            let failed = json!([{"session_id": "s1", "title": "Fix it", "why": "no access"}]);
            async move {
                Ok(status(
                    look == 0,
                    if look == 0 { json!([]) } else { failed },
                ))
            }
        });
    options.token = "host-fixture".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let port = match *hub.handle().status().borrow() {
        Status::Ready {
            address: Some(address),
            ..
        } => address.port().to_string(),
        _ => panic!(),
    };
    let run = |more: &[&str]| {
        let mut words = vec!["workspacer", "import-chats", "--hub-port", &port];
        words.extend(["--token", "host-fixture"]);
        words.extend(more);
        CommandLine::try_parse_from(words).unwrap()
    };
    let (mut out, mut err) = (vec![], vec![]);
    let code = execute(&run(&[]), &mut out, &mut err).await.unwrap();
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "All done.\n  s1 Fix it: no access\n"
    );
    // Only told: it does not wait.
    looks.store(0, Ordering::SeqCst);
    let mut out = vec![];
    let code = execute(&run(&["--status"]), &mut out, &mut err)
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert_eq!(String::from_utf8(out).unwrap(), "3 to go.\n");
    hub.shutdown().unwrap();
}
#[tokio::test]
async fn search_prints_each_match_and_names_what_was_not_searched() {
    let mut options = Options::default().handler("sessions.search", |_, params| async move {
        if params["query"] == "a" {
            return Ok(json!({"query": "a", "results": [], "incomplete": {"too_short": true}}));
        }
        assert_eq!(
            params,
            json!({"query": "the \"flaky test\"", "limit": 5, "linked": true})
        );
        Ok(
            json!({"query": "x", "truncated": true, "next": "1.2.3", "results": [
            {"session_id": "s1", "hub": "studio", "title": "Login", "kind": "assistant",
                "timestamp": "2026-02-03T04:05:06Z", "snippet": "the\u{1b}[31m flaky\ntest"},
        ], "machines": [{"hub": "studio", "state": "ok"}, {"hub": "barn", "state": "off"}]}),
        )
    });
    options.token = "host-fixture".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let port = match *hub.handle().status().borrow() {
        Status::Ready {
            address: Some(address),
            ..
        } => address.port().to_string(),
        _ => panic!(),
    };
    let words = ["the", "\"flaky test\"", "-n", "5", "--hub-port", &port];
    let words = ["workspacer", "search"].into_iter().chain(words);
    let search = CommandLine::try_parse_from(words.chain(["--token", "host-fixture"])).unwrap();
    let (mut out, mut err) = (vec![], vec![]);
    assert_eq!(execute(&search, &mut out, &mut err).await.unwrap(), 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "s1  2026-02-03  assistant  studio  Login\n    the[31m flaky test\n"
    );
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "There are more: -n lists up to 100, and more words find fewer.\n\
         Not searched: barn (not connected).\n"
    );
    let short = ["workspacer", "search", "a", "--hub-port", &port];
    let short = CommandLine::try_parse_from(short.into_iter().chain(["--token", "host-fixture"]));
    let (mut out, mut err) = (vec![], vec![]);
    execute(&short.unwrap(), &mut out, &mut err).await.unwrap();
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "Type at least two characters to search in chats.\n"
    );
    hub.shutdown().unwrap();
}
