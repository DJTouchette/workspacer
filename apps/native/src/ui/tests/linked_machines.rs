//! Linked machines (hub federation): their sessions in the sidebar, the
//! machine filter, controls that only work on this machine, and the peer
//! editor in Settings → Remote.
use super::*;
use wks_native::topology::federation::{self as fed, Link, PeerAction};

const REMOTE: &str = "hub:studio/s1";

/// This machine's `s1` and the studio's `s1`, the studio linked or not.
fn linked(selected: &str, reachable: bool) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    view.sessions.selected = Some(selected.into());
    view.sessions.roster = Arc::new(vec![
        Session {
            id: "s1".into(),
            label: "Here".into(),
            cwd: "/home/u/repo".into(),
            mode: Some("input".into()),
            ..Default::default()
        },
        Session {
            id: REMOTE.into(),
            label: "There".into(),
            cwd: "/studio/repo".into(),
            mode: Some("input".into()),
            ..Default::default()
        },
    ]);
    view.topology.peers.read = true;
    view.topology.peers.links.insert(
        "studio".into(),
        Link {
            connected: reachable,
            ..Default::default()
        },
    );
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

fn refresh(visual: &mut VisualTestContext) {
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<ContextRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(request) => Some(request),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_linked_machines_session_is_labelled_and_kept_apart_from_the_same_id_here(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, linked(REMOTE, true));
    // A reply typed into the studio's session is addressed to it by its
    // key; the client sends it as `hub:studio/sessions.sendMessage`.
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("ship it");
    visual.simulate_keystrokes("ctrl-enter");
    let sent = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Act { session, action } => Some((session, action)),
            _ => None,
        })
        .expect("the reply is sent");
    assert_eq!(sent.0, REMOTE);
    let (method, params) = sent.1.wire(sent.0.as_str());
    let routed = fed::route(method, params).unwrap();
    assert_eq!(routed.method, "hub:studio/sessions.sendMessage");
    assert_eq!(routed.params["sessionId"], "s1");
    assert_eq!(routed.params["text"], "ship it");
    // Both rows, only the studio's labelled with its machine.
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.visible_sessions(cx).len(), 2)
    });
    let labelled: Vec<usize> = (0..2)
        .filter(|ix| {
            visual
                .debug_bounds(["sidebar-host-0", "sidebar-host-1"][*ix])
                .is_some()
        })
        .collect();
    assert_eq!(labelled.len(), 1, "one row names its machine");
    let there = labelled[0];
    let here = 1 - there;
    // Opening each selects that machine's session, never the other.
    for (ix, id) in [(here, "s1"), (there, REMOTE)] {
        let row = visual
            .debug_bounds(["sidebar-session-0", "sidebar-session-1"][ix])
            .unwrap();
        visual.simulate_click(row.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(
            effects(&mut commands)
                .iter()
                .any(|c| matches!(c, Command::Select(selected) if selected == id)),
            "row {ix} opens {id}"
        );
    }
}

#[gpui::test]
fn an_unreachable_machine_greys_its_sessions_instead_of_dropping_them(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, linked("s1", false));
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.visible_sessions(cx).len(), 2, "kept while unreachable");
        assert!(!this.host_reachable("studio"));
        assert!(
            this.host_reachable("unknown"),
            "a stamped row is a sign of life"
        );
    });
    let there = (0..2)
        .find(|ix| {
            visual
                .debug_bounds(["sidebar-host-0", "sidebar-host-1"][*ix])
                .is_some()
        })
        .unwrap();
    // Archive is this hub's list; it is off for the studio's row.
    let archive = visual
        .debug_bounds(["sidebar-archive-0", "sidebar-archive-1"][there])
        .unwrap();
    visual.simulate_click(archive.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(
        !effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Request(_))),
        "nothing is archived"
    );
    // The filter says so too.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            let filter = this.render_host_filter(cx);
            assert!(filter.is_some());
        })
    });
    assert!(visual.debug_bounds("sidebar-host-filter").is_some());
}

#[gpui::test]
fn the_machine_filter_lists_this_machine_or_one_linked_machine(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, linked("s1", true));
    let visible = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, cx| {
            this.visible_sessions(cx)
                .into_iter()
                .map(|ix| this.view.sessions.roster[ix].id.to_string())
                .collect::<Vec<_>>()
        })
    };
    // All hosts · This machine · studio
    click(&mut visual, "host-filter-1");
    assert_eq!(visible(&mut visual), vec!["s1".to_owned()]);
    click(&mut visual, "host-filter-2");
    assert_eq!(visible(&mut visual), vec![REMOTE.to_owned()]);
    click(&mut visual, "host-filter-0");
    assert_eq!(visible(&mut visual).len(), 2);
    // With no linked machine there is nothing to filter by.
    let mut alone = state("a");
    alone.topology.peers.read = true;
    show(&workspace, &mut visual, alone);
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            let ids: Vec<String> = this
                .view
                .sessions
                .roster
                .iter()
                .map(|s| s.id.to_string())
                .collect();
            assert_eq!(ids, ["a", "b"]);
            assert!(this.render_host_filter(cx).is_none());
        })
    });
}

#[gpui::test]
fn controls_that_run_on_this_machine_are_off_for_a_linked_machines_session(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, linked(REMOTE, true));
    reveal_title(&workspace, &mut visual);
    if let Some(bounds) = visual.debug_bounds("attach-file") {
        visual.simulate_click(bounds.center(), gpui::Modifiers::default());
        visual.run_until_parked();
    }
    let sent = effects(&mut commands);
    assert!(
        !sent.iter().any(|c| matches!(
            c,
            Command::Request(_) | Command::Terminal(_) | Command::Act { .. }
        )),
        "attaching did something for a session on another machine"
    );
    // Shortcuts and features refuse with a reason.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras.notice.clear();
            this.open_feature(Screen::PullRequest, window, cx);
            assert_eq!(this.screen, Screen::Conversation);
            assert_eq!(this.extras.notice, fed::REMOTE_ONLY_THERE);
        })
    });
    assert!(requests(&mut commands).is_empty());
    // The same controls work for this machine's session.
    show(&workspace, &mut visual, linked("s1", true));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Changes, window, cx)
        })
    });
    assert!(requests(&mut commands).iter().any(|r| matches!(
        r,
        ContextRequest::Workspace(WorkspaceRequest::Changes { cwd }) if cwd == "/home/u/repo"
    )));
}

/// Put a settled answer in `view`, as the backend hands it over.
fn answer(
    view: &mut View,
    number: u64,
    request: WorkspaceRequest,
    value: std::result::Result<serde_json::Value, &str>,
) {
    view.put_request(RequestState {
        number,
        request: request.into(),
        loading: false,
        error: value.as_ref().err().map(|e| (*e).to_owned()),
        value: Arc::new(value.unwrap_or_default()),
    });
}

/// Every path a request from Review, the editor or the search names.
fn named_paths(requests: &[ContextRequest]) -> Vec<String> {
    requests
        .iter()
        .filter_map(|r| match r {
            ContextRequest::Workspace(request) => Some(match request {
                WorkspaceRequest::Changes { cwd }
                | WorkspaceRequest::BranchChanges { cwd, .. }
                | WorkspaceRequest::BranchDiff { cwd, .. }
                | WorkspaceRequest::Diff { cwd, .. }
                | WorkspaceRequest::CommitDiff { cwd, .. }
                | WorkspaceRequest::Log { cwd } => cwd.clone(),
                WorkspaceRequest::ListDir { path, .. } => path.clone(),
                WorkspaceRequest::FilePreview { target, .. } => target.path.clone(),
                WorkspaceRequest::SearchProject(query) => query.cwd.clone(),
                other => panic!("not a read of the folder: {other:?}"),
            }),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_linked_machines_changes_are_read_there_and_only_read(cx: &mut TestAppContext) {
    const THERE: &str = "hub:studio//studio/repo";
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, linked(REMOTE, true));
    requests(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Changes, window, cx);
            assert_eq!(this.screen, Screen::Changes);
        })
    });
    visual.run_until_parked();
    // Status and the branch, on that machine. No fetch and no pull request
    // lookup: `named_paths` would have refused them.
    let asked = requests(&mut commands);
    assert_eq!(named_paths(&asked), [THERE, THERE], "{asked:?}");
    let mut view = linked(REMOTE, true);
    answer(
        &mut view,
        1,
        WorkspaceRequest::Changes { cwd: THERE.into() },
        Ok(serde_json::json!({
            "root": THERE, "branch": "main", "upstream": "origin/main", "ahead": 2, "behind": 1,
            "files": [{"path": "src/a.rs", "staged": " ", "unstaged": "M"},
                      {"path": "b.rs", "staged": "A", "unstaged": " "}]
        })),
    );
    answer(
        &mut view,
        2,
        WorkspaceRequest::BranchChanges {
            cwd: THERE.into(),
            base: None,
        },
        Ok(serde_json::json!({"root": THERE, "branch": "main", "files": []})),
    );
    show(&workspace, &mut visual, view.clone());
    let asked = requests(&mut commands);
    assert!(named_paths(&asked).iter().all(|path| path == THERE));
    assert!(asked.iter().any(|r| matches!(
        r,
        ContextRequest::Workspace(WorkspaceRequest::Diff { cwd, path, .. })
            if cwd == THERE && path == "src/a.rs"
    )));
    answer(
        &mut view,
        3,
        WorkspaceRequest::Diff {
            cwd: THERE.into(),
            path: "src/a.rs".into(),
            old_path: None,
            staged: false,
            untracked: false,
        },
        Ok(serde_json::json!({
            "diff": "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\n"
        })),
    );
    show(&workspace, &mut visual, view.clone());
    for shown in [
        "review-diff",
        "review-changes",
        "review-read-only",
        "review-change-src/a.rs",
    ] {
        assert!(visual.debug_bounds(shown).is_some(), "{shown}");
    }
    for write in [
        "review-stage-all",
        "review-unstage-all",
        "review-stage-src/a.rs",
        "review-stage-b.rs",
        "review-commit",
        "review-commit-message",
        "review-push",
        "review-pull",
        "review-discard",
        "review-create-pr",
        "review-git-init",
    ] {
        assert!(visual.debug_bounds(write).is_none(), "{write} is offered");
    }
    // Opening the file reads it there, for that session.
    requests(&mut commands);
    click(&mut visual, "review-open-file");
    let asked = requests(&mut commands);
    assert!(
        asked.iter().any(|r| matches!(
            r,
            ContextRequest::Workspace(WorkspaceRequest::FilePreview { session, target })
                if session == REMOTE && target.path == "hub:studio//studio/repo/src/a.rs"
        )),
        "{asked:?}"
    );
    // The same folder on this machine is another one.
    show(&workspace, &mut visual, linked("s1", true));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Changes, window, cx)
        })
    });
    assert!(requests(&mut commands).iter().any(|r| matches!(
        r,
        ContextRequest::Workspace(WorkspaceRequest::Changes { cwd }) if cwd == "/home/u/repo"
    )));
}

#[gpui::test]
fn a_linked_machines_files_open_read_only(cx: &mut TestAppContext) {
    const FILE: &str = "hub:studio//studio/repo/notes.txt";
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let mut view = linked(REMOTE, true);
    show(&workspace, &mut visual, view.clone());
    requests(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_selected_editor(window, cx))
    });
    visual.run_until_parked();
    assert_eq!(
        named_paths(&requests(&mut commands)),
        ["hub:studio//studio/repo"]
    );
    // A link in the chat is relative to the session's folder there.
    let target = workspace.update(&mut visual, |this, cx| {
        let link = wks_native::conversation::links::classify("/studio/repo", "notes.txt");
        this.open_link(REMOTE, link, cx);
        wks_native::conversation::links::FileTarget {
            path: FILE.into(),
            line: None,
            column: None,
            kind: wks_native::conversation::links::FileKind::Text,
        }
    });
    let preview = WorkspaceRequest::FilePreview {
        session: REMOTE.into(),
        target,
    };
    assert!(requests(&mut commands).iter().any(|r| matches!(r,
                ContextRequest::Workspace(WorkspaceRequest::FilePreview { session, target })
                    if session == REMOTE && target.path == FILE)));
    answer(
        &mut view,
        1,
        preview,
        Ok(serde_json::json!({"contents": "one\n", "size": 4})),
    );
    show(&workspace, &mut visual, view);
    assert!(visual.debug_bounds("file-viewer-text").is_some());
    assert!(
        visual.debug_bounds("file-viewer-save").is_none(),
        "no Save for a file on another machine"
    );
    let editor = visual.debug_bounds("file-viewer-text").unwrap();
    visual.simulate_click(editor.center(), gpui::Modifiers::default());
    visual.simulate_input("edited");
    visual.simulate_keystrokes("ctrl-s");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        let pane = this.showing_pane().expect("the file is shown");
        assert!(
            !pane.read(cx).dirty(),
            "typing changed a file that is only read"
        );
    });
    assert!(requests(&mut commands).is_empty());
    // Nor does a session here read a file by another machine's key.
    show(&workspace, &mut visual, linked("s1", true));
    requests(&mut commands);
    workspace.update(&mut visual, |this, cx| {
        let link = wks_native::conversation::links::tool_file("/home/u/repo", FILE, None);
        this.open_link("s1", link, cx);
        assert!(this.extras.notice.contains("another machine"));
    });
    assert!(requests(&mut commands).is_empty());
}

#[gpui::test]
fn the_peer_editor_lists_adds_and_removes_linked_machines(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(2400.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(settings::SettingsSection::Remote, cx);
            let mut next = linked("s1", true);
            next.put_request(RequestState {
                number: 1,
                request: TopologyRequest::PeerConfig.into(),
                loading: false,
                error: None,
                value: Arc::new(serde_json::json!({
                    "configDir": "/home/u/.config/workspacer",
                    "peers": [{"name": "studio", "url": "ws://studio:7895/bus",
                        "tokenFile": "studio.token", "dispatch": false,
                        "inlineToken": false, "linked": true, "connected": true}],
                    "others": ["paired"],
                })),
            });
            this.update_view(Arc::new(next), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(
        requests(&mut commands)
            .iter()
            .any(|r| matches!(r, ContextRequest::Topology(TopologyRequest::PeerConfig))),
        "opening Remote reads the peers"
    );
    assert!(visual.debug_bounds("linked-machines").is_some());
    assert!(visual.debug_bounds("peer-row-0").is_some());
    // Adding sends exactly what was typed, naming the token file only.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            for (input, value) in [
                (this.linked.name.clone(), "laptop"),
                (this.linked.url.clone(), "wss://laptop.example.ts.net"),
                (this.linked.token_file.clone(), "laptop.token"),
            ] {
                input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
        })
    });
    click(&mut visual, "peer-add");
    assert!(requests(&mut commands).iter().any(|r| matches!(
        r,
        ContextRequest::Topology(TopologyRequest::PeerAction(PeerAction::Add {
            name, url, token_file, dispatch: false
        })) if name == "laptop" && url == "wss://laptop.example.ts.net" && token_file == "laptop.token"
    )));
    // A refused Add keeps the form to correct; one the hub took empties it.
    let settle = |number: u64, error: Option<&str>| {
        let mut next = linked("s1", true);
        next.put_request(RequestState {
            number,
            request: TopologyRequest::PeerAction(PeerAction::Add {
                name: "laptop".into(),
                url: "wss://laptop.example.ts.net".into(),
                token_file: "laptop.token".into(),
                dispatch: false,
            })
            .into(),
            loading: false,
            error: error.map(str::to_owned),
            value: Arc::new(serde_json::json!({
                "configDir": "/home/u/.config/workspacer",
                "peers": [{"name": "laptop", "url": "wss://laptop.example.ts.net",
                    "tokenFile": "laptop.token", "dispatch": false,
                    "inlineToken": false, "linked": true, "connected": false}],
                "others": [],
            })),
        });
        next
    };
    let typed = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| workspace.read(cx).linked.name.read(cx).value().to_string())
    };
    show(&workspace, &mut visual, settle(2, Some("refused")));
    assert_eq!(typed(&mut visual), "laptop");
    show(&workspace, &mut visual, settle(3, None));
    assert_eq!(typed(&mut visual), "");
    // Remove asks once, then sends.
    click(&mut visual, "peer-remove-0");
    assert!(requests(&mut commands).is_empty());
    click(&mut visual, "peer-remove-0");
    assert!(requests(&mut commands).iter().any(|r| matches!(
        r,
        ContextRequest::Topology(TopologyRequest::PeerAction(PeerAction::Remove { name }))
            if name == "laptop"
    )));
}

/// `linked` with the studio's `s1` (or this machine's, `here`) marked as its
/// machine's Lookout, named Juno, waiting on an approval.
fn with_lookout(mut view: View, here: bool) -> View {
    let roster = Arc::make_mut(&mut view.sessions.roster);
    let row = roster
        .iter_mut()
        .find(|s| (s.id.as_str() == REMOTE) != here)
        .unwrap();
    row.lookout = true;
    row.label = "Juno".into();
    row.approval = Some(wks_native::wire::dto::session::approval(
        &serde_json::json!({"toolName": "Bash", "toolInput": {"command": "ls"}}),
    ));
    view
}

#[gpui::test]
fn a_linked_machines_lookout_is_read_only_with_a_notice(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(
        &workspace,
        &mut visual,
        with_lookout(linked(REMOTE, true), false),
    );
    assert!(
        visual.debug_bounds("chat-composer").is_none(),
        "no composer for a linked machine's Lookout"
    );
    assert!(visual.debug_bounds("read-only-notice").is_some());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.selected_session().and_then(Session::read_only_notice).as_deref(),
            Some(
                "Juno on studio is read-only here. Talk to it on that machine, or ask your assistant to tell it."
            )
        );
    });
    // Its approval card shows, but deciding it sends nothing; nor do
    // typing, Enter or Escape.
    assert!(visual.debug_bounds("approval-card").is_some());
    for selector in ["approve", "deny"] {
        if let Some(bounds) = visual.debug_bounds(selector) {
            visual.simulate_click(bounds.center(), gpui::Modifiers::default());
            visual.run_until_parked();
        }
    }
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("hello");
    visual.simulate_keystrokes("ctrl-enter escape");
    visual.run_until_parked();
    assert!(
        !effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Act { .. })),
        "a control reached a linked machine's Lookout"
    );
}

#[gpui::test]
fn a_local_lookout_and_a_linked_machines_other_session_keep_their_composer(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // This machine's own Lookout.
    show(
        &workspace,
        &mut visual,
        with_lookout(linked("s1", true), true),
    );
    assert!(visual.debug_bounds("chat-composer").is_some());
    assert!(visual.debug_bounds("read-only-notice").is_none());
    let _ = effects(&mut commands);
    click(&mut visual, "approve");
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Act { session, .. } if session.as_str() == "s1")),
        "this machine's Lookout takes the approval"
    );
    // A linked machine's ordinary session.
    show(&workspace, &mut visual, linked(REMOTE, true));
    assert!(visual.debug_bounds("chat-composer").is_some());
    assert!(visual.debug_bounds("read-only-notice").is_none());
}

/// A linked machine that restarted: its row says Paused, and a message
/// resumes the session there, never here.
#[gpui::test]
fn a_linked_machines_paused_session_is_resumed_on_that_machine(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = linked(REMOTE, true);
    // This machine's open set names another session by the same id.
    view.sessions
        .set_open(Some(wks_native::sessions::sets::OpenSet {
            version: 1,
            open: [("s1".into(), 1)].into(),
            ..Default::default()
        }));
    let there = &mut Arc::make_mut(&mut view.sessions.roster)[1];
    there.merge(&serde_json::json!({"sessionId":REMOTE,"provider":"claude","mode":"stopped"}));
    show(&workspace, &mut visual, view.clone());
    workspace.read_with(&visual, |this, _| {
        let there = &this.view.sessions.roster[1];
        assert_eq!(this.status_of(there, this.palette()).0, "Ended");
    });
    let there = &mut Arc::make_mut(&mut view.sessions.roster)[1];
    there.merge(&serde_json::json!({"sessionId":REMOTE,"mode":"stopped","paused":true}));
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        let there = &this.view.sessions.roster[1];
        assert_eq!(this.status_of(there, this.palette()).0, "Paused");
    });
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("carry on");
    visual.simulate_keystrokes("ctrl-enter");
    visual.run_until_parked();
    let request = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .expect("the message resumes it");
    let routed = fed::route(
        wks_native::kernel::methods::LAUNCH_SPAWN,
        request.params().unwrap(),
    )
    .unwrap();
    assert_eq!(routed.method, "hub:studio/launch.spawn");
    assert_eq!(routed.params["resumeSessionId"], "s1");
    assert_eq!(routed.params["cwd"], "/studio/repo");
    assert_eq!(routed.params["message"], "carry on");
}

/// A bus request may be an agent's: it starts no shell on another machine.
#[gpui::test]
fn a_bus_request_opens_no_terminal_on_a_linked_machine(cx: &mut TestAppContext) {
    use wks_native::shell::ui_requests::{Request, parse};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, linked(REMOTE, true));
    let asked = [
        (
            "command.open_pane",
            serde_json::json!({"paneType":"terminal"}),
        ),
        (
            "command.run_action",
            serde_json::json!({"action":"toggle-terminal"}),
        ),
        (
            "command.run_action",
            serde_json::json!({"action":"new-terminal"}),
        ),
    ];
    for (number, (topic, data)) in asked.into_iter().enumerate() {
        let (intent, payload) = parse(topic, &data).unwrap().unwrap();
        let mut view = linked(REMOTE, true);
        view.shell.ui_requests.push(Request {
            number: number as u64 + 1,
            intent,
            payload,
        });
        show(&workspace, &mut visual, view);
        workspace.read_with(&visual, |this, _| {
            assert!(!this.terminal.open, "{topic} {data}");
            assert!(this.extras.notice.contains("another machine"));
        });
        let sent = effects(&mut commands);
        assert!(!sent.iter().any(|c| matches!(c, Command::Terminal(_))));
    }
}

#[gpui::test]
fn a_linked_machines_terminal_opens_in_the_sessions_folder_there(cx: &mut TestAppContext) {
    use wks_native::sessions::terminal::Command as T;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, linked(REMOTE, true));
    reveal_title(&workspace, &mut visual);
    let button = visual.debug_bounds("open-terminal").expect("the button");
    visual.simulate_click(button.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    let opened = effects(&mut commands).into_iter().find_map(|c| match c {
        Command::Terminal(T::Open { agent, cwd, .. }) => Some((agent, cwd)),
        _ => None,
    });
    let folder = fed::place(REMOTE, "/studio/repo");
    assert_eq!(opened, Some((REMOTE.to_owned(), folder)));
    assert!(visual.debug_bounds("terminal-machine").is_some());
}

/// It says when its machine is gone, and when the shell shown is not the one
/// that was there.
#[gpui::test]
fn a_linked_machines_terminal_says_what_became_of_it(cx: &mut TestAppContext) {
    use wks_native::sessions::terminal::{Status, Terminal};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, linked(REMOTE, true));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.toggle_terminal(window, cx));
    });
    let _ = effects(&mut commands);
    let mut says = |status, error: Option<&str>, replaced| {
        let mut view = linked(REMOTE, status != Status::Away);
        let terminal = Terminal {
            agent: REMOTE.into(),
            shell: Some("hub:studio/t1".into()),
            status,
            error: error.map(str::to_owned),
            replaced,
            ..Default::default()
        };
        view.sessions.terminals.insert(REMOTE.into(), terminal);
        show(&workspace, &mut visual, view);
        refresh(&mut visual);
        let said = visual.debug_bounds("terminal-error").is_some();
        let restart = visual.debug_bounds("terminal-restart").unwrap().center();
        visual.simulate_click(restart, gpui::Modifiers::default());
        let sent = effects(&mut commands);
        let restarted = sent.iter().any(|c| {
            use wks_native::sessions::terminal::Command as T;
            matches!(c, Command::Terminal(T::Restart { .. }))
        });
        (said, restarted)
    };
    assert_eq!(says(Status::Live, None, false), (false, true));
    // A new one could not be started there now, and this one would be lost.
    let gone = says(Status::Away, Some("studio is not connected."), false);
    assert_eq!(gone, (true, false));
    assert_eq!(says(Status::Live, None, true), (true, true));
}

/// A narrow chat beside an open pane: the terminal's buttons stay in it.
#[gpui::test]
fn a_narrow_terminal_keeps_its_buttons(cx: &mut TestAppContext) {
    use wks_native::sessions::terminal::{Status, Terminal};
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1120.), px(780.)));
    let mut view = linked(REMOTE, true);
    let terminal = Terminal {
        agent: REMOTE.into(),
        cwd: "/studio/a/rather/long/way/down/to/the/repo".into(),
        shell: Some("hub:studio/t1".into()),
        status: Status::Live,
        ..Default::default()
    };
    view.sessions.terminals.insert(REMOTE.into(), terminal);
    show(&workspace, &mut visual, view);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.toggle_terminal(window, cx);
            this.toggle_browser(window, cx);
        });
    });
    visual.run_until_parked();
    refresh(&mut visual);
    let pane = visual.debug_bounds("browser-pane").expect("a side pane");
    let panel = visual.debug_bounds("terminal-panel").unwrap();
    let close = visual.debug_bounds("terminal-close").unwrap();
    assert!(panel.right() <= pane.left(), "{panel:?} {pane:?}");
    assert!(close.right() < panel.right(), "{close:?} {panel:?}");
}

/// A link that may not read files: the reason, and nothing that reads as if
/// the changes had been looked at.
#[gpui::test]
fn changes_that_could_not_be_read_are_not_called_none(cx: &mut TestAppContext) {
    const THERE: &str = "hub:studio//studio/repo";
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, linked(REMOTE, true));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Changes, window, cx)
        })
    });
    let asked = || WorkspaceRequest::Changes { cwd: THERE.into() };
    let mut says = |number, reply: Result<serde_json::Value, &str>| {
        let mut view = linked(REMOTE, true);
        answer(&mut view, number, asked(), reply);
        show(&workspace, &mut visual, view);
        workspace.read_with(&visual, |this, _| {
            (this.changed_label(), this.no_changes_text())
        })
    };
    let refused = says(1, Err("studio does not let this hub read its files."));
    assert_eq!(
        refused,
        ("Changed".to_owned(), "The changes could not be read.")
    );
    let none = serde_json::json!({"root": THERE, "branch": "main", "files": []});
    let read = says(2, Ok(none));
    assert_eq!(read, ("Changed (0)".to_owned(), "No uncommitted changes."));
    // That there were none does not outlive the access.
    let refused = says(3, Err("studio does not let this hub read its files."));
    assert_eq!(refused.0, "Changed");
    assert_eq!(refused.1, "The changes could not be read.");
}

/// A read that fails takes back only that there were no changes: the branch
/// and what can be done with it stay.
#[gpui::test]
fn a_failed_read_leaves_the_branch_as_it_was(cx: &mut TestAppContext) {
    const HERE: &str = "/home/u/repo";
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, linked("s1", true));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Changes, window, cx)
        })
    });
    let ahead = serde_json::json!({
        "root": HERE, "branch": "topic", "upstream": "origin/topic", "ahead": 2, "files": [],
    });
    for (number, reply, label) in [
        (1, Ok(ahead), "Changed (0)"),
        (2, Err("timed out"), "Changed"),
    ] {
        let mut view = linked("s1", true);
        let asked = WorkspaceRequest::Changes { cwd: HERE.into() };
        answer(&mut view, number, asked, reply);
        visual.update(|window, _| window.clear_debug_bounds());
        show(&workspace, &mut visual, view);
        refresh(&mut visual);
        if number == 1 {
            // A clean folder opens on what its branch changes.
            click(&mut visual, "review-mode-changed");
            refresh(&mut visual);
        }
        workspace.read_with(&visual, |this, _| assert_eq!(this.changed_label(), label));
        assert!(visual.debug_bounds("review-push").is_some(), "{label}");
    }
}

/// Without leave to send work there, a message cannot resume its session.
#[gpui::test]
fn the_composer_does_not_promise_a_resume_the_link_refuses(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut hint = |no_work, paused| {
        let mut view = linked(REMOTE, true);
        let session = &mut Arc::make_mut(&mut view.sessions.roster)[1];
        session.mode = Some("stopped".into());
        session.status.paused = paused;
        session.provider = Provider::Claude;
        view.topology.peers.links.get_mut("studio").unwrap().no_work = no_work;
        show(&workspace, &mut visual, view);
        workspace.read_with(&visual, |this, _| this.composer_idle_label(None, true))
    };
    for paused in [true, false] {
        assert_eq!(hint(false, paused), "Ready · sending resumes this session");
        assert_eq!(
            hint(true, paused),
            "Stopped · resume it on studio: this hub may not send work there"
        );
    }
}

/// A stopped session of a linked machine is handed to a new agent there,
/// unless this hub may not send it work.
#[gpui::test]
fn a_stopped_session_there_continues_there_with_another_agent(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    let mut view = linked(REMOTE, true);
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[1];
    session.mode = Some("stopped".into());
    session.provider = Provider::Copilot;
    show(&workspace, &mut visual, view.clone());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.open_feature(Screen::Handoff, window, cx);
            assert_eq!(this.screen, Screen::Handoff);
            assert_eq!(this.handoff_title(), "Continue with Claude");
        })
    });
    visual.run_until_parked();
    effects(&mut commands);
    let at = bounds_of(&mut visual, "handoff-continue").center();
    visual.simulate_click(at, gpui::Modifiers::default());
    visual.run_until_parked();
    let request = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Handoff(request) => Some(request),
            _ => None,
        })
        .expect("the handoff is asked for");
    assert_eq!(request.source, REMOTE);
    let params = request.successor.params().unwrap();
    let spawn = fed::route(wks_native::kernel::methods::LAUNCH_SPAWN, params).unwrap();
    assert_eq!(spawn.method, "hub:studio/launch.spawn");
    assert_eq!(spawn.params["cwd"], "/studio/repo");

    let link = view.topology.peers.links.get_mut("studio").unwrap();
    link.no_work = true;
    show(&workspace, &mut visual, view);
    visual.debug_bounds("handoff-unavailable").unwrap();
}

/// Both machines have the repository at the same path: neither's status,
/// files or pull requests pass for the other's.
#[gpui::test]
fn the_same_path_on_two_machines_is_two_folders(cx: &mut TestAppContext) {
    const PATH: &str = "/home/u/repo";
    const THERE: &str = "hub:studio//home/u/repo";
    let both = |selected: &str| {
        let mut view = linked(selected, true);
        Arc::make_mut(&mut view.sessions.roster)[1].cwd = PATH.into();
        view
    };
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, both(REMOTE));
    // What was found in the folder here is not said of the one there, and a
    // new session does not start in it.
    let mut found = both(REMOTE);
    answer(
        &mut found,
        9,
        WorkspaceRequest::PrDetect { cwd: PATH.into() },
        Ok(serde_json::json!({"provider": "github", "repo": "acme/shop"})),
    );
    show(&workspace, &mut visual, found.clone());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.reference_url(12), None);
        assert_eq!(this.selected_project(), None);
        let known = this.known_projects();
        assert_eq!((known.len(), known[0].sessions), (1, 1));
    });
    found.sessions.selected = Some("s1".into());
    show(&workspace, &mut visual, found);
    workspace.read_with(&visual, |this, _| {
        assert!(this.reference_url(12).is_some());
        assert_eq!(this.selected_project().as_deref(), Some(PATH));
    });
    // Its folder filters the list to that machine, and starts nothing here.
    workspace.update(&mut visual, |this, _| {
        this.project_filter = Some(this.view.sessions.roster[1].folder());
        assert_eq!(this.filter_folder(), None);
        let groups = this.project_groups();
        assert!(this.filter_holds(&groups, 1) && !this.filter_holds(&groups, 0));
        this.project_filter = Some(PATH.into());
        assert_eq!(this.filter_folder().as_deref(), Some(PATH));
        assert!(this.filter_holds(&groups, 0) && !this.filter_holds(&groups, 1));
        this.project_filter = None;
    });
    show(&workspace, &mut visual, both(REMOTE));
    requests(&mut commands);
    let changes = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_feature(Screen::Changes, window, cx)
            })
        })
    };
    changes(&mut visual);
    visual.run_until_parked();
    let status = |cwd: &str, file: &str| {
        let answer = serde_json::json!({"root": cwd, "branch": "main",
            "files": [{"path": file, "staged": " ", "unstaged": "M"}]});
        (WorkspaceRequest::Changes { cwd: cwd.into() }, answer)
    };
    let mut view = both(REMOTE);
    let (request, value) = status(THERE, "there.rs");
    answer(&mut view, 1, request, Ok(value));
    let branch = WorkspaceRequest::BranchChanges {
        cwd: THERE.into(),
        base: None,
    };
    let value = serde_json::json!({"root": THERE, "branch": "main", "files": []});
    answer(&mut view, 2, branch, Ok(value));
    show(&workspace, &mut visual, view.clone());
    refresh(&mut visual);
    assert!(visual.debug_bounds("review-change-there.rs").is_some());
    // The answer about the folder there is still held when the session here
    // is chosen, and says nothing about the folder here.
    view.sessions.selected = Some("s1".into());
    show(&workspace, &mut visual, view.clone());
    requests(&mut commands);
    changes(&mut visual);
    visual.run_until_parked();
    assert!(requests(&mut commands).iter().any(|r| matches!(
        r,
        ContextRequest::Workspace(WorkspaceRequest::Changes { cwd }) if cwd == PATH
    )));
    let (request, value) = status(PATH, "here.rs");
    answer(&mut view, 3, request, Ok(value));
    let branch = WorkspaceRequest::BranchChanges {
        cwd: PATH.into(),
        base: None,
    };
    let value = serde_json::json!({"root": PATH, "branch": "main", "files": []});
    answer(&mut view, 4, branch, Ok(value));
    show(&workspace, &mut visual, view);
    visual.update(|window, _| window.clear_debug_bounds());
    refresh(&mut visual);
    assert!(visual.debug_bounds("review-change-here.rs").is_some());
    assert!(visual.debug_bounds("review-change-there.rs").is_none());
}

/// A viewer in its own window stays when another session is chosen: the tree
/// it then shows is that session's, and so are the files opened from it.
#[gpui::test]
fn a_tree_of_this_machine_beside_a_linked_machines_file_opens_files_here(cx: &mut TestAppContext) {
    use wks_native::conversation::links::classify;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let mut view = linked(REMOTE, true);
    show(&workspace, &mut visual, view.clone());
    workspace.update(&mut visual, |this, cx| {
        this.open_link(REMOTE, classify("/studio/repo", "notes.txt"), cx)
    });
    let preview = requests(&mut commands)
        .into_iter()
        .find_map(|r| match r {
            ContextRequest::Workspace(asked @ WorkspaceRequest::FilePreview { .. }) => Some(asked),
            _ => None,
        })
        .unwrap();
    let text = serde_json::json!({"contents": "one\n", "size": 4});
    answer(&mut view, 1, preview, Ok(text));
    show(&workspace, &mut visual, view.clone());
    refresh(&mut visual);
    click(&mut visual, "file-viewer-popout");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert!(this.viewer_popout().is_some()));
    view.sessions.selected = Some("s1".into());
    show(&workspace, &mut visual, view);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_selected_editor(window, cx))
    });
    visual.run_until_parked();
    requests(&mut commands);
    let (handle, pane) = workspace.read_with(&visual, |this, _| this.viewer_popout().unwrap());
    let mut open = |path: &str| {
        let target = wks_native::conversation::links::FileTarget {
            path: path.into(),
            line: None,
            column: None,
            kind: wks_native::conversation::links::FileKind::Text,
        };
        handle
            .update(&mut visual, |_, _, cx| {
                pane.update(cx, |pane, cx| pane.open_from_tree(target, cx))
            })
            .unwrap();
        visual.run_until_parked();
        requests(&mut commands)
            .into_iter()
            .find_map(|r| match r {
                ContextRequest::Workspace(WorkspaceRequest::FilePreview { session, target }) => {
                    Some((session, target.path))
                }
                _ => None,
            })
            .expect("the file is asked for")
    };
    assert_eq!(
        open("/home/u/repo/main.rs"),
        ("s1".to_owned(), "/home/u/repo/main.rs".to_owned())
    );
    // The file shown before is still its own session's.
    assert_eq!(
        open("hub:studio//studio/repo/b.rs"),
        (REMOTE.to_owned(), "hub:studio//studio/repo/b.rs".to_owned())
    );
}

/// Its agent's browser is watched there. What stays on that machine (the answer
/// for a site, its recordings, ending it) is not offered here.
#[gpui::test]
fn a_linked_machines_browser_is_shown_and_answered_there(cx: &mut TestAppContext) {
    use wks_native::browser::{Browser, Command as B, SiteAsk};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let mut view = linked(REMOTE, true);
    // No Chromium here says nothing about the one there.
    view.browser.available = Some(false);
    show(&workspace, &mut visual, view.clone());
    reveal_title(&workspace, &mut visual);
    click(&mut visual, "open-browser");
    refresh(&mut visual);
    let watched = effects(&mut commands)
        .into_iter()
        .any(|c| matches!(c, Command::Browser(B::Watch { session, .. }) if session == REMOTE));
    assert!(watched);
    assert!(visual.debug_bounds("browser-empty").is_some());
    let mut state = Browser {
        session: REMOTE.into(),
        open: true,
        ..Default::default()
    };
    state.asks.push(SiteAsk {
        id: "a1".into(),
        site: "example.com".into(),
        url: "https://example.com/".into(),
        ..Default::default()
    });
    view.browser.browsers.insert(REMOTE.into(), Arc::new(state));
    show(&workspace, &mut visual, view);
    visual.update(|window, _| window.clear_debug_bounds());
    refresh(&mut visual);
    for shown in ["browser-machine", "browser-ask", "browser-ask-there"] {
        assert!(visual.debug_bounds(shown).is_some(), "{shown}");
    }
    for answer in ["browser-ask-once", "browser-ask-always", "browser-ask-deny"] {
        assert!(visual.debug_bounds(answer).is_none(), "{answer}");
    }
    effects(&mut commands);
    click(&mut visual, "browser-menu");
    refresh(&mut visual);
    for there in ["browser-end", "browser-recordings"] {
        click(&mut visual, there);
        let sent = effects(&mut commands);
        assert!(
            !sent.iter().any(|c| matches!(c, Command::Browser(_))),
            "{there}"
        );
    }
}

/// The other way round: the tree is there, the file beside it here.
#[gpui::test]
fn a_linked_machines_tree_beside_a_file_here_still_opens_its_files(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    let mut view = linked(REMOTE, true);
    show(&workspace, &mut visual, view.clone());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_selected_editor(window, cx))
    });
    visual.run_until_parked();
    refresh(&mut visual);
    click(&mut visual, "file-viewer-popout");
    visual.run_until_parked();
    let file = |path: &str| wks_native::conversation::links::FileTarget {
        path: path.into(),
        line: None,
        column: None,
        kind: wks_native::conversation::links::FileKind::Text,
    };
    let preview = WorkspaceRequest::FilePreview {
        session: "s1".into(),
        target: file("/home/u/repo/a.rs"),
    };
    let text = serde_json::json!({"contents": "one\n", "size": 4});
    view.sessions.selected = Some("s1".into());
    answer(&mut view, 1, preview, Ok(text));
    show(&workspace, &mut visual, view);
    requests(&mut commands);
    let (handle, pane) = workspace.read_with(&visual, |this, _| this.viewer_popout().unwrap());
    handle
        .update(&mut visual, |_, _, cx| {
            pane.update(cx, |pane, cx| {
                assert_eq!(pane.explorer_root(), "hub:studio//studio/repo");
                pane.open_from_tree(file("hub:studio//studio/repo/b.rs"), cx)
            })
        })
        .unwrap();
    visual.run_until_parked();
    assert!(requests(&mut commands).iter().any(|r| matches!(
        r,
        ContextRequest::Workspace(WorkspaceRequest::FilePreview { session, .. })
            if session == REMOTE
    )));
}

/// Review opened by path is of this machine, whatever session is chosen.
#[gpui::test]
fn a_file_here_is_never_read_on_the_chosen_sessions_machine(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, linked(REMOTE, true));
    requests(&mut commands);
    let refused = workspace.update(&mut visual, |this, cx| {
        let target = wks_native::conversation::links::FileTarget {
            path: "/home/u/repo/main.rs".into(),
            line: None,
            column: None,
            kind: wks_native::conversation::links::FileKind::Text,
        };
        this.request_preview(REMOTE, target, cx)
    });
    assert!(refused.unwrap_err().contains("another machine"));
    assert!(requests(&mut commands).is_empty());
    // Review of a folder here still opens its files, for no session.
    workspace.update(&mut visual, |this, cx| {
        this.review_open_file("/home/u/repo/main.rs", None, cx)
    });
    assert!(requests(&mut commands).iter().any(|r| matches!(
        r,
        ContextRequest::Workspace(WorkspaceRequest::FilePreview { session, target })
            if session.is_empty() && target.path == "/home/u/repo/main.rs"
    )));
}
