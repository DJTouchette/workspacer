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
#[tokio::test]
async fn actual_shell_pty_replay_raw_input_resize_viewer_leases_and_owned_shutdown() {
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut options = Options::default();
    options.home_dir = Some(dir.path().into());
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
    let first = Client::connect(&backend.handle()).await.unwrap();
    let second = Client::connect(&backend.handle()).await.unwrap();
    let error = first
        .call(
            "terminals.create",
            json!({"shell":"/tmp/untrusted-program","cwd":dir.path()}),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("login shells"),
        "wrong refusal: {error}"
    );
    let mut first_events = first.events();
    first
        .topics(["facade.openTerminal".into()].into())
        .await
        .unwrap();
    first
        .call(
            "terminals.open",
            json!({"cwd":format!(" \t{}/\r", dir.path().display()),"command":"echo visible-only","label":"Visible request","parentSessionId":"parent-fixture"}),
        )
        .await
        .unwrap();
    let visible = tokio::time::timeout(Duration::from_secs(5), first_events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(visible.topic, "facade.openTerminal");
    assert_eq!(
        visible.data.unwrap(),
        json!({"cwd":dir.path(),"command":"echo visible-only","label":"Visible request","parentSessionId":"parent-fixture"})
    );
    for field in ["cwd", "command", "label", "parentSessionId"] {
        let mut params = json!({});
        params[field] = json!(42);
        assert!(
            first.call("terminals.open", params).await.is_err(),
            "{field}"
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(30), first_events.recv())
            .await
            .is_err()
    );
    // Go's typed struct decoder accepts null defaults, but not scalar/array roots.
    assert_eq!(
        first.call("terminals.open", Value::Null).await.unwrap(),
        json!({"ok":true})
    );
    let defaults = tokio::time::timeout(Duration::from_secs(5), first_events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        defaults.data.unwrap(),
        json!({"cwd":dir.path(),"command":"","label":"","parentSessionId":""})
    );
    for method in [
        "terminals.open",
        "sessions.terminalInput",
        "terminals.create",
    ] {
        for params in [json!([]), json!(42), json!("invalid"), json!(false)] {
            assert!(
                first.call(method, params.clone()).await.is_err(),
                "{method} accepted {params}"
            );
        }
    }
    assert!(
        first
            .call("sessions.snapshots", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    let spawned = first
        .call(
            "terminals.create",
            json!({"shell":"/bin/sh","cwd":dir.path(),"cols":80,"rows":24}),
        )
        .await
        .unwrap();
    let id = spawned["sessionId"].as_str().unwrap().to_owned();
    first
        .topics([format!("pty.bytes.{id}")].into())
        .await
        .unwrap();
    first
        .call("sessions.attachTerminal", json!({"sessionId":id}))
        .await
        .unwrap();
    first
        .call(
            "sessions.terminalInput",
            json!({"sessionId":id,"data":"printf 'pid-proof:%s\\n' \"$$\"\r"}),
        )
        .await
        .unwrap();
    let output = bytes_until(&mut first_events, &id, b"pid-proof:").await;
    // The echoed command itself contains the marker; wait for the numeric result.
    let mut all = output;
    let proof = regex::Regex::new(r"pid-proof:([0-9]+)").unwrap();
    let pid = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let text = String::from_utf8_lossy(&all);
            if let Some(pid) = proof.captures(&text).and_then(|m| m[1].parse::<i32>().ok()) {
                break pid;
            }
            let ev = first_events.recv().await.unwrap();
            if ev.topic == format!("pty.bytes.{id}") {
                all.extend(
                    base64::engine::general_purpose::STANDARD
                        .decode(ev.data.as_ref().unwrap().as_str().unwrap())
                        .unwrap(),
                );
            }
        }
    })
    .await
    .unwrap();
    first
        .call(
            "sessions.terminalResize",
            json!({"sessionId":id,"cols":90,"rows":40}),
        )
        .await
        .unwrap();
    first.call("sessions.terminalInput",json!({"sessionId":id,"bytesB64":base64::engine::general_purpose::STANDARD.encode(b"stty size\r")})).await.unwrap();
    bytes_until(&mut first_events, &id, b"40 90").await;
    first.call("sessions.terminalInput",json!({"sessionId":id,"bytesB64":base64::engine::general_purpose::STANDARD.encode(b"printf 'wire-' ; printf 'bytes\\n'\r"),"data":"exit\r"})).await.unwrap();
    bytes_until(&mut first_events, &id, b"wire-bytes").await;
    assert!(
        first
            .call(
                "sessions.terminalInput",
                json!({"sessionId":id,"bytesB64":"invalid!","data":"exit\r"})
            )
            .await
            .is_err()
    );
    assert!(
        first
            .call(
                "sessions.terminalInput",
                json!({"sessionId":id,"bytesB64":"AQI=","data":42})
            )
            .await
            .is_err()
    );
    let mut second_events = second.events();
    second
        .topics([format!("pty.bytes.{id}")].into())
        .await
        .unwrap();
    second
        .call("sessions.attachTerminal", json!({"sessionId":id}))
        .await
        .unwrap();
    let replay = bytes_until(&mut second_events, &id, b"pid-proof:").await;
    assert!(replay.starts_with(b"\x1bc"));
    first
        .call("sessions.detachTerminal", json!({"sessionId":id}))
        .await
        .unwrap();
    assert_eq!(
        first
            .call("sessions.terminalKeepalive", json!({"sessionId":id}))
            .await
            .unwrap()["ok"],
        false
    );
    assert_eq!(
        second
            .call("sessions.terminalKeepalive", json!({"sessionId":id}))
            .await
            .unwrap()["ok"],
        true
    );
    assert!(
        second
            .call(
                "sessions.terminalInput",
                json!({"sessionId":id,"bytesB64":"invalid!"})
            )
            .await
            .is_err()
    );
    second
        .call(
            "sessions.terminalInput",
            json!({"sessionId":id,"data":"printf '\\377raw-proof\\n'\r"}),
        )
        .await
        .unwrap();
    let output = bytes_until(&mut second_events, &id, b"\xffraw-proof").await;
    assert!(output.contains(&255));
    second
        .call("sessions.detachTerminal", json!({"sessionId":id}))
        .await
        .unwrap();
    assert_eq!(
        second
            .call("sessions.terminalKeepalive", json!({"sessionId":id}))
            .await
            .unwrap()["ok"],
        false
    );
    let natural = first
        .call(
            "terminals.create",
            json!({"shell":"/bin/sh","cwd":dir.path()}),
        )
        .await
        .unwrap();
    let natural_id = natural["sessionId"].as_str().unwrap();
    second
        .topics([format!("pty.bytes.{natural_id}"), "pty.exit".into()].into())
        .await
        .unwrap();
    second
        .call("sessions.attachTerminal", json!({"sessionId":natural_id}))
        .await
        .unwrap();
    second
        .call(
            "sessions.terminalInput",
            json!({"sessionId":natural_id,"data":"exit\r"}),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = second_events.recv().await.unwrap();
            if event.topic == "pty.exit"
                && event
                    .data
                    .as_ref()
                    .is_some_and(|v| v["sessionId"] == natural_id)
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let rows = first.call("sessions.snapshots", json!({})).await.unwrap();
            if rows
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["sessionId"] != natural_id)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    first.close();
    second.close();
    backend.shutdown().await.unwrap();
    assert_ne!(
        unsafe { libc::kill(pid, 0) },
        0,
        "owned shell child survived backend shutdown"
    );
}

/// A saved command is typed into a shell of its own; asking again finds it
/// running, or types it again at the prompt, and never opens a second one.
#[tokio::test]
async fn a_saved_command_runs_in_a_terminal_of_its_own() {
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (project, worktree) = (dir.path().join("app"), dir.path().join("tree"));
    let config = dir.path().join("config");
    for path in [&project, &worktree, &config] {
        std::fs::create_dir(path).unwrap();
    }
    // Not `http.server`: it looks its own name up before it listens, which can
    // take longer than this test waits (half a minute on a Mac).
    let listen = dir.path().join("listen.py");
    std::fs::write(
        &listen,
        "import socket, time\nopen_port = socket.create_server(('127.0.0.1', 0))\ntime.sleep(300)\n",
    )
    .unwrap();
    std::fs::write(
        config.join("config.yaml"),
        serde_json::to_string(&json!({"scripts": {project.to_str().unwrap(): [
            {"name": "where", "command": "echo \"at=$(basename $PWD) of=$(basename $SOURCE)\""},
            {"name": "serve", "command": "sleep 300"},
            {"name": "web", "command": format!("exec python3 {}", listen.display())},
        ]}}))
        .unwrap(),
    )
    .unwrap();
    let mut options = Options::default();
    options.home_dir = Some(dir.path().into());
    options.config_dir = Some(config);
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
    let run = async |name: &str, cwd: &std::path::Path, restart: bool| {
        let answer = client
            .call(
                "terminals.run",
                json!({"project": project, "name": name, "cwd": cwd, "shell": "/bin/sh", "restart": restart}),
            )
            .await
            .unwrap();
        let text = |key: &str| answer[key].as_str().unwrap().to_owned();
        (text("sessionId"), text("state"))
    };
    // Runs `name` until the hub answers `state`: what ends or starts in a
    // shell takes a moment to show.
    let until = async |name: &str, state: &str| {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let (session, answered) = run(name, &worktree, false).await;
                if answered == state {
                    return session;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap()
    };
    for (params, why) in [
        (
            json!({"project": project, "name": "rm -rf"}),
            "no saved command",
        ),
        (
            json!({"project": worktree, "name": "serve"}),
            "no saved command",
        ),
        (json!({"project": project}), "needs the project"),
        (
            json!({"project": project, "name": "serve", "shell": "/tmp/x"}),
            "login shells",
        ),
    ] {
        let error = client.call("terminals.run", params).await.unwrap_err();
        assert!(error.to_string().contains(why), "{error}");
    }

    let (session, state) = run("where", &worktree, false).await;
    assert_eq!(state, "started");
    let mut events = client.events();
    client
        .topics([format!("pty.bytes.{session}")].into())
        .await
        .unwrap();
    client
        .call("sessions.attachTerminal", json!({"sessionId": session}))
        .await
        .unwrap();
    bytes_until(&mut events, &session, b"at=tree of=app").await;
    assert_eq!(until("where", "again").await, session);
    bytes_until(&mut events, &session, b"at=tree of=app").await;

    let (serving, _) = run("serve", &worktree, false).await;
    assert_ne!(serving, session);
    // The same command in another folder has a terminal of its own.
    let (elsewhere, state) = run("serve", &project, false).await;
    assert_eq!(state, "started");
    assert_ne!(elsewhere, serving);
    tokio::time::sleep(Duration::from_millis(3200)).await;
    assert_eq!(
        run("serve", &worktree, false).await,
        (serving.clone(), "running".into())
    );
    let (fresh, state) = run("serve", &worktree, true).await;
    assert_eq!(state, "started");
    assert_ne!(fresh, serving);

    // A command that opens a port is listed with it, and as whose it is.
    let (web, _) = run("web", &worktree, false).await;
    let server = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let answer = client.call("sessions.servers", json!({})).await.unwrap();
            let servers = answer["servers"].as_array().unwrap().clone();
            if let Some(server) = servers.into_iter().find(|s| s["terminalId"] == *web) {
                return server;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(server["program"], "listen");
    assert_eq!(server["exposed"], false);
    assert_eq!(server["host"], "localhost");
    assert_eq!(server["command"]["name"], "web");
    assert_eq!(server["folder"], json!(worktree));
    let port = server["port"].as_u64().unwrap() as u16;
    std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    // One the user ended starts over.
    client
        .call(
            "sessions.signal",
            json!({"sessionId": fresh, "signal": "SIGKILL"}),
        )
        .await
        .unwrap();
    assert_ne!(until("serve", "started").await, fresh);
    client.close();
    backend.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_linked_machines_shell_is_driven_from_here_and_only_while_it_is_shown() {
    use workspacer_hub::{
        Hub,
        auth::{self, Scope},
        federation::Peer,
    };
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let there = dir.path().join("there.json");
    let narrow = auth::mint(&there, Scope::Triage, "narrow link").unwrap();
    let mut options = Options::default();
    options.home_dir = Some(dir.path().into());
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "studio-fixture".into();
    options.scoped_tokens = Some(there);
    let studio = Backend::start(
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
    let address = studio.handle().ready().await.unwrap().unwrap();
    let here = dir.path().join("here.json");
    let triage = auth::mint(&here, Scope::Triage, "phone").unwrap();
    let mut options =
        Options::default().plugin_token("plugin-token", "fixture", vec!["pty.bytes.*".into()]);
    options.scoped_tokens = Some(here);
    options.federation_peers = [
        ("studio", "studio-fixture"),
        ("narrow", narrow.token.as_str()),
    ]
    .map(|(name, token)| Peer {
        name: name.into(),
        url: format!("ws://{address}/bus"),
        token: token.into(),
        dispatch: false,
    })
    .into();
    let local = Hub::start(options).unwrap();
    local.ready().await.unwrap();
    let first = Client::connect(&local.handle()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let peers = first.call("federation.peers", json!({})).await.unwrap();
            let peers = peers.as_array().unwrap();
            if peers.len() == 2 && peers.iter().all(|peer| peer["connected"] == true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let shell = json!({"shell":"/bin/sh","cwd":dir.path(),"cols":80,"rows":24});
    // Both sides decide: a connection here with less, and a link with less.
    let phone = Client::from_connection(
        local
            .handle()
            .connect_authenticated(triage.token, false)
            .await
            .unwrap(),
    );
    for (client, method) in [
        (&phone, "hub:studio/terminals.create"),
        (&phone, "hub:studio/sessions.attachTerminal"),
        (&first, "hub:narrow/terminals.create"),
        (&first, "hub:narrow/sessions.attachTerminal"),
    ] {
        let mut params = shell.clone();
        params["sessionId"] = "any".into();
        let refused = client.call(method, params).await.unwrap_err().to_string();
        assert!(refused.contains("not authorized"), "{method}: {refused}");
    }
    let spawned = first
        .call("hub:studio/terminals.create", shell)
        .await
        .unwrap();
    let id = spawned["sessionId"].as_str().unwrap().to_owned();
    let key = format!("hub:studio/{id}");
    let topics = || {
        [
            format!("pty.bytes.{key}"),
            "pty.exit".into(),
            "pty.desync".into(),
        ]
        .into()
    };
    // A plugin hears no terminal of another machine, whatever it was allowed.
    let plugin = Client::from_connection(
        local
            .handle()
            .connect_authenticated("plugin-token".into(), false)
            .await
            .unwrap(),
    );
    let mut overheard = plugin.events();
    plugin.topics(["pty.bytes.*".into()].into()).await.unwrap();

    let target = json!({"sessionId": id});
    let type_in = |text: &str| json!({"sessionId": id, "data": text});
    let mut events = first.events();
    first.topics(topics()).await.unwrap();
    first
        .call("hub:studio/sessions.attachTerminal", target.clone())
        .await
        .unwrap();
    first
        .call(
            "hub:studio/sessions.terminalInput",
            type_in("printf 'far-%s\\n' away\r"),
        )
        .await
        .unwrap();
    bytes_until(&mut events, &key, b"far-away").await;
    first
        .call(
            "hub:studio/sessions.terminalResize",
            json!({"sessionId":id,"cols":90,"rows":40}),
        )
        .await
        .unwrap();
    first
        .call("hub:studio/sessions.terminalInput", type_in("stty size\r"))
        .await
        .unwrap();
    bytes_until(&mut events, &key, b"40 90").await;

    // A second window: one closing leaves it to the other.
    let second = Client::connect(&local.handle()).await.unwrap();
    let mut second_events = second.events();
    second.topics(topics()).await.unwrap();
    let keep = |client: Client| {
        let target = target.clone();
        async move {
            client
                .call("hub:studio/sessions.terminalKeepalive", target)
                .await
                .unwrap()
        }
    };
    assert_eq!(keep(second.clone()).await["ok"], false);
    second
        .call("hub:studio/sessions.attachTerminal", target.clone())
        .await
        .unwrap();
    bytes_until(&mut second_events, &key, b"far-away").await;
    first
        .call("hub:studio/sessions.detachTerminal", target.clone())
        .await
        .unwrap();
    assert_eq!(keep(first.clone()).await["ok"], false);
    assert_eq!(keep(second.clone()).await["ok"], true);
    second
        .call(
            "hub:studio/sessions.terminalInput",
            type_in("printf 'still-%s\\n' here\r"),
        )
        .await
        .unwrap();
    bytes_until(&mut second_events, &key, b"still-here").await;
    // Shown by nobody, nothing of it comes over.
    second
        .call("hub:studio/sessions.detachTerminal", target.clone())
        .await
        .unwrap();
    while second_events.try_recv().is_ok() {}
    // Nor is it sent: that hub has output to publish only while attached.
    let there = Client::connect(&studio.handle()).await.unwrap();
    let mut sent = there.events();
    there.topics(["pty.bytes.*".into()].into()).await.unwrap();
    second
        .call(
            "hub:studio/sessions.terminalInput",
            type_in("echo unheard\r"),
        )
        .await
        .unwrap();
    let quiet = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            let event = second_events.recv().await.unwrap();
            if event.topic.starts_with("pty.") {
                break event;
            }
        }
    })
    .await;
    assert!(quiet.is_err(), "{:?}", quiet.map(|event| event.topic));
    assert!(sent.try_recv().is_err());

    // One window goes as another comes: whoever is last keeps its stream.
    for _ in 0..20 {
        let attach = |client: &Client| {
            let (client, target) = (client.clone(), target.clone());
            async move {
                client
                    .call("hub:studio/sessions.attachTerminal", target)
                    .await
            }
        };
        attach(&first).await.unwrap();
        let gone = first.call("hub:studio/sessions.detachTerminal", target.clone());
        let (gone, came) = tokio::join!(gone, attach(&second));
        gone.unwrap();
        came.unwrap();
        assert_eq!(keep(second.clone()).await["ok"], true);
        second
            .call("hub:studio/sessions.detachTerminal", target.clone())
            .await
            .unwrap();
    }
    while second_events.try_recv().is_ok() {}

    // Attached again, the screen is replayed, and its end is told.
    second
        .call("hub:studio/sessions.attachTerminal", target.clone())
        .await
        .unwrap();
    bytes_until(&mut second_events, &key, b"unheard").await;
    second
        .call("hub:studio/sessions.terminalInput", type_in("exit\r"))
        .await
        .unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = second_events.recv().await.unwrap();
            if event.topic == "pty.exit" {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(ended.hub, "studio");
    assert_eq!(ended.data.unwrap()["sessionId"], key);
    while let Ok(event) = overheard.try_recv() {
        assert!(!event.topic.starts_with("pty.bytes.hub:"));
    }
    local.shutdown().unwrap();
    studio.shutdown().await.unwrap();
}
