#![cfg(feature = "rust-hub")]
use serde_json::json;
use std::time::Duration;
use wks_native::{wire::backend::Backend, wire::bus::Event};

#[tokio::test]
async fn owned_rust_host_survives_viewer_drop_and_joins_every_reported_listener() {
    use wks_native::embedded::{
        EmbeddedBackend, Mode, RustOptions, Status, verify_owned_listeners_released,
    };
    let root = std::env::temp_dir().join(format!(
        "wks-native-owned-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.clone()).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);
    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    let status = host.status();
    let ready = tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ready.bus_url, "in-process");
    assert_eq!(ready.owned_listeners.len(), 4);
    assert!(ready.engine_api.is_some() && ready.engine_hook.is_some());
    let controller = host.controller();
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !views.borrow_and_update().shell.connected {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    drop(views);
    drop(controller);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        matches!(*status.borrow(), Status::Ready(_)),
        "dropping a viewer must not stop its owner"
    );
    host.shutdown().await.unwrap();
    assert!(matches!(*status.borrow(), Status::Stopped));
    verify_owned_listeners_released(&ready.owned_listeners)
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// Agents keep the MCP URL they launched with, and can outlive the app; a
/// restart on the same data directory must bind the same MCP port.
#[tokio::test]
async fn owned_rust_host_keeps_its_mcp_port_across_restarts() {
    use wks_native::embedded::{EmbeddedBackend, Mode, RustOptions};
    let root = std::env::temp_dir().join(format!(
        "wks-native-mcp-port-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let start = || async {
        let mut options = RustOptions::isolated(root.clone()).unwrap();
        options.home_dir = root.join("home");
        std::fs::create_dir_all(&options.home_dir).unwrap();
        options.usage_poll_on_boot = Some(false);
        options.claude_hooks = false;
        let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
        let ready = tokio::time::timeout(Duration::from_secs(30), host.ready())
            .await
            .unwrap()
            .unwrap();
        // engine api, engine hook, bus, then the MCP facade.
        let mcp = ready.owned_listeners[3].port();
        host.shutdown().await.unwrap();
        mcp
    };
    let first = start().await;
    assert_ne!(first, 0);
    let saved = std::fs::read_to_string(root.join("config/mcp-port")).unwrap();
    assert_eq!(saved.trim(), first.to_string());
    assert_eq!(start().await, first, "a restart reuses the saved MCP port");
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn native_backend_uses_in_memory_calls_and_events() {
    let options = workspacer_hub::Options::default()
        .handler("sessions.snapshots", |_, _| async { Ok(json!([])) });
    let hub = workspacer_hub::Hub::start(options).unwrap();
    assert!(hub.ready().await.unwrap().is_none());
    let (backend, events) = Backend::in_process(&hub.handle()).await.unwrap();
    assert!(matches!(events.recv().await.unwrap(), Event::Connected));
    assert_eq!(backend.snapshots().await.unwrap(), json!([]));
    backend
        .topics(["sessions.snapshot".into()].into())
        .await
        .unwrap();
    backend.snapshots().await.unwrap(); // actor barrier after subscription
    hub.handle()
        .publish(workspacer_hub::protocol::Event::new(
            "sessions.snapshot",
            "fixture",
            json!({"sessionId":"one"}),
        ))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(event,Event::Data {topic,data,..} if topic=="sessions.snapshot" && data["sessionId"]=="one")
    );
    hub.shutdown().unwrap();
    assert!(backend.snapshots().await.is_err());
}

/// Nobody reads the app's events while thousands arrive: they are kept to a
/// fixed number, the app is told it missed some in place of being cut off, and
/// what it reads after being told is where things ended.
#[tokio::test]
async fn a_view_that_stops_reading_stays_connected_and_is_told_what_it_missed() {
    let options = workspacer_hub::Options::default()
        .handler("sessions.snapshots", |_, _| async { Ok(json!(["now"])) });
    let hub = workspacer_hub::Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let (backend, events) = Backend::in_process(&hub.handle()).await.unwrap();
    assert!(matches!(events.recv().await.unwrap(), Event::Connected));
    backend
        .topics(["sessions.snapshot".into()].into())
        .await
        .unwrap();
    const LAST: u64 = 5_000;
    for n in 0..=LAST {
        hub.handle()
            .publish_wait(workspacer_hub::protocol::Event::new(
                "sessions.snapshot",
                "fixture",
                json!(n),
            ))
            .await
            .unwrap();
    }
    assert_eq!(backend.snapshots().await.unwrap(), json!(["now"]));
    assert!(events.len() <= 256, "{} events held", events.len());
    // `behind`: something is gone, and nothing since has said so.
    let (mut newest, mut behind, mut told) = (0, false, false);
    while let Ok(event) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await {
        match event.unwrap() {
            Event::Data { data, .. } => {
                let n = data.as_u64().unwrap();
                assert!(n >= newest, "{n} after {newest}");
                behind |= n > newest + 1 && !told;
                (newest, told) = (n, false);
            }
            Event::Missed => (behind, told) = (false, true),
            other => panic!("still connected, but got {other:?}"),
        }
    }
    assert!(!behind && (newest == LAST || told), "ended at {newest}");
    drop((backend, events));
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}

/// The hub does close a connection that leaves its answers unread. That ends
/// neither the app's event stream, which would shut the backend down, nor its
/// calls: it joins again.
#[tokio::test]
async fn a_connection_the_hub_closed_is_replaced_while_the_hub_is_up() {
    let (open, gate) = tokio::sync::watch::channel(false);
    let options = workspacer_hub::Options::default()
        .handler("sessions.snapshots", |_, _| async { Ok(json!([])) })
        .handler("fixture.wait", move |_, _| {
            let mut gate = gate.clone();
            async move {
                gate.wait_for(|open| *open).await?;
                Ok(json!(null))
            }
        });
    let hub = workspacer_hub::Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let (backend, events) = Backend::in_process(&hub.handle()).await.unwrap();
    assert!(matches!(events.recv().await.unwrap(), Event::Connected));
    // As many answers as the hub holds for one connection, and one more, all
    // while this (single) thread, which would read them, is held.
    let calls: Vec<_> = (0..256)
        .map(|_| {
            let backend = backend.clone();
            tokio::spawn(async move { backend.call("fixture.wait", json!({})).await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Work ahead of the subscription, so that its answer comes only once this
    // thread is held.
    for _ in 0..200 {
        let ahead = workspacer_hub::protocol::Event::new("sessions.snapshot", "fixture", json!(0));
        let _ = hub.handle().publish(ahead);
    }
    backend
        .topics(["sessions.snapshot".into()].into())
        .await
        .unwrap();
    open.send(true).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let next = async || {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .expect("the event stream goes on")
    };
    assert!(matches!(next().await, Event::Disconnected(_)));
    assert!(matches!(next().await, Event::Connected));
    for call in calls {
        let _ = call.await.unwrap();
    }
    assert_eq!(backend.snapshots().await.unwrap(), json!([]));
    backend
        .topics(["sessions.snapshot".into()].into())
        .await
        .unwrap();
    backend.snapshots().await.unwrap(); // actor barrier after subscription
    hub.handle()
        .publish(workspacer_hub::protocol::Event::new(
            "sessions.snapshot",
            "fixture",
            json!({"sessionId":"one"}),
        ))
        .unwrap();
    assert!(matches!(next().await, Event::Data { .. }));
    drop((backend, events));
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn embedded_power_pause_keeps_owner_alive_without_reconnecting() {
    use futures_util::future::BoxFuture;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct FakePower(Arc<AtomicUsize>);
    impl workspacer_hub::services::machine_power::PowerProvider for FakePower {
        fn check(&self) -> BoxFuture<'_, anyhow::Result<()>> {
            Box::pin(async { Ok(()) })
        }
        fn stop(&self) -> BoxFuture<'_, anyhow::Result<()>> {
            Box::pin(async {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }
    let stopped = Arc::new(AtomicUsize::new(0));
    let mut options = workspacer_hub::Options::default();
    options.machine_power_provider = Some(Arc::new(FakePower(stopped.clone())));
    let hub = workspacer_hub::Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let (backend, events) = Backend::in_process(&hub.handle()).await.unwrap();
    assert!(matches!(events.recv().await.unwrap(), Event::Connected));
    assert_eq!(
        backend.call("machine.stop", json!({})).await.unwrap()["accepted"],
        true
    );
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(4), events.recv())
            .await
            .unwrap()
            .unwrap(),
        Event::PowerPaused
    ));
    tokio::time::timeout(Duration::from_secs(2), async {
        while stopped.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!backend.can_resume_power_pause());
    assert!(backend.resume_power_pause().is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err(),
        "paused view channel closed and implicitly stopped its owner"
    );
    assert!(matches!(
        *hub.handle().status().borrow(),
        workspacer_hub::Status::Ready { .. }
    ));
    drop(backend);
    drop(events);
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}

/// The editor, explorer and per-agent terminal against the real embedded
/// backend: a hub-owned shell in the agent's folder, re-attached with its
/// output, kept out of the session list; compare-and-write saves; listings
/// with and without git-ignored entries. No model provider is launched.
#[cfg(unix)]
#[tokio::test]
async fn editor_explorer_and_agent_terminal_round_trip_through_the_owned_hub() {
    use std::sync::Arc;
    use wks_native::workspace::files::SaveOutcome;
    use wks_native::{
        controller::{Command, View},
        embedded::{EmbeddedBackend, Mode, RustOptions},
        requests::WorkspaceRequest,
        sessions::terminal::{self, Status},
    };
    let root = std::env::temp_dir().join(format!(
        "wks-native-editor-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.clone()).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);
    let project = root.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/lib.rs"), "fn one() {}\n").unwrap();
    std::fs::write(project.join(".gitignore"), "target/\n").unwrap();
    std::fs::create_dir(project.join("target")).unwrap();
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&project)
                .output()
                .unwrap()
                .status
                .success()
        )
    };
    git(&["init", "-q"]);
    let project_path = std::fs::canonicalize(&project).unwrap();
    let project_str = project_path.to_string_lossy().into_owned();

    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    let mut views = controller.views.clone();
    async fn wait(
        views: &mut tokio::sync::watch::Receiver<Arc<View>>,
        what: &str,
        mut done: impl FnMut(&View) -> bool,
    ) -> Arc<View> {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let view = views.borrow_and_update().clone();
                if done(&view) {
                    return view;
                }
                views.changed().await.unwrap();
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
    }
    wait(&mut views, "connection", |v| v.shell.connected).await;

    // Explorer listings: ignored entries only on request; `.git` never.
    let list = |include_ignored| {
        controller
            .command(Command::Request(
                wks_native::requests::ContextRequest::Workspace(WorkspaceRequest::ListDir {
                    path: project_str.clone(),
                    include_ignored,
                }),
            ))
            .unwrap()
    };
    let names = |view: &View| -> Vec<String> {
        view.workspace
            .file_tree
            .ready()
            .unwrap()
            .entries
            .iter()
            .map(|e| e.name.clone())
            .collect()
    };
    list(false);
    let view = wait(&mut views, "listing", |v| {
        v.workspace.file_tree.status().is_some_and(|s| !s.loading)
    })
    .await;
    assert_eq!(view.workspace.file_tree.error, None);
    // Folders first, then files; `target` is git-ignored and `.git` omitted.
    assert_eq!(names(&view), ["src", ".gitignore"]);
    let first = view.workspace.file_tree.number;
    list(true);
    let view = wait(&mut views, "listing with ignored", |v| {
        v.workspace
            .file_tree
            .status()
            .is_some_and(|s| !s.loading && s.number > first)
    })
    .await;
    let all = names(&view);
    assert!(all.contains(&"target".to_owned()) && !all.contains(&".git".to_owned()));
    assert!(view.workspace.file_tree.ready().unwrap().include_ignored);

    // Saves compare against what the editor loaded, then verify the write.
    let file = project_path
        .join("src/lib.rs")
        .to_string_lossy()
        .into_owned();
    let save = |contents: &str, base: &str, force: bool| {
        controller
            .command(Command::Request(
                wks_native::requests::ContextRequest::Workspace(WorkspaceRequest::SaveFile {
                    session: String::new(),
                    path: file.clone(),
                    contents: contents.into(),
                    base: base.into(),
                    force,
                }),
            ))
            .unwrap()
    };
    let mut last = 0;
    let mut saved = async |views: &mut tokio::sync::watch::Receiver<Arc<View>>| {
        let view = wait(views, "save", |v| {
            v.workspace
                .file_save
                .status()
                .is_some_and(|s| !s.loading && s.number > last)
        })
        .await;
        let state = view.workspace.file_save.clone();
        last = state.number;
        assert_eq!(state.error, None);
        state.ready().unwrap().clone()
    };
    save("fn two() {}\n", "fn one() {}\n", false);
    let result = saved(&mut views).await;
    assert!(matches!(result, SaveOutcome::Saved(_)));
    assert_eq!(
        std::fs::read_to_string(project.join("src/lib.rs")).unwrap(),
        "fn two() {}\n"
    );
    // Someone else wrote meanwhile: nothing is written, the conflict says why.
    std::fs::write(project.join("src/lib.rs"), "fn theirs() {}\n").unwrap();
    save("fn mine() {}\n", "fn two() {}\n", false);
    let result = saved(&mut views).await;
    assert_eq!(result, SaveOutcome::Changed("fn theirs() {}\n".into()));
    assert_eq!(
        std::fs::read_to_string(project.join("src/lib.rs")).unwrap(),
        "fn theirs() {}\n"
    );
    save("fn mine() {}\n", "fn two() {}\n", true);
    assert!(matches!(saved(&mut views).await, SaveOutcome::Saved(_)));
    assert_eq!(
        std::fs::read_to_string(project.join("src/lib.rs")).unwrap(),
        "fn mine() {}\n"
    );

    // The agent's terminal: a real shell in its folder.
    let agent = "agent-under-test".to_owned();
    controller
        .command(Command::Terminal(terminal::Command::Open {
            agent: agent.clone(),
            cwd: project_str.clone(),
            cols: 100,
            rows: 30,
        }))
        .unwrap();
    let view = wait(&mut views, "live terminal", |v| {
        v.sessions
            .terminals
            .get(agent.as_str())
            .is_some_and(|t| t.status == Status::Live)
            || v.sessions
                .terminals
                .get(agent.as_str())
                .is_some_and(|t| t.status == Status::Failed)
    })
    .await;
    let state = view.sessions.terminals[agent.as_str()].clone();
    assert_eq!(state.status, Status::Live, "{:?}", state.error);
    let shell = state.shell.clone().unwrap();
    let feed = view.sessions.terminal_feed.clone();
    let mut screen = terminal::Emulator::new(30, 100);
    let read_until = async |screen: &mut terminal::Emulator,
                            views: &mut tokio::sync::watch::Receiver<Arc<View>>,
                            needle: &str| {
        let shown = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                while let Some(op) = feed.next(&shell) {
                    screen.apply(op);
                }
                if screen.text().contains(needle) {
                    return;
                }
                let _ = tokio::time::timeout(Duration::from_millis(200), views.changed()).await;
            }
        })
        .await;
        if shown.is_err() {
            let why = why_blank(&controller, &agent, &project_str).await;
            panic!(
                "terminal never showed {needle:?}:\n{}\n{why}",
                screen.text()
            );
        }
    };
    let input = |text: &str| {
        controller
            .command(Command::Terminal(terminal::Command::Input {
                agent: agent.clone(),
                bytes: text.as_bytes().to_vec(),
            }))
            .unwrap()
    };
    input("echo wks-$((40+2)); pwd\r");
    read_until(&mut screen, &mut views, "wks-42").await;
    read_until(&mut screen, &mut views, &project_str).await;

    // The shell is not an agent: it never appears in the session list.
    controller.command(Command::Refresh).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let view = views.borrow().clone();
    assert!(!view.sessions.roster.iter().any(|s| s.id == shell));

    // Hidden and reopened: the same shell, its earlier output replayed.
    controller
        .command(Command::Terminal(terminal::Command::Hide {
            agent: agent.clone(),
        }))
        .unwrap();
    wait(&mut views, "detached", |v| {
        v.sessions.terminals[agent.as_str()].status == Status::Detached
    })
    .await;
    controller
        .command(Command::Terminal(terminal::Command::Open {
            agent: agent.clone(),
            cwd: project_str.clone(),
            cols: 100,
            rows: 30,
        }))
        .unwrap();
    let view = wait(&mut views, "re-attached", |v| {
        v.sessions.terminals[agent.as_str()].status == Status::Live
            && v.sessions.terminals[agent.as_str()].attach > state.attach
    })
    .await;
    assert_eq!(
        view.sessions.terminals[agent.as_str()].shell.as_ref(),
        Some(&shell)
    );
    let mut replay = terminal::Emulator::new(30, 100);
    read_until(&mut replay, &mut views, "wks-42").await;
    // And still streaming, not only replayed.
    input("echo again-$((6*7))\r");
    read_until(&mut replay, &mut views, "again-42").await;

    // A second agent owns an independent persistent shell in its own cwd.
    let second_cwd = root.join("second-project");
    std::fs::create_dir(&second_cwd).unwrap();
    let second_cwd = std::fs::canonicalize(second_cwd)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    controller
        .command(Command::Terminal(terminal::Command::Open {
            agent: "second-agent".into(),
            cwd: second_cwd.clone(),
            cols: 100,
            rows: 30,
        }))
        .unwrap();
    let second_view = wait(&mut views, "second shell", |v| {
        v.sessions
            .terminals
            .get("second-agent")
            .is_some_and(|t| t.status == Status::Live)
    })
    .await;
    let second_shell = second_view.sessions.terminals["second-agent"]
        .shell
        .clone()
        .unwrap();
    assert_ne!(second_shell, shell);
    controller
        .command(Command::Terminal(terminal::Command::Input {
            agent: "second-agent".into(),
            bytes: b"echo second-$((21*2)); pwd\r".to_vec(),
        }))
        .unwrap();
    let mut second_screen = terminal::Emulator::new(30, 100);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            while let Some(op) = feed.next(&second_shell) {
                second_screen.apply(op);
            }
            if second_screen.text().contains("second-42")
                && second_screen.text().contains(&second_cwd)
            {
                break;
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), views.changed()).await;
        }
    })
    .await
    .unwrap();
    assert!(!second_screen.text().contains("wks-42"));
    assert_eq!(
        views.borrow().sessions.terminals[agent.as_str()]
            .shell
            .as_ref(),
        Some(&shell)
    );

    // Restart ends that shell and starts another in the same folder.
    controller
        .command(Command::Terminal(terminal::Command::Restart {
            agent: agent.clone(),
            cwd: project_str.clone(),
            cols: 100,
            rows: 30,
        }))
        .unwrap();
    let view = wait(&mut views, "restarted", |v| {
        v.sessions.terminals[agent.as_str()].status == Status::Live
            && v.sessions.terminals[agent.as_str()]
                .shell
                .as_ref()
                .is_some_and(|s| s != &shell)
    })
    .await;
    assert_ne!(
        view.sessions.terminals[agent.as_str()].shell.as_ref(),
        Some(&shell)
    );

    drop(views);
    drop(controller);
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// What the terminal of `agent` came to, for a test that never saw its
/// output: what the window was told, the programs this process started, and
/// whether attaching again replays what the shell wrote.
#[cfg(unix)]
async fn why_blank(
    controller: &wks_native::controller::Controller,
    agent: &str,
    cwd: &str,
) -> String {
    use wks_native::controller::Command;
    use wks_native::sessions::terminal;
    let terminal = |command| controller.command(Command::Terminal(command)).unwrap();
    let state = controller
        .views
        .borrow()
        .sessions
        .terminals
        .get(agent)
        .cloned();
    let ps = std::process::Command::new("ps")
        .args(["-axo", "pid,ppid,pgid,stat,tty,command"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let me = std::process::id().to_string();
    let children: Vec<_> = ps
        .lines()
        .filter(|line| line.split_whitespace().nth(1) == Some(&me))
        .collect();
    let mut report = format!("terminal: {state:?}\nprograms:\n{}\n", children.join("\n"));
    if cfg!(target_os = "macos") {
        for pid in children.iter().filter_map(|c| c.split_whitespace().next()) {
            let sample = std::process::Command::new("/usr/bin/sample")
                .args([pid, "1", "-mayDie"])
                .output();
            if let Ok(sample) = sample {
                let text = String::from_utf8_lossy(&sample.stdout).into_owned();
                let lines: Vec<_> = text.lines().take(60).collect();
                report += &format!("sample of {pid}:\n{}\n", lines.join("\n"));
            }
        }
    }
    terminal(terminal::Command::Hide {
        agent: agent.into(),
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    terminal(terminal::Command::Open {
        agent: agent.into(),
        cwd: cwd.into(),
        cols: 100,
        rows: 30,
    });
    tokio::time::sleep(Duration::from_secs(2)).await;
    let feed = controller.views.borrow().sessions.terminal_feed.clone();
    let mut screen = terminal::Emulator::new(30, 100);
    if let Some(shell) = state.and_then(|t| t.shell) {
        while let Some(op) = feed.next(&shell) {
            screen.apply(op);
        }
    }
    report + &format!("attached again it shows:\n{}", screen.text().trim_end())
}

/// The first terminal after the hub starts answers what is typed, each time.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_terminal_of_a_new_hub_always_answers() {
    use wks_native::controller::Command;
    use wks_native::embedded::{EmbeddedBackend, Mode, RustOptions};
    use wks_native::sessions::terminal::{self, Status};
    for round in 0..20 {
        let root = std::env::temp_dir().join(format!(
            "wks-native-first-terminal-{}-{round}",
            std::process::id()
        ));
        let mut options = RustOptions::isolated(root.clone()).unwrap();
        options.home_dir = root.join("home");
        std::fs::create_dir(&options.home_dir).unwrap();
        options.usage_poll_on_boot = Some(false);
        let cwd = options.home_dir.to_string_lossy().into_owned();
        let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
        tokio::time::timeout(Duration::from_secs(30), host.ready())
            .await
            .unwrap()
            .unwrap();
        let controller = host.controller();
        let agent = "first";
        let mut views = controller.views.clone();
        let connected = views.wait_for(|v| v.shell.connected);
        tokio::time::timeout(Duration::from_secs(20), connected)
            .await
            .unwrap()
            .unwrap();
        controller
            .command(Command::Terminal(terminal::Command::Open {
                agent: agent.into(),
                cwd: cwd.clone(),
                cols: 100,
                rows: 30,
            }))
            .unwrap();
        let settled = views.wait_for(|v| {
            let terminal = v.sessions.terminals.get(agent);
            terminal.is_some_and(|t| matches!(t.status, Status::Live | Status::Failed))
        });
        let view = tokio::time::timeout(Duration::from_secs(20), settled)
            .await
            .unwrap()
            .unwrap()
            .clone();
        let state = &view.sessions.terminals[agent];
        assert_eq!(state.status, Status::Live, "{:?}", state.error);
        let shell = state.shell.clone().unwrap();
        let feed = view.sessions.terminal_feed.clone();
        controller
            .command(Command::Terminal(terminal::Command::Input {
                agent: agent.into(),
                bytes: b"echo wks-$((40+2))\r".to_vec(),
            }))
            .unwrap();
        let mut screen = terminal::Emulator::new(30, 100);
        let answered = tokio::time::timeout(Duration::from_secs(20), async {
            while !screen.text().contains("wks-42") {
                while let Some(op) = feed.next(&shell) {
                    screen.apply(op);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if answered.is_err() {
            let shown = screen.text();
            let why = why_blank(&controller, agent, &cwd).await;
            panic!(
                "round {round}: no answer, only {:?}\n{why}",
                shown.trim_end()
            );
        }
        host.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A second chat in the app that runs its own hub: another in-process
/// connection, whose events are its own.
#[tokio::test]
async fn another_in_process_connection_is_its_own() {
    let options = workspacer_hub::Options::default()
        .handler("sessions.snapshots", |_, _| async { Ok(json!([])) });
    let hub = workspacer_hub::Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let (first, first_events) = Backend::in_process(&hub.handle()).await.unwrap();
    let (second, second_events) = first.another().await.unwrap();
    for events in [&first_events, &second_events] {
        assert!(matches!(events.recv().await.unwrap(), Event::Connected));
    }
    second
        .topics(["sessions.snapshot".into()].into())
        .await
        .unwrap();
    second.snapshots().await.unwrap();
    hub.handle()
        .publish(workspacer_hub::protocol::Event::new(
            "sessions.snapshot",
            "fixture",
            json!({"sessionId":"one"}),
        ))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(2), second_events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(event, Event::Data { topic, .. } if topic == "sessions.snapshot"));
    assert!(first_events.is_empty());
    // One project change at a time, whichever chat makes it.
    let turn = first.project_write().await;
    let waiting = tokio::time::timeout(Duration::from_millis(50), second.project_write()).await;
    assert!(waiting.is_err());
    drop(turn);
    second.project_write().await;
    // The first goes on without the second.
    drop((second, second_events));
    assert_eq!(first.snapshots().await.unwrap(), json!([]));
    hub.shutdown().unwrap();
}
