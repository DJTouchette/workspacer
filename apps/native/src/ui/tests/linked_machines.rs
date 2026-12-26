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
    for selector in [
        "open-changes",
        "open-editor",
        "open-terminal",
        "attach-file",
    ] {
        if let Some(bounds) = visual.debug_bounds(selector) {
            visual.simulate_click(bounds.center(), gpui::Modifiers::default());
            visual.run_until_parked();
        }
        let sent = effects(&mut commands);
        assert!(
            !sent.iter().any(|c| matches!(
                c,
                Command::Request(_) | Command::Terminal(_) | Command::Act { .. }
            )),
            "{selector} did something for a session on another machine"
        );
    }
    // Shortcuts and features refuse with a reason.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.toggle_terminal(window, cx);
            assert!(!this.terminal.open);
            this.open_selected_editor(window, cx);
            this.open_feature(Screen::Changes, window, cx);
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
