//! Connection states: loading, pauses and a lost hub.
use super::*;

#[gpui::test]
fn loading_and_empty_states_follow_the_real_request_state(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("state-connection").is_some());
    assert!(visual.debug_bounds("welcome-new").is_none());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new({
                    let mut view = View::default();
                    view.shell.connected = true;
                    view.sessions.loading = true;
                    view
                }),
                window,
                cx,
            );
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("state-sessions-loading").is_some());
    assert!(visual.debug_bounds("state-no-sessions").is_none());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(
                Arc::new({
                    let mut view = View::default();
                    view.shell.connected = true;
                    view
                }),
                window,
                cx,
            );
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("state-no-sessions").is_some());
    assert!(visual.debug_bounds("welcome-setup").is_some());
    assert!(commands.try_effect().is_err());
}

#[gpui::test]
fn connection_pause_banner_requires_a_click_and_keeps_scrollback(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut next = state("a");
    next.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 1,
        first_seq: 1,
        items: vec![Item {
            kind: "assistant_text".into(),
            text: "Saved conversation".into(),
            ..Default::default()
        }],
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(next.clone()), window, cx)
        })
    });
    next.shell.connected = false;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(next.clone()), window, cx)
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.connection_copy().label, "Reconnecting…");
        assert!(this.connection_copy().animated);
    });
    assert!(visual.debug_bounds("last-transcript-row").is_some());
    assert!(visual.debug_bounds("wake-workspace").is_none());
    next.shell.power_paused = true;
    next.shell.can_resume_power_pause = true;
    next.shell.power_pause_generation = 42;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(next), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("Offline draft", window, cx));
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("last-transcript-row").is_some());
    assert!(visual.debug_bounds("connection-banner").is_some());
    workspace.read_with(&visual, |this, _| assert!(!this.connection_copy().animated));
    assert!(commands.try_effect().is_err());
    let wake = visual.debug_bounds("wake-workspace").unwrap();
    visual.simulate_click(wake.center(), gpui::Modifiers::default());
    assert!(matches!(
        commands.try_effect().unwrap(),
        Command::ResumePowerPause(42)
    ));
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_str(), "Offline draft")
    });
    assert!(commands.try_effect().is_err());
}

#[gpui::test]
fn power_pause_waits_for_an_explicit_connection_control(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = state("a");
            next.shell.connected = false;
            next.shell.power_paused = true;
            next.shell.power_pause_generation = 42;
            next.shell.can_resume_power_pause = true;
            next.shell.notice = "Server requested a reconnect pause.".into();
            this.update_view(Arc::new(next), window, cx);
            assert!(this.view.shell.power_paused);
        })
    });
    assert!(commands.try_effect().is_err());
    visual.simulate_keystrokes("ctrl-r");
    assert!(matches!(
        commands.try_effect().unwrap(),
        Command::ResumePowerPause(42)
    ));
    assert!(commands.try_effect().is_err());
}

// GPUI never clears `debug_bounds` between frames (vendor/gpui Frame::
// clear), so an element that disappeared still reports its old bounds.
// Absence is asserted on the state that decides it, presence on bounds.
#[gpui::test]
fn sidebar_footer_omits_a_healthy_connection_and_flags_a_lost_one(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            assert_eq!(this.footer_connection_label(), None);
            let mut next = state("a");
            next.shell.connected = false;
            this.update_view(Arc::new(next), window, cx);
            assert!(this.footer_connection_label().is_some());
            this.demo = true;
            assert_eq!(this.footer_connection_label(), Some("Demo"));
            this.demo = false;
        })
    });
    visual.run_until_parked();
    let status = visual.debug_bounds("sidebar-connection-status").unwrap();
    let sidebar = visual.debug_bounds("session-sidebar").unwrap();
    assert!(sidebar.contains(&status.center()));
}

/// The local backend stopped on an error before it was ever ready: the
/// window says it couldn't start and shows the backend's own reason (with
/// its way forward), not a generic "unavailable", and an action refused
/// afterwards ("Client busy or stopped") never replaces that reason.
#[gpui::test]
fn a_local_backend_that_failed_to_start_shows_its_reason(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    let reason = "STATE LOSS: remote-token is missing but this configuration directory contains existing state (/data/config holds tokens.json). Restore remote-token from a backup and start again, or start over with a new identity with WORKSPACER_ALLOW_NEW_TOKEN=1";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.extras.local_paths = true;
            let mut view = View::default();
            view.shell.notice = format!("Backend failed: {reason}");
            this.update_view(Arc::new(view), window, cx);
            this.local_notice = "Client busy or stopped; action was not queued".into();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("state-connection").is_some());
    assert!(visual.debug_bounds("backend-failure").is_some());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.backend_failure(), Some(reason));
        let copy = this.connection_copy();
        assert_eq!(copy.title, "Workspace couldn’t start");
        assert_eq!(copy.label, "Couldn’t start");
        assert!(!copy.animated);
        // Said once: the pane spells the reason out, the capsule names the
        // state.
        let notice = this.title_notice();
        assert_eq!(notice, "Workspace couldn’t start");
        assert!(!notice.contains("Client busy"), "{notice}");
    });
    // With a conversation still on screen (no empty state to say it), the
    // capsule carries the reason.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = View::default();
            view.shell.notice = format!("Backend failed: {reason}");
            view.conversation.transcript.rows.push_back(Arc::new(
                wks_native::conversation::transcript::Row {
                    role: "Assistant".into(),
                    text: "Done.".into(),
                    ..Default::default()
                },
            ));
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        let notice = this.title_notice();
        assert!(notice.contains(reason), "{notice}");
    });
    // An empty conversation whose pane shows something else first (a
    // requested session being opened) has no connection state to spell the
    // reason out: the capsule carries it, so it is never dropped.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = View::default();
            view.shell.notice = format!("Backend failed: {reason}");
            this.update_view(Arc::new(view), window, cx);
            this.requested_session = Some("asked".into());
            this.local_notice = "Opening requested session asked".into();
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("state-requested-session-loading")
            .is_some()
    );
    workspace.read_with(&visual, |this, _| {
        assert!(!this.shows_connection_state());
        let notice = this.title_notice();
        assert!(notice.contains(reason), "{notice}");
    });
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.requested_session = None;
            this.local_notice.clear();
        })
    });
    // Any other lost local backend keeps the generic copy and no reason.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = View::default();
            view.shell.notice = "Rust hub stopped unexpectedly".into();
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.backend_failure(), None);
        assert_eq!(this.connection_copy().title, "Workspace unavailable");
    });
}

/// Started with no address and no hub here: the window says so and offers to
/// start one, until something answers.
#[gpui::test]
fn a_window_with_no_hub_offers_to_start_one_here(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let started = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = started.clone();
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            assert_eq!(this.connection_copy().title, "Connecting to your workspace");
            this.configure_start_local(
                address,
                std::rc::Rc::new(move |_: &mut App| {
                    count.set(count.get() + 1);
                    anyhow::bail!("no display")
                }),
                cx,
            );
        })
    });
    visual.run_until_parked();
    let button = visual.debug_bounds("start-local").expect("the offer");
    visual.simulate_click(button.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(started.get(), 1);
    assert!(visual.debug_bounds("start-local-failed").is_some());
    // A hub that starts meanwhile is connected to as before.
    let _hub = std::net::TcpListener::bind(address).unwrap();
    visual
        .background_executor
        .advance_clock(std::time::Duration::from_secs(3));
    visual.run_until_parked();
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("start-local").is_none());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.connection_copy().title, "Connecting to your workspace");
    });
}
