//! Answering whoever waits: the jump to the next waiting session, the keys
//! that answer a card, desktop alerts, and the question before a close ends
//! a terminal's command.
use super::*;
use crate::ui::shell::features;
use serde_json::json;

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

/// `state(open)` with a permission request on `asking`.
fn asking(open: &str, asking: &str, tool: &str, input: serde_json::Value) -> View {
    let mut view = state(open);
    let session = Arc::make_mut(&mut view.sessions.roster)
        .iter_mut()
        .find(|s| s.id == asking)
        .unwrap();
    session.provider = "claude".into();
    session.approval = Some(wks_native::wire::dto::session::approval(
        &json!({"toolName": tool, "toolInput": input}),
    ));
    session.pending_request_id = Some("r1".into());
    view
}

fn normal(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.focus(&workspace.read(cx).focus));
    repaint(visual);
}

fn decided(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<bool> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Act {
                action: Action::Approve(yes, card),
                ..
            } => {
                assert_eq!(card.as_ref().map(|c| c.as_str()), Some("r1"));
                Some(yes)
            }
            _ => None,
        })
        .collect()
}

fn past_the_guard() {
    std::thread::sleep(crate::ui::conversation::decisions::KEY_GUARD);
}

#[gpui::test]
fn ctrl_j_opens_the_next_waiting_session_from_the_composer_too(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    show(&workspace, &mut visual, state("a"));
    effects(&mut commands);
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.focus_editor(window, cx)));
    visual.simulate_keystrokes("ctrl-j");
    repaint(&mut visual);
    assert!(effects(&mut commands).is_empty());
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.notice.contains("needs you"))
    });
    show(
        &workspace,
        &mut visual,
        asking("a", "b", "Bash", json!({"command":"ls"})),
    );
    effects(&mut commands);
    visual.simulate_keystrokes("ctrl-j");
    repaint(&mut visual);
    let jumped = effects(&mut commands);
    assert!(
        jumped
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == "b"))
    );
    // The palette offers it unasked while someone waits.
    visual.simulate_keystrokes("ctrl-k");
    repaint(&mut visual);
    assert!(
        visual
            .debug_bounds("omni-item-action-next-waiting")
            .is_some()
    );
}

/// Ctrl+J with `view` shown: the session it opened, if any.
fn jump(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    view: View,
) -> Option<String> {
    show(workspace, visual, view);
    effects(commands);
    visual.simulate_keystrokes("ctrl-j");
    repaint(visual);
    effects(commands).into_iter().find_map(|c| match c {
        Command::Select(id) => Some(id.to_string()),
        _ => None,
    })
}

#[gpui::test]
fn ctrl_j_goes_to_a_failure_and_an_unread_finish_as_needs_you_lists_them(cx: &mut TestAppContext) {
    use wks_native::kernel::turn::{TurnEnd, TurnOutcome};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let ended = |outcome| {
        let mut view = state("a");
        Arc::make_mut(&mut view.sessions.roster)[1].last_turn = Some(TurnEnd {
            outcome,
            reason: None,
            reply: None,
            at: 1_000,
        });
        view
    };
    for (outcome, goes) in [
        (TurnOutcome::Failed, true),
        (TurnOutcome::SignIn, true),
        (TurnOutcome::Interrupted, true),
        (TurnOutcome::Limit, false),
        (TurnOutcome::Stopped, false),
        (TurnOutcome::Finished, false),
    ] {
        let went = jump(&workspace, &mut visual, &mut commands, ended(outcome));
        assert_eq!(went.as_deref(), goes.then_some("b"), "{outcome:?}");
    }
    let unread = || {
        let mut view = ended(TurnOutcome::Finished);
        view.sessions
            .set_unseen(super::finished_turns::unseen(1, &["b"]));
        view
    };
    let went = jump(&workspace, &mut visual, &mut commands, unread());
    assert_eq!(went.as_deref(), Some("b"));
    // Set aside, it is not in Needs you: not even while Later is open.
    let mut later = unread();
    later.sessions.set_triage(Some(
        wks_native::wire::dto::session_sets::triage_set(
            &json!({"version":1,"later":{"b":{"until":null,"at":2_000}}}),
        )
        .unwrap(),
    ));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.sidebar_view = wks_native::shell::navigation::SidebarView::Triage;
            this.triage
                .open
                .insert(wks_native::shell::navigation::SessionSection::Later);
            cx.notify()
        })
    });
    let went = jump(&workspace, &mut visual, &mut commands, later);
    assert_eq!(went, None);
}

#[gpui::test]
fn y_and_x_answer_the_card_only_while_it_shows_and_nothing_is_typed(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    // No card: the letters do nothing.
    show(&workspace, &mut visual, state("a"));
    normal(&workspace, &mut visual);
    effects(&mut commands);
    visual.simulate_keystrokes("y x");
    assert_eq!(decided(&mut commands), [] as [bool; 0]);
    // A card this moment on screen was not what the key was meant for.
    let ask = || asking("a", "a", "Bash", json!({"command":"ls"}));
    show(&workspace, &mut visual, ask());
    assert!(visual.debug_bounds("decision-keys").is_some());
    visual.simulate_keystrokes("y");
    assert_eq!(decided(&mut commands), [] as [bool; 0]);
    past_the_guard();
    // In the composer they are letters.
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.focus_editor(window, cx)));
    repaint(&mut visual);
    assert!(visual.debug_bounds("decision-keys").is_none());
    visual.simulate_input("yx");
    visual.simulate_keystrokes("y x");
    assert_eq!(decided(&mut commands), [] as [bool; 0]);
    normal(&workspace, &mut visual);
    visual.simulate_keystrokes("y");
    assert_eq!(decided(&mut commands), [true]);
    visual.simulate_keystrokes("x");
    assert_eq!(decided(&mut commands), [false]);
    // They do not depend on Vim navigation.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.vim_navigation = false;
            cx.notify()
        })
    });
    repaint(&mut visual);
    visual.simulate_keystrokes("y");
    assert_eq!(decided(&mut commands), [true]);
    // Another screen covers the card.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Settings, window, cx)
        })
    });
    normal(&workspace, &mut visual);
    visual.simulate_keystrokes("y");
    assert_eq!(decided(&mut commands), [] as [bool; 0]);
}

#[gpui::test]
fn x_on_a_plan_asks_what_to_change_instead_of_denying_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let plan = asking("a", "a", "ExitPlanMode", json!({"plan":"# Do it"}));
    show(&workspace, &mut visual, plan);
    normal(&workspace, &mut visual);
    effects(&mut commands);
    past_the_guard();
    visual.simulate_keystrokes("x");
    assert_eq!(decided(&mut commands), [] as [bool; 0]);
    workspace.read_with(&visual, |this, _| assert!(this.extras.deny_open));
}

#[gpui::test]
fn an_alert_says_what_is_wanted_and_goes_once_it_is_answered(cx: &mut TestAppContext) {
    features::POSTED_ALERTS.take();
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, state("a"));
    show(
        &workspace,
        &mut visual,
        asking("a", "b", "Bash", json!({"command":"npm test"})),
    );
    let posted = features::POSTED_ALERTS.take();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].0, "Approval needed");
    assert!(posted[0].1.ends_with("\nBash: npm test"), "{posted:?}");
    let open = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| this.extras.open_alerts.len())
    };
    assert_eq!(open(&visual), 1);
    // Offline nothing is known to be answered.
    let mut offline = asking("a", "b", "Bash", json!({"command":"npm test"}));
    offline.shell.connected = false;
    show(&workspace, &mut visual, offline);
    show(
        &workspace,
        &mut visual,
        asking("a", "b", "Bash", json!({"command":"npm test"})),
    );
    assert_eq!(open(&visual), 1);
    show(&workspace, &mut visual, state("a"));
    assert_eq!(open(&visual), 0);
}

#[gpui::test]
fn a_child_that_finishes_posts_no_alert(cx: &mut TestAppContext) {
    features::POSTED_ALERTS.take();
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let turn = |mode: &str| {
        let mut view = state("a");
        let roster = Arc::make_mut(&mut view.sessions.roster);
        let child = roster.iter_mut().find(|s| s.id == "b").unwrap();
        child.parent_session_id = "a".into();
        child.mode = Some(mode.into());
        view
    };
    show(&workspace, &mut visual, turn("responding"));
    show(&workspace, &mut visual, turn("input"));
    assert_eq!(features::POSTED_ALERTS.take(), []);
}

#[gpui::test]
fn ctrl_k_finds_a_setting_and_a_command(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    show(&workspace, &mut visual, state("a"));
    normal(&workspace, &mut visual);
    visual.simulate_keystrokes("ctrl-k");
    visual.simulate_input("code font");
    repaint(&mut visual);
    assert!(visual.debug_bounds("omni-item-setting-code-font").is_some());
    visual.simulate_keystrokes("enter");
    repaint(&mut visual);
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.screen, Screen::Settings);
        assert_eq!(this.settings_search.read(cx).value().as_ref(), "Code font");
    });
    let scale = workspace.read_with(&visual, |this, _| this.settings.interface_scale);
    visual.simulate_keystrokes("ctrl-k");
    visual.simulate_input("larger interface");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.settings.interface_scale > scale)
    });
}

#[gpui::test]
fn settings_that_did_not_load_are_said_until_dismissed(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.report_settings_problem(Some("Some saved settings could not be read".into()), cx);
            // Going elsewhere and back clears a page's own notices, not this.
            this.open_feature(Screen::Recent, window, cx);
            this.show_screen(Screen::Conversation, window, cx);
        })
    });
    show(&workspace, &mut visual, state("a"));
    let dismiss = bounds_of(&mut visual, "dismiss-settings-notice");
    visual.simulate_click(dismiss.center(), gpui::Modifiers::default());
    repaint(&mut visual);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.dismissed_notices.len(), 1)
    });
}

#[gpui::test]
fn closing_asks_before_it_ends_a_terminals_command(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let close = |visual: &mut VisualTestContext| {
        let closes = visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.confirm_window_close(window, cx))
        });
        repaint(visual);
        closes
    };
    assert!(close(&mut visual), "nothing runs");
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.extras.closing.running = Box::new(|| vec!["npm".into()])
        })
    });
    assert!(!close(&mut visual));
    assert!(visual.debug_bounds("closing-jobs").is_some());
    visual.simulate_keystrokes("escape");
    repaint(&mut visual);
    assert!(visual.debug_bounds("closing-jobs").is_none());
    assert!(!close(&mut visual), "asked again");
    click(&mut visual, "closing-close");
    visual.run_until_parked();
    assert!(visual.cx.windows().is_empty(), "the window closed");
}

#[gpui::test]
fn closing_names_the_agents_it_would_stop(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let close = |visual: &mut VisualTestContext| {
        let closes = visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.confirm_window_close(window, cx))
        });
        repaint(visual);
        closes
    };
    let stops = |visual: &mut VisualTestContext, stops: Option<bool>| {
        visual.update(|_, cx| {
            workspace.update(cx, |this, _| {
                this.extras.closing.stops_agents = Box::new(move || stops)
            })
        });
    };
    let mut view = asking("a", "b", "Bash", json!({"command":"ls"}));
    Arc::make_mut(&mut view.sessions.roster)[0].mode = Some("responding".into());
    show(&workspace, &mut visual, view);
    // Another process runs them: they go on.
    assert!(close(&mut visual));
    stops(&mut visual, Some(false));
    assert!(!close(&mut visual));
    workspace.read_with(&visual, |this, _| {
        let asked = this.extras.closing.asking.as_ref().unwrap();
        assert_eq!(asked.working, ["Alpha"]);
        assert_eq!(asked.waiting, ["Beta"]);
    });
    assert!(visual.debug_bounds("closing-detach").is_none(), "cannot be");
    click(&mut visual, "closing-keep");
    repaint(&mut visual);
    assert!(visual.debug_bounds("closing-jobs").is_none());
    stops(&mut visual, Some(true));
    assert!(!close(&mut visual));
    assert!(visual.debug_bounds("closing-detach").is_some());
    click(&mut visual, "closing-close");
    visual.run_until_parked();
    assert!(visual.cx.windows().is_empty(), "the window closed");
}

#[gpui::test]
fn a_fork_from_a_message_brings_it_along_and_a_refused_one_says_so(cx: &mut TestAppContext) {
    use wks_native::requests::LaunchRequest;
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].provider = "claude".into();
    let items: Vec<Item> = serde_json::from_value(json!([
        {"kind":"user_message","text":"Refactor it","uuid":"u-1"},
        {"kind":"assistant_text","text":"Done."}]))
    .unwrap();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    show(&workspace, &mut visual, view);
    let fork = |visual: &mut VisualTestContext| {
        click(visual, "fork-from-here");
        repaint(visual);
        click(visual, "fork-confirm");
        repaint(visual);
    };
    let request = || {
        ContextRequest::Launch(LaunchRequest::Fork {
            session: "a".into(),
            at: Some("u-1".into()),
            label: None,
        })
    };
    fork(&mut visual);
    let mut refused = workspace.read_with(&visual, |this, _| (*this.view).clone());
    refused.put_request(wks_native::requests::RequestState {
        request: request(),
        number: 5,
        loading: false,
        error: Some("no such message".into()),
        value: Arc::new(serde_json::Value::Null),
    });
    show(&workspace, &mut visual, refused);
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.extras.notice.starts_with("Could not fork: "),
            "{}",
            this.extras.notice
        );
        assert!(this.unsent().drafts.is_empty());
    });
    fork(&mut visual);
    request_state(
        &workspace,
        &mut visual,
        request(),
        6,
        json!({"sessionId":"b"}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.unsent().drafts.get("b").map(String::as_str),
            Some("Refactor it")
        )
    });
}
