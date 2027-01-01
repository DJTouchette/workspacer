//! What a linked machine's chat does in the sidebar and its own page, with
//! the machine there and with it away.
use super::*;
use wks_native::topology::federation::Link;

const REMOTE: &str = "hub:studio/s1";

/// This machine's `s1` and the studio's, the studio linked or not.
fn linked(selected: &str, reachable: bool, there: serde_json::Value) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    view.sessions.selected = Some(selected.into());
    let mut remote = Session {
        id: REMOTE.into(),
        label: "There".into(),
        cwd: "/studio/repo".into(),
        mode: Some("input".into()),
        ..Default::default()
    };
    remote.merge(&there);
    view.sessions.roster = Arc::new(vec![
        Session {
            id: "s1".into(),
            label: "Here".into(),
            cwd: "/home/u/repo".into(),
            mode: Some("input".into()),
            ..Default::default()
        },
        remote,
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
    repaint(visual);
}

/// Bounds outlive what they named: forget them, so an absence is one.
fn repaint(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
}

fn asks() -> serde_json::Value {
    serde_json::json!({
        "sessionId": REMOTE, "provider": "claude", "mode": "approval",
        "pendingRequestId": "r1",
        "pendingApproval": {"toolName": "Bash", "toolInput": {"command": "ls"}},
    })
}

/// A chat that cannot be answered until its machine is back is no stop on
/// the way to those that can.
#[gpui::test]
fn ctrl_j_passes_over_a_machine_that_is_away(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    for (reachable, goes) in [(false, false), (true, true)] {
        show(&workspace, &mut visual, linked("s1", reachable, asks()));
        effects(&mut commands);
        visual.simulate_keystrokes("ctrl-j");
        repaint(&mut visual);
        let went = effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == REMOTE));
        assert_eq!(went, goes, "reachable: {reachable}");
    }
}

/// That machine's hub takes a message from here as a linked hub's, which
/// brings back no session it paused: Continue resumes it by name.
#[gpui::test]
fn a_cut_off_turn_on_another_machine_goes_on_there(cx: &mut TestAppContext) {
    use wks_native::topology::federation as fed;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let cut_off = |mode: &str, paused: bool| {
        serde_json::json!({
            "sessionId": REMOTE, "provider": "claude", "mode": mode, "paused": paused,
            "lastTurn": {"outcome": "interrupted", "at": 5},
        })
    };
    let press = |visual: &mut VisualTestContext,
                 commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        effects(commands);
        let selector = ["sidebar-continue-0", "sidebar-continue-1"]
            .into_iter()
            .find_map(|s| visual.debug_bounds(s))
            .expect("its row offers Continue");
        visual.simulate_click(selector.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        effects(commands)
    };
    // Still up: the message goes on with it.
    show(
        &workspace,
        &mut visual,
        linked("s1", true, cut_off("input", false)),
    );
    assert!(press(&mut visual, &mut commands).iter().any(
        |c| matches!(c, Command::Act { session, action: Action::Continue } if session == REMOTE)
    ));
    show(
        &workspace,
        &mut visual,
        linked("s1", true, cut_off("stopped", true)),
    );
    let request = press(&mut visual, &mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .expect("it is resumed");
    let routed = fed::route(
        wks_native::kernel::methods::LAUNCH_SPAWN,
        request.params().unwrap(),
    )
    .unwrap();
    assert_eq!(routed.method, "hub:studio/launch.spawn");
    assert_eq!(routed.params["resumeSessionId"], "s1");
    assert_eq!(routed.params["message"], "continue");
}

/// Nothing reaches a machine that is away: its open chat says so, sends
/// nothing, and keeps what was written for when it is back.
#[gpui::test]
fn an_open_chat_on_a_machine_that_is_away_takes_nothing(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let acts = |commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        effects(commands)
            .into_iter()
            .filter(|c| matches!(c, Command::Act { .. } | Command::Create(_)))
            .count()
    };
    for reachable in [false, true] {
        show(&workspace, &mut visual, linked(REMOTE, reachable, asks()));
        effects(&mut commands);
        visual.simulate_keystrokes("ctrl-l");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.composer
                    .update(cx, |input, cx| input.set_value("carry on", window, cx));
                let away = this.away_notice();
                assert_eq!(
                    away.as_deref(),
                    (!reachable).then_some("studio can't be reached now")
                );
                // The card's buttons and the composer's both come here.
                this.act(Action::Approve(true, None), cx);
            })
        });
        assert_eq!(acts(&mut commands), usize::from(reachable));
        if !reachable {
            visual.simulate_keystrokes("ctrl-enter");
            visual.run_until_parked();
            assert_eq!(acts(&mut commands), 0);
            workspace.read_with(&visual, |this, cx| {
                assert_eq!(this.composer.read(cx).value().as_ref(), "carry on");
                assert!(this.extras.notice.contains("still here"));
            });
        }
    }
}

/// A question card of a machine that is away: an option cannot be picked
/// into reading "Answered".
#[gpui::test]
fn a_question_on_a_machine_that_is_away_cannot_be_answered(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let question = serde_json::json!({
        "sessionId": REMOTE, "provider": "claude", "mode": "question",
        "pendingQuestions": [{"question": "Which one?", "options": [
            {"label": "First"}, {"label": "Second"}]}],
    });
    for reachable in [false, true] {
        show(
            &workspace,
            &mut visual,
            linked(REMOTE, reachable, question.clone()),
        );
        effects(&mut commands);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.pick_option(0, 0, false, window, cx);
                assert_eq!(this.answers_ready(cx), reachable);
                this.submit_answers(cx);
            })
        });
        let sent = effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Act { .. }));
        assert_eq!(sent, reachable);
    }
}

/// An agent queued on another machine that starts at once opens there, as a
/// direct launch does; one that had to wait leaves the Hosts page be.
#[gpui::test]
fn a_queued_agent_that_starts_at_once_opens_its_chat(cx: &mut TestAppContext) {
    use wks_native::requests::TopologyRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    for (number, left) in [(2, false), (3, true)] {
        show(
            &workspace,
            &mut visual,
            linked(
                "s1",
                true,
                serde_json::json!({"sessionId": "hub:studio/other"}),
            ),
        );
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.show_new_session(window, cx);
                this.extras.queue_sent = true;
            })
        });
        request_state(
            &workspace,
            &mut visual,
            ContextRequest::Topology(TopologyRequest::QueueSubmit(
                serde_json::json!({"host": "studio"}),
            )),
            number,
            serde_json::json!({"host": "studio",
                "item": {"id": "q_1", "state": "queued", "kind": "spawn"}}),
        );
        workspace.read_with(&visual, |this, _| assert_eq!(this.screen, Screen::Hosts));
        if left {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| this.open_feature(Screen::Jobs, window, cx))
            });
        }
        effects(&mut commands);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                view.topology.hosts_live.apply(
                    "queue.changed",
                    Some("studio"),
                    &serde_json::json!({"item": {"id": "q_1", "state": "running",
                        "kind": "spawn", "sessionId": "s1"}}),
                );
                let there = &mut Arc::make_mut(&mut view.sessions.roster)[1];
                there.id = REMOTE.into();
                this.update_view(Arc::new(view), window, cx)
            })
        });
        let opened = effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == REMOTE));
        assert_eq!(opened, !left);
        workspace.read_with(&visual, |this, _| {
            let shown = if left {
                Screen::Jobs
            } else {
                Screen::Conversation
            };
            assert_eq!(this.screen, shown);
        });
    }
}

/// In a split, the chat beside resumes itself: the window resuming it would
/// open it there, which ends the split.
#[gpui::test]
fn continue_on_a_row_leaves_its_split_together(cx: &mut TestAppContext) {
    let mut f = super::split::Fixture::new(cx, 1700., None);
    let view = || {
        let there = serde_json::json!({
            "sessionId": REMOTE, "provider": "claude", "mode": "stopped", "paused": true,
            "lastTurn": {"outcome": "interrupted", "at": 5},
        });
        linked("s1", true, there)
    };
    let window = f.window.clone();
    f.show_view(&window, view());
    f.open(REMOTE);
    f.show_view(&window, view());
    let beside = f.chat(REMOTE);
    f.selects();
    let row = ["sidebar-continue-0", "sidebar-continue-1"]
        .into_iter()
        .find(|s| f.drawn(s))
        .expect("its row offers Continue");
    click(&mut f.visual, row);
    let resuming = |f: &super::split::Fixture, chat: &Entity<Workspace>| {
        chat.read_with(&f.visual, |this, _| this.resuming.clone())
    };
    assert_eq!(resuming(&f, &beside).as_deref(), Some(REMOTE));
    assert_eq!(resuming(&f, &window), None);
    assert_eq!(f.split().unwrap().chats, ["s1", REMOTE]);
}

/// Its finish may not be on screen: the machine cannot be read.
#[gpui::test]
fn a_chat_that_cannot_be_reached_is_not_marked_read(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, _| window.activate_window());
    for (reachable, read) in [(false, false), (true, true)] {
        let mut view = linked(REMOTE, reachable, serde_json::json!({"sessionId": REMOTE}));
        view.sessions
            .set_unseen(super::finished_turns::unseen(1, &[REMOTE]));
        effects(&mut commands);
        show(&workspace, &mut visual, view);
        let marked = effects(&mut commands).iter().any(|c| {
            matches!(c, Command::Request(wks_native::requests::ContextRequest::Sessions(
                wks_native::requests::SessionsRequest::MarkSeen { session },
            )) if session == REMOTE)
        });
        assert_eq!(marked, read, "reachable: {reachable}");
    }
}

/// What a machine's kept rows said is from an earlier run: what it lists at
/// last is no news.
#[gpui::test]
fn a_machine_that_answers_first_raises_no_alert(cx: &mut TestAppContext) {
    features::POSTED_ALERTS.take();
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    for (kept, alerts) in [(true, 0), (false, 1)] {
        let working = serde_json::json!({"sessionId": REMOTE, "mode": "responding"});
        let mut before = linked("s1", !kept, working);
        if kept {
            before.sessions.kept_hosts.insert("studio".into());
        }
        show(&workspace, &mut visual, before);
        features::POSTED_ALERTS.take();
        let done = serde_json::json!({"sessionId": REMOTE, "mode": "input"});
        show(&workspace, &mut visual, linked("s1", true, done));
        assert_eq!(features::POSTED_ALERTS.take().len(), alerts, "kept: {kept}");
    }
}
