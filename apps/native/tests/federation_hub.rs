#![cfg(feature = "rust-hub")]
//! Linked machines end to end: the native app's own hub links to a second
//! hub through Settings' peer editor, the second hub's sessions appear in
//! the roster keyed to it, a reply to one goes out as `hub:<peer>/…` with
//! the id that hub knows, and the machine going away greys its sessions
//! instead of dropping them.
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use wks_native::requests::{ContextRequest, Policy};
use wks_native::{
    controller::{Action, Command, Controller, View},
    embedded::{EmbeddedBackend, Mode, RustOptions},
    requests::TopologyRequest,
    topology::federation::{self, PeerAction},
};

async fn run(controller: &Controller, request: impl Into<ContextRequest>) -> Arc<View> {
    let request = request.into();
    let key = request.key();
    let mut views = controller.views.clone();
    let before = views.borrow().status(key).map_or(0, |s| s.number);
    controller.command(Command::Request(request)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let view: Arc<View> = views.borrow_and_update().clone();
            if view
                .status(key)
                .is_some_and(|s| !s.loading && s.number > before)
            {
                return view;
            }
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{key} never completed"))
}

async fn until(controller: &Controller, what: &str, holds: impl Fn(&View) -> bool) -> Arc<View> {
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let view: Arc<View> = views.borrow_and_update().clone();
            if holds(&view) {
                return view;
            }
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("never: {what}"))
}

#[tokio::test]
async fn a_linked_machines_sessions_are_listed_driven_through_it_and_kept_when_it_goes() {
    // The other machine: a hub whose roster holds one session, `s1`, and
    // that records what is sent to it.
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let record = sent.clone();
    let reads: Arc<Mutex<Vec<Value>>> = Arc::default();
    let read = reads.clone();
    let mut options = workspacer_hub::Options::default()
        .handler("sessions.snapshots", |_, _| async {
            Ok(json!([{
                "sessionId": "s1",
                "label": "Studio build",
                "provider": "claude",
                "mode": "input",
                "cwd": "/studio/repo",
            }]))
        })
        .handler("sessions.conversation", move |_, params| {
            read.lock().unwrap().push(params);
            async { Ok(json!({"seq": 1, "items": []})) }
        })
        .handler("sessions.sendMessage", move |_, params| {
            record.lock().unwrap().push(params);
            async { Ok(json!({"ok": true})) }
        });
    // Its files: what it is asked for, by the paths it knows.
    let read_there: Arc<Mutex<Vec<Value>>> = Arc::default();
    for (method, answer) in [
        (
            "git.status",
            json!({"root": "/studio/repo", "branch": "main",
                "files": [{"path": "a.rs", "staged": " ", "unstaged": "M"}]}),
        ),
        ("fs.read", json!({"contents": "there\n", "size": 6})),
        ("fs.compareWrite", json!({"saved": true})),
        ("config.get", json!({"terminal": {"shell": "/bin/there"}})),
        ("terminals.create", json!({"sessionId": "t1"})),
        ("sessions.attachTerminal", json!({"ok": true})),
        ("sessions.terminalInput", json!({"ok": true})),
        ("sessions.terminalResize", json!({"ok": true})),
        ("git.stage", json!({"ok": true})),
    ] {
        let record = read_there.clone();
        options = options.handler(method, move |_, params| {
            record.lock().unwrap().push(json!([method, params]));
            let answer = answer.clone();
            async move { Ok(answer) }
        });
    }
    let studio_tokens =
        std::env::temp_dir().join(format!("wks-native-studio-tokens-{}", std::process::id()));
    std::fs::create_dir_all(&studio_tokens).unwrap();
    let tokens = studio_tokens.join("tokens.json");
    let narrow =
        workspacer_hub::auth::mint(&tokens, workspacer_hub::auth::Scope::Triage, "narrow").unwrap();
    options.scoped_tokens = Some(tokens);
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "studio-owner-credential".into();
    let studio = workspacer_hub::Hub::start(options).unwrap();
    let address = studio.ready().await.unwrap().unwrap();

    // This machine: the app's own embedded hub.
    let root = std::env::temp_dir().join(format!(
        "wks-native-federation-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);
    options.claude_hooks = false;
    let config_dir = options.config_dir.clone();
    let peers_file = config_dir.join("peers.json");
    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    until(&controller, "connected", |view| view.shell.connected).await;
    // The token file sits in the config folder the hub created.
    std::fs::write(config_dir.join("studio.token"), "studio-owner-credential\n").unwrap();

    // Settings' editor: refused input never reaches the hub; a good row is
    // saved privately, without the token, and linked at once.
    let refused = run(
        &controller,
        TopologyRequest::PeerAction(PeerAction::Add {
            name: "studio".into(),
            url: format!("ftp://{address}"),
            token_file: "studio.token".into(),
            dispatch: false,
        }),
    )
    .await;
    assert!(refused.topology.peer_action.failure().is_some());
    assert!(!peers_file.exists());
    let added = run(
        &controller,
        TopologyRequest::PeerAction(PeerAction::Add {
            name: "studio".into(),
            url: format!("http://{address}"),
            token_file: "studio.token".into(),
            dispatch: false,
        }),
    )
    .await;
    assert_eq!(added.topology.peer_action.failure(), None);
    let config = added.topology.peer_config_state().unwrap();
    assert_eq!(config.applied, Some(true), "{config:?}");
    assert_eq!(config.peers.len(), 1);
    assert_eq!(config.peers[0].token_file, "studio.token");
    let written = std::fs::read_to_string(&peers_file).unwrap();
    assert!(!written.contains("studio-owner-credential"), "{written}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&peers_file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // The studio's session is listed, keyed to the studio.
    let key = federation::qualify("studio", "s1");
    let view = until(&controller, "the studio's session is listed", |view| {
        view.sessions.roster.iter().any(|s| s.id == key)
    })
    .await;
    let row = view.sessions.roster.iter().find(|s| s.id == key).unwrap();
    assert_eq!(row.label, "Studio build");
    assert!(view.topology.peers.reachable("studio"));

    // A reply goes to the studio with the id it knows, not to this hub.
    controller.command(Command::Select(key.clone())).unwrap();
    until(&controller, "the studio's conversation is read", |view| {
        view.sessions.selected.as_ref() == Some(&key) && !view.conversation.loading
    })
    .await;
    assert_eq!(reads.lock().unwrap()[0]["sessionId"], "s1");
    controller
        .command(Command::Act {
            session: key.clone(),
            action: Action::Send("hello from here".into()),
        })
        .unwrap();
    let view = until(&controller, "the reply settled", |view| {
        view.sessions
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.session == key)
    })
    .await;
    assert_eq!(view.sessions.receipt.as_ref().unwrap().error, None);
    let delivered = sent.lock().unwrap().clone();
    assert_eq!(delivered.len(), 1, "{delivered:?}");
    assert_eq!(delivered[0]["sessionId"], "s1");
    assert_eq!(delivered[0]["text"], "hello from here");

    // Its changes and files are read there and named by that machine here.
    use wks_native::conversation::links::{FileKind, FileTarget};
    use wks_native::requests::WorkspaceRequest;
    use wks_native::workspace::requests::GitAction;
    let folder = federation::place(key.as_str(), "/studio/repo");
    let changes = |cwd: &str| WorkspaceRequest::Changes { cwd: cwd.into() };
    let view = run(&controller, changes(&folder)).await;
    let status = view.workspace.changes.ready().expect("its status");
    assert_eq!(status.root.as_deref(), Some(folder.as_str()));
    assert_eq!(status.files[0].path, "a.rs");
    let preview = |session: &str, path: String| WorkspaceRequest::FilePreview {
        session: session.into(),
        target: FileTarget {
            path,
            line: None,
            column: None,
            kind: FileKind::Text,
        },
    };
    let file = format!("{folder}/a.rs");
    let view = run(&controller, preview(key.as_str(), file.clone())).await;
    let shown = view.workspace.file_preview.ready().expect("its file");
    assert_eq!(shown.contents.as_deref(), Some("there\n"));
    let asked = std::mem::take(&mut *read_there.lock().unwrap());
    assert_eq!(
        asked,
        [
            json!(["git.status", {"cwd": "/studio/repo"}]),
            json!(["fs.read", {"path": "/studio/repo/a.rs"}]),
        ]
    );
    // Nothing is changed there, and its paths are never taken for ones here.
    let staged = run(
        &controller,
        WorkspaceRequest::Git(GitAction::Stage {
            cwd: folder.clone(),
            path: None,
        }),
    )
    .await;
    assert!(staged.workspace.git_action.failure().is_some());
    let saved = run(
        &controller,
        WorkspaceRequest::SaveFile {
            session: key.to_string(),
            path: file.clone(),
            contents: "here\n".into(),
            base: "there\n".into(),
            force: true,
        },
    )
    .await;
    assert!(saved.workspace.file_save.failure().is_some());
    let mixed = run(&controller, preview("a-session-here", file)).await;
    assert!(mixed.workspace.file_preview.failure().is_some());
    assert_eq!(*read_there.lock().unwrap(), Vec::<Value>::new());

    // Its terminal is a shell there, in the session's folder, and what it
    // shows comes here.
    use wks_native::sessions::terminal::{Command as Shell, Status};
    controller
        .command(Command::Terminal(Shell::Open {
            agent: key.to_string(),
            cwd: folder.clone(),
            cols: 80,
            rows: 24,
        }))
        .unwrap();
    until(&controller, "the shell there is attached", |view| {
        (view.sessions.terminals.get(key.as_str())).is_some_and(|t| t.status == Status::Live)
    })
    .await;
    let asked = std::mem::take(&mut *read_there.lock().unwrap());
    assert!(
        asked.contains(&json!(["terminals.create",
            {"cwd": "/studio/repo", "cols": 80, "rows": 24, "shell": "/bin/there"}])),
        "{asked:?}"
    );
    assert!(asked.contains(&json!(["sessions.attachTerminal", {"sessionId": "t1"}])));
    let shell = federation::qualify("studio", "t1");
    let feed = controller.views.borrow().sessions.terminal_feed.clone();
    while feed.next(shell.as_str()).is_some() {}
    studio
        .handle()
        .publish(workspacer_hub::protocol::Event::new(
            "pty.bytes.t1",
            "brain",
            json!("aGk="),
        ))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while feed.next(shell.as_str()).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("its output");
    controller
        .command(Command::Terminal(Shell::Hide {
            agent: key.to_string(),
        }))
        .unwrap();
    read_there.lock().unwrap().clear();

    // Linked with less than full control, that machine refuses the read, and
    // the reason says what to change.
    std::fs::write(config_dir.join("narrow.token"), narrow.token).unwrap();
    run(
        &controller,
        TopologyRequest::PeerAction(PeerAction::Add {
            name: "narrow".into(),
            url: format!("http://{address}"),
            token_file: "narrow.token".into(),
            dispatch: false,
        }),
    )
    .await;
    until(&controller, "the narrow link is up", |view| {
        (view.topology.peers.links.get("narrow")).is_some_and(|link| link.connected)
    })
    .await;
    let view = run(&controller, changes("hub:narrow//studio/repo")).await;
    let refused = view.workspace.changes.failure().expect("refused there");
    assert!(
        refused.starts_with("narrow does not let this hub read its files."),
        "{refused}"
    );
    assert_eq!(*read_there.lock().unwrap(), Vec::<Value>::new());
    let unlinked = run(
        &controller,
        TopologyRequest::PeerAction(PeerAction::Remove {
            name: "narrow".into(),
        }),
    )
    .await;
    assert_eq!(unlinked.topology.peer_action.failure(), None);

    // The studio goes away: its session stays, unreachable.
    studio.shutdown().unwrap();
    let view = until(&controller, "the studio is unreachable", |view| {
        !view.topology.peers.reachable("studio")
    })
    .await;
    assert!(view.sessions.roster.iter().any(|s| s.id == key));

    let removed = run(
        &controller,
        TopologyRequest::PeerAction(PeerAction::Remove {
            name: "studio".into(),
        }),
    )
    .await;
    assert_eq!(removed.topology.peer_action.failure(), None);
    assert!(
        removed
            .topology
            .peer_config_state()
            .unwrap()
            .peers
            .is_empty()
    );
    drop(controller);
    drop(host);
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(studio_tokens);
}
