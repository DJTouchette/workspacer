//! The Lookout row: the Triage view's fixed row above Pinned (a dot on the
//! collapsed rail), fed by `lookout.status` and `lookout.changed`; a click
//! opens the Lookout's Session or starts one.
use super::*;
use wks_native::{
    requests::SessionsRequest,
    sessions::lookout::LookoutState,
    shell::navigation::{SessionSection, SidebarView},
};

pub(super) fn status(
    value: serde_json::Value,
) -> Option<wks_native::sessions::lookout::LookoutStatus> {
    wks_native::wire::dto::lookout::status(&value)
}

/// a and b, plus the Lookout's own Session (marked on its row).
fn roster_with_lookout() -> View {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "look".into(),
        label: "Juno".into(),
        mode: Some("input".into()),
        lookout: true,
        ..Default::default()
    });
    view
}

fn live(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    view: View,
    sidebar: SidebarView,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.settings.sidebar_view = sidebar;
            this.update_view(Arc::new(view), window, cx);
        })
    });
    redraw(visual);
}

/// Draw a fresh frame. (`debug_bounds` keeps what earlier frames drew, so
/// absence after a change is read from the workspace instead.)
fn redraw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn listed_ids(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Vec<String> {
    workspace.read_with(visual, |this, cx| {
        this.visible_sessions(cx)
            .into_iter()
            .map(|ix| this.view.sessions.roster[ix].id.to_string())
            .collect()
    })
}

fn summary(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Option<String> {
    workspace.read_with(visual, |this, cx| this.lookout_summary(cx))
}

fn lookout_requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<SessionsRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Sessions(
                r @ (SessionsRequest::OpenLookout { .. } | SessionsRequest::CloseLookout),
            )) => Some(r),
            _ => None,
        })
        .collect()
}

fn selections(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<String> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Select(id) => Some(id.to_string()),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn the_row_shows_only_in_the_triage_view(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert!(visual.debug_bounds("sidebar-lookout").is_some());
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Nothing needs you")
    );
    // It sits above the session list (and so above Pinned).
    let row = visual.debug_bounds("sidebar-lookout").unwrap();
    let first = visual.debug_bounds("sidebar-session-0").unwrap();
    assert!(row.bottom() <= first.top(), "{row:?} {first:?}");

    // The Status view is unchanged: no row, and the Lookout's Session is
    // listed like any other.
    live(&workspace, &mut visual, view, SidebarView::Status);
    workspace.read_with(&visual, |this, cx| assert!(!this.lookout_shown(cx)));
    assert_eq!(summary(&workspace, &visual), None);
    assert_eq!(listed_ids(&workspace, &visual), ["a", "b", "look"]);
}

#[gpui::test]
fn each_state_has_its_line_and_dot(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    for (value, line, state) in [
        (
            serde_json::json!({"state": "off"}),
            "Off — click to start",
            LookoutState::Off,
        ),
        (
            serde_json::json!({"sessionId": "look", "state": "idle"}),
            "Nothing needs you",
            LookoutState::Idle,
        ),
        (
            serde_json::json!({"sessionId": "look", "state": "noticing", "unread": 4}),
            "Nothing needs you",
            LookoutState::Noticing,
        ),
        (
            serde_json::json!({"sessionId": "look", "state": "needsYou", "unread": 4,
                "counts": {"needsYou": 2, "working": 1}}),
            "2 need you",
            LookoutState::NeedsYou,
        ),
    ] {
        let mut view = roster_with_lookout();
        view.sessions.set_lookout(status(value));
        live(&workspace, &mut visual, view, SidebarView::Triage);
        assert_eq!(summary(&workspace, &visual).as_deref(), Some(line));
        let dot: &'static str =
            Box::leak(format!("sidebar-lookout-dot-{state:?}").into_boxed_str());
        assert!(visual.debug_bounds(dot).is_some(), "{dot}");
        assert!(visual.debug_bounds("sidebar-lookout-summary").is_some());
    }
}

#[gpui::test]
fn a_hub_without_the_lookout_shows_no_row(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    // An older hub refused `lookout.status`: the read leaves no status.
    view.put_request(RequestState {
        number: 3,
        request: SessionsRequest::Lookout.into(),
        loading: false,
        value: Arc::new(serde_json::Value::Null),
        error: Some("Unknown method: lookout.status".into()),
    });
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert!(visual.debug_bounds("sidebar-lookout").is_none());
    assert_eq!(summary(&workspace, &visual), None);
    assert_eq!(listed_ids(&workspace, &visual), ["a", "b"]);
    // Collapsed to the rail, no dot either.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.sidebar_collapsed = true;
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sidebar-lookout-rail").is_none());
}

#[gpui::test]
fn the_lookouts_own_session_is_not_listed_twice_in_the_triage_view(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    // Pinned, even: the row above stands for it.
    view.sessions.set_triage(Some(
        wks_native::wire::dto::session_sets::triage_set(&serde_json::json!({
            "version": 1, "pinned": {"look": {"order": 0, "at": 1}, "b": {"order": 1, "at": 1}},
        }))
        .unwrap(),
    ));
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(listed_ids(&workspace, &visual), ["b", "a"]);
    workspace.read_with(&visual, |this, cx| {
        let sections: Vec<_> = this
            .listed_sections(cx)
            .into_iter()
            .map(|s| (s.section, s.count))
            .collect();
        assert_eq!(
            sections,
            [(SessionSection::Pinned, 1), (SessionSection::Idle, 1)]
        );
    });
    // A row the status names, without the row's own mark, is hidden too.
    let roster = Arc::make_mut(&mut view.sessions.roster);
    roster.last_mut().unwrap().lookout = false;
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert_eq!(listed_ids(&workspace, &visual), ["b", "a"]);
}

#[gpui::test]
fn clicking_a_running_lookout_opens_its_session(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "noticing", "unread": 1}),
    ));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let _ = effects(&mut commands);
    click(&mut visual, "sidebar-lookout");
    assert_eq!(selections(&mut commands), ["look"]);
}

#[gpui::test]
fn clicking_an_off_lookout_starts_it_and_opens_the_returned_session(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.sessions
        .set_lookout(status(serde_json::json!({"state": "off"})));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    click(&mut visual, "sidebar-lookout");
    let sent = lookout_requests(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [SessionsRequest::OpenLookout {
                provider: None,
                model: None,
                fresh: false
            }]
        ),
        "{sent:?}"
    );

    // On its way: the row says so, and a second click sends nothing.
    let open = |number, loading, value: serde_json::Value| RequestState {
        number,
        request: SessionsRequest::OpenLookout {
            provider: None,
            model: None,
            fresh: false,
        }
        .into(),
        loading,
        value: Arc::new(value),
        error: None,
    };
    view.put_request(open(5, true, serde_json::Value::Null));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(summary(&workspace, &visual).as_deref(), Some("Starting…"));
    click(&mut visual, "sidebar-lookout");
    assert!(lookout_requests(&mut commands).is_empty());

    // The hub answers before its row is listed: still starting, nothing
    // opened yet.
    view.put_request(open(
        5,
        false,
        serde_json::json!({"sessionId": "look", "started": true}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(summary(&workspace, &visual).as_deref(), Some("Starting…"));
    assert!(selections(&mut commands).is_empty());

    // Its row and status arrive: it opens, once.
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "look".into(),
        lookout: true,
        mode: Some("input".into()),
        ..Default::default()
    });
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(selections(&mut commands), ["look"]);
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Nothing needs you")
    );
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert!(selections(&mut commands).is_empty());
}

#[gpui::test]
fn a_failed_start_is_said_in_the_notice(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.sessions
        .set_lookout(status(serde_json::json!({"state": "off"})));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    view.put_request(RequestState {
        number: 2,
        request: SessionsRequest::OpenLookout {
            provider: None,
            model: None,
            fresh: false,
        }
        .into(),
        loading: false,
        value: Arc::new(serde_json::Value::Null),
        error: Some("no provider can run the assistant".into()),
    });
    live(&workspace, &mut visual, view, SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Could not start Juno: no provider can run the assistant"
        );
    });
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Off — click to start")
    );
}

#[gpui::test]
fn a_changed_event_updates_the_row(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Nothing needs you")
    );
    // `lookout.changed` carries the whole status, as the controller adopts it.
    assert!(view.sessions.adopt_lookout_document(&serde_json::json!({
        "sessionId": "look", "state": "noticing", "unread": 7,
        "counts": {"needsYou": 0, "working": 2},
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Nothing needs you")
    );
    assert!(
        visual
            .debug_bounds("sidebar-lookout-dot-Noticing")
            .is_some()
    );
    // The same status again changes nothing.
    assert!(!view.sessions.adopt_lookout_document(&serde_json::json!({
        "sessionId": "look", "state": "noticing", "unread": 7,
        "counts": {"needsYou": 0, "working": 2},
    })));
}

#[gpui::test]
fn the_collapsed_rail_shows_the_lookout_dot_with_its_line(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "needsYou", "counts": {"needsYou": 1}}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.sidebar_collapsed = true;
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sidebar-lookout-rail").is_some());
    // The rail lists the other sessions, not the Lookout's own.
    assert!(visual.debug_bounds("sidebar-session-1").is_some());
    assert!(visual.debug_bounds("sidebar-session-2").is_none());
    let _ = effects(&mut commands);
    click(&mut visual, "sidebar-lookout-rail");
    assert_eq!(selections(&mut commands), ["look"]);
    // Not in the Status view.
    live(&workspace, &mut visual, view, SidebarView::Status);
    workspace.read_with(&visual, |this, cx| assert!(!this.lookout_shown(cx)));
}

#[gpui::test]
fn the_rows_menu_closes_a_recorded_lookout(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let right_click = |visual: &mut VisualTestContext| {
        let bounds = visual.debug_bounds("sidebar-lookout").unwrap();
        for down in [true, false] {
            if down {
                visual.simulate_mouse_down(
                    bounds.center(),
                    gpui::MouseButton::Right,
                    gpui::Modifiers::default(),
                );
            } else {
                visual.simulate_mouse_up(
                    bounds.center(),
                    gpui::MouseButton::Right,
                    gpui::Modifiers::default(),
                );
            }
        }
        visual.run_until_parked();
    };
    // Off, with nothing recorded: no menu to offer.
    let mut view = state("a");
    view.sessions
        .set_lookout(status(serde_json::json!({"state": "off"})));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    right_click(&mut visual);
    workspace.read_with(&visual, |this, _| assert!(this.lookout.menu.is_none()));
    redraw(&mut visual);
    assert!(visual.debug_bounds("lookout-menu").is_none());

    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let _ = effects(&mut commands);
    right_click(&mut visual);
    assert!(visual.debug_bounds("lookout-menu").is_some());
    click(&mut visual, "lookout-menu-close");
    workspace.read_with(&visual, |this, _| assert!(this.lookout.menu.is_none()));
    let sent = lookout_requests(&mut commands);
    assert!(
        matches!(sent.as_slice(), [SessionsRequest::CloseLookout]),
        "{sent:?}"
    );
}

fn notice(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, _| this.extras.notice.clone())
}

fn open_reply(number: u64, value: serde_json::Value) -> RequestState {
    RequestState {
        number,
        request: SessionsRequest::OpenLookout {
            provider: None,
            model: None,
            fresh: false,
        }
        .into(),
        loading: false,
        value: Arc::new(value),
        error: None,
    }
}

/// An off Lookout on a and b, the row clicked (and its `lookout.open` sent),
/// then the hub's answer naming `look`, before its row is listed.
fn start_and_answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) -> View {
    let mut view = state("a");
    view.sessions
        .set_lookout(status(serde_json::json!({"state": "off"})));
    live(workspace, visual, view.clone(), SidebarView::Triage);
    let _ = effects(commands);
    click(visual, "sidebar-lookout");
    assert_eq!(lookout_requests(commands).len(), 1);
    view.put_request(open_reply(
        5,
        serde_json::json!({"sessionId": "look", "started": true}),
    ));
    live(workspace, visual, view.clone(), SidebarView::Triage);
    assert_eq!(summary(workspace, visual).as_deref(), Some("Starting…"));
    view
}

fn with_live_lookout(mut view: View) -> View {
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "look".into(),
        lookout: true,
        mode: Some("input".into()),
        ..Default::default()
    });
    view
}

#[gpui::test]
fn a_linked_machines_lookout_and_old_lookouts_stay_listed(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let peer = wks_native::topology::federation::qualify("laptop", "look");
    let mut view = roster_with_lookout();
    let roster = Arc::make_mut(&mut view.sessions.roster);
    // The linked machine's own Lookout, and one closed here earlier: both
    // keep the hub's mark.
    roster.push(Session {
        id: peer.clone(),
        label: "Their Lookout".into(),
        mode: Some("input".into()),
        lookout: true,
        ..Default::default()
    });
    roster.push(Session {
        id: "old-look".into(),
        label: "Old Lookout".into(),
        mode: Some("stopped".into()),
        lookout: true,
        ..Default::default()
    });
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let mut listed = listed_ids(&workspace, &visual);
    listed.sort();
    assert_eq!(listed, ["a", "b", "hub:laptop/look", "old-look"]);

    // Closed: its own Session is an ordinary row again.
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "off"}),
    ));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let mut listed = listed_ids(&workspace, &visual);
    listed.sort();
    assert_eq!(listed, ["a", "b", "hub:laptop/look", "look", "old-look"]);
}

#[gpui::test]
fn clicking_a_recorded_lookout_whose_session_ended_asks_the_hub_to_open_it(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    Arc::make_mut(&mut view.sessions.roster)
        .last_mut()
        .unwrap()
        .mode = Some("stopped".into());
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    click(&mut visual, "sidebar-lookout");
    let sent = effects(&mut commands);
    assert!(
        sent.iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Sessions(
                SessionsRequest::OpenLookout { .. }
            ))
        )),
        "lookout.open is sent"
    );
    assert!(
        !sent.iter().any(|c| matches!(c, Command::Select(_))),
        "the ended Session is not selected"
    );
    // The hub resumes it (not started): it opens once its row is live.
    view.put_request(open_reply(
        4,
        serde_json::json!({"sessionId": "look", "started": false}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert!(selections(&mut commands).is_empty());
    Arc::make_mut(&mut view.sessions.roster)
        .last_mut()
        .unwrap()
        .mode = Some("input".into());
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert_eq!(selections(&mut commands), ["look"]);
}

/// The hub answers for an idle-paused one without starting it: its next
/// message does, so there is no process to wait for.
#[gpui::test]
fn a_lookout_paused_by_the_idle_shutdown_opens_as_it_is(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    Arc::make_mut(&mut view.sessions.roster)
        .last_mut()
        .unwrap()
        .mode = Some("stopped".into());
    view.sessions
        .set_open(Some(super::kept_sessions::open_set(&["look"], &[])));
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    click(&mut visual, "sidebar-lookout");
    assert_eq!(lookout_requests(&mut commands).len(), 1);
    view.put_request(open_reply(
        4,
        serde_json::json!({"sessionId": "look", "started": false}),
    ));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert_eq!(selections(&mut commands), ["look"]);
}

#[gpui::test]
fn the_lookouts_own_question_needs_your_answer_and_next_attention_reaches_it(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    Arc::make_mut(&mut view.sessions.roster)
        .last_mut()
        .unwrap()
        .approval = Some(wks_native::wire::dto::session::approval(
        &serde_json::json!({"toolName": "Bash"}),
    ));
    // The fleet has unread events; the Lookout's own approval outranks them.
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "noticing", "unread": 3}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Needs your answer")
    );
    assert!(
        visual
            .debug_bounds("sidebar-lookout-dot-NeedsYou")
            .is_some()
    );
    // Still behind its row, not listed.
    assert_eq!(listed_ids(&workspace, &visual).len(), 2);
    let _ = effects(&mut commands);

    // "Next needing attention" reaches it from a.
    let (intent, payload) = wks_native::shell::ui_requests::parse(
        wks_native::kernel::events::COMMAND_RUN_ACTION,
        &serde_json::json!({"action": "next-attention"}),
    )
    .unwrap()
    .unwrap();
    view.shell
        .ui_requests
        .push(wks_native::shell::ui_requests::Request {
            number: 1,
            intent,
            payload,
        });
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert_eq!(selections(&mut commands), ["look"]);
    workspace.read_with(&visual, |this, _| {
        assert!(this.ui_bus.notice.is_empty(), "{}", this.ui_bus.notice)
    });
}

#[gpui::test]
fn the_row_shows_its_own_sessions_work_and_an_unseen_reply(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    Arc::make_mut(&mut view.sessions.roster)
        .last_mut()
        .unwrap()
        .mode = Some("responding".into());
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert!(visual.debug_bounds("sidebar-lookout-working").is_some());
    assert!(visual.debug_bounds("sidebar-lookout-unseen").is_none());

    // Its turn ended and nobody opened it (the user is on a).
    Arc::make_mut(&mut view.sessions.roster)
        .last_mut()
        .unwrap()
        .mode = Some("input".into());
    view.sessions.set_unseen(Some(
        wks_native::wire::dto::session_sets::unseen_set(
            &serde_json::json!({"version": 1, "unseen": {"look": 1000}}),
        )
        .unwrap(),
    ));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert!(visual.debug_bounds("sidebar-lookout-unseen").is_some());
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.lookout_session()
                .is_some_and(|s| !this.shows_working(s))
        )
    });
}

#[gpui::test]
fn a_start_is_given_up_after_its_timeout(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let _view = start_and_answer(&workspace, &mut visual, &mut commands);
    // The start's timeout is a minute.
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(61));
    redraw(&mut visual);
    assert_eq!(notice(&workspace, &visual), "Juno did not start");
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Off — click to start")
    );
}

#[gpui::test]
fn a_start_is_given_up_when_another_lookout_is_recorded(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = start_and_answer(&workspace, &mut visual, &mut commands);
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "other", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Nothing needs you")
    );
    // Its row arriving later opens nothing.
    live(
        &workspace,
        &mut visual,
        with_live_lookout(view),
        SidebarView::Triage,
    );
    assert!(selections(&mut commands).is_empty());
}

#[gpui::test]
fn a_start_is_given_up_when_it_goes_off_again(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = start_and_answer(&workspace, &mut visual, &mut commands);
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(summary(&workspace, &visual).as_deref(), Some("Starting…"));
    view.sessions
        .set_lookout(status(serde_json::json!({"state": "off"})));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Off — click to start")
    );
}

#[gpui::test]
fn a_start_is_not_awaited_on_the_next_connection(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = start_and_answer(&workspace, &mut visual, &mut commands);
    // Reconnected (without this window seeing the disconnect).
    view.shell.connection += 1;
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Off — click to start")
    );
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(
        &workspace,
        &mut visual,
        with_live_lookout(view),
        SidebarView::Triage,
    );
    assert!(selections(&mut commands).is_empty());
}

#[gpui::test]
fn a_slow_start_does_not_take_the_user_away_from_where_they_went(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = start_and_answer(&workspace, &mut visual, &mut commands);
    // The user opened b while it started.
    view.sessions.selected = Some("b".into());
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(
        &workspace,
        &mut visual,
        with_live_lookout(view),
        SidebarView::Triage,
    );
    assert!(selections(&mut commands).is_empty());
    assert_eq!(
        summary(&workspace, &visual).as_deref(),
        Some("Nothing needs you")
    );
}

#[gpui::test]
fn the_row_is_the_first_keyboard_stop_of_the_triage_list(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let first = listed_ids(&workspace, &visual)[0].clone();
    view.sessions.selected = Some(first.as_str().into());
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    let step = |visual: &mut VisualTestContext, by: isize| {
        visual.update(|_, cx| workspace.update(cx, |this, cx| this.move_selection(by, cx)));
        visual.run_until_parked();
    };
    // ↑ from the first row reaches the Lookout.
    step(&mut visual, -1);
    assert_eq!(selections(&mut commands), ["look"]);
    // ↓ from the Lookout reaches the first row.
    view.sessions.selected = Some("look".into());
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    step(&mut visual, 1);
    assert_eq!(selections(&mut commands), std::slice::from_ref(&first));
    // Home goes to it; End to the last row.
    view.sessions.selected = Some(first.as_str().into());
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.edge(false, cx)));
    visual.run_until_parked();
    assert_eq!(selections(&mut commands), ["look"]);
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.edge(true, cx)));
    visual.run_until_parked();
    let last = listed_ids(&workspace, &visual).last().unwrap().clone();
    assert_eq!(selections(&mut commands), [last]);
    // The Status view has no such stop.
    live(&workspace, &mut visual, view, SidebarView::Status);
    let _ = effects(&mut commands);
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.edge(false, cx)));
    visual.run_until_parked();
    assert_eq!(selections(&mut commands), ["a"]);
}

#[gpui::test]
fn the_keyboard_skips_an_off_lookout_instead_of_starting_one(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions
        .set_lookout(status(serde_json::json!({"state": "off"})));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let listed = listed_ids(&workspace, &visual);
    view.sessions.selected = Some(listed[0].as_str().into());
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let _ = effects(&mut commands);
    // ↑ from the first row wraps to the last row; Home stays on the list.
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.move_selection(-1, cx)));
    visual.run_until_parked();
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.edge(false, cx)));
    visual.run_until_parked();
    let sent = effects(&mut commands);
    assert!(
        !sent.iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Sessions(
                SessionsRequest::OpenLookout { .. }
            ))
        )),
        "a key press must not start the Lookout"
    );
    let selected: Vec<String> = sent
        .into_iter()
        .filter_map(|c| match c {
            Command::Select(id) => Some(id.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        selected,
        [listed.last().unwrap().clone(), listed[0].clone()]
    );
}

#[gpui::test]
fn a_search_shows_the_row_only_when_it_matches_and_filters_hide_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let search = |visual: &mut VisualTestContext, text: &'static str| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.search
                    .update(cx, |input, cx| input.set_value(text, window, cx))
            })
        });
        redraw(visual);
    };
    let shown =
        |visual: &VisualTestContext| workspace.read_with(visual, |this, cx| this.lookout_shown(cx));
    search(&mut visual, "LOOK");
    assert!(shown(&visual));
    search(&mut visual, "alp");
    assert!(!shown(&visual));
    assert_eq!(summary(&workspace, &visual), None);
    assert_eq!(listed_ids(&workspace, &visual), ["a"]);
    search(&mut visual, "");
    assert!(shown(&visual));
    // A project filter hides it.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.project_filter = Some("/work".into());
            cx.notify();
        })
    });
    assert!(!shown(&visual));
}

#[gpui::test]
fn a_failed_close_is_said_in_the_notice_and_a_hidden_row_drops_its_menu(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    view.put_request(RequestState {
        number: 2,
        request: SessionsRequest::CloseLookout.into(),
        loading: false,
        value: Arc::new(serde_json::Value::Null),
        error: Some("the hub is busy".into()),
    });
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(
        notice(&workspace, &visual),
        "Could not close Juno: the hub is busy"
    );

    // An open menu goes with its row.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.open_lookout_menu(gpui::point(px(10.), px(10.)), cx)
        })
    });
    workspace.read_with(&visual, |this, _| assert!(this.lookout.menu.is_some()));
    live(&workspace, &mut visual, view, SidebarView::Status);
    workspace.read_with(&visual, |this, _| assert!(this.lookout.menu.is_none()));
}

#[gpui::test]
fn a_custom_name_is_what_the_row_rail_menu_and_notices_say(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(serde_json::json!({
        "sessionId": "look", "state": "noticing", "unread": 3, "name": "Iris",
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert!(visual.debug_bounds("sidebar-lookout-name").is_some());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.assistant_name(), "Iris");
        assert_eq!(
            this.lookout_rail_tip("Nothing needs you"),
            "Iris · Nothing needs you"
        );
        assert_eq!(this.lookout_close_label(), "Close Iris");
    });
    view.put_request(RequestState {
        number: 2,
        request: SessionsRequest::CloseLookout.into(),
        loading: false,
        value: Arc::new(serde_json::Value::Null),
        error: Some("the hub is busy".into()),
    });
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(
        notice(&workspace, &visual),
        "Could not close Iris: the hub is busy"
    );
    // A rename on the hub arrives as `lookout.changed` and renames it all.
    assert!(view.sessions.adopt_lookout_document(&serde_json::json!({
        "sessionId": "look", "state": "noticing", "unread": 3, "name": "Ada",
    })));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.assistant_name(), "Ada");
        assert_eq!(this.lookout_close_label(), "Close Ada");
    });
}

#[gpui::test]
fn a_status_without_a_name_reads_as_juno(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    // No status yet: the default.
    workspace.read_with(&visual, |this, _| assert_eq!(this.assistant_name(), "Juno"));
    for value in [
        serde_json::json!({"sessionId": "look", "state": "idle"}),
        serde_json::json!({"sessionId": "look", "state": "idle", "name": ""}),
        serde_json::json!({"sessionId": "look", "state": "idle", "name": null}),
    ] {
        let mut view = roster_with_lookout();
        view.sessions.set_lookout(status(value));
        live(&workspace, &mut visual, view, SidebarView::Triage);
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.assistant_name(), "Juno");
            assert_eq!(
                this.lookout_rail_tip("Nothing needs you"),
                "Juno · Nothing needs you"
            );
            assert_eq!(this.lookout_close_label(), "Close Juno");
        });
    }
}

#[gpui::test]
fn a_search_finds_the_row_by_its_name_or_by_lookout(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle", "name": "Iris Two"}),
    ));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let search = |visual: &mut VisualTestContext, text: &'static str| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.search
                    .update(cx, |input, cx| input.set_value(text, window, cx))
            })
        });
        redraw(visual);
    };
    let shown =
        |visual: &VisualTestContext| workspace.read_with(visual, |this, cx| this.lookout_shown(cx));
    for query in ["iris", "IRIS T", "two", "lookout", "look"] {
        search(&mut visual, query);
        assert!(shown(&visual), "{query}");
    }
    for query in ["juno", "alp"] {
        search(&mut visual, query);
        assert!(!shown(&visual), "{query}");
    }
}

/// Settings → Assistant → "Assistant name": filled from the hub's name,
/// saved as `agents.lookout.name` through the hub settings write.
#[gpui::test]
fn the_assistant_name_setting_saves_to_the_hub_config(cx: &mut TestAppContext) {
    use wks_native::requests::ShellRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(2400.)));
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle", "name": "Iris"}),
    ));
    view.put_request(RequestState {
        number: 1,
        request: ShellRequest::HubSettings { set: None }.into(),
        loading: false,
        error: None,
        value: Arc::new(wks_native::shell::hub_settings::hub_settings(
            &serde_json::json!({}),
        )),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view.clone()), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(crate::ui::shell::settings::SettingsSection::Assistant, cx);
        })
    });
    redraw(&mut visual);
    assert!(visual.debug_bounds("assistant-name-input").is_some());
    let typed = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, cx| {
            this.extras.assistant_name.read(cx).value().to_string()
        })
    };
    assert_eq!(typed(&visual), "Iris");
    workspace.read_with(&visual, |this, _| assert!(this.assistant_name_writable()));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras.assistant_name.update(cx, |input, cx| {
                input.set_value("  Ada   Byron ", window, cx)
            })
        })
    });
    let _ = effects(&mut commands);
    click(&mut visual, "assistant-name-save");
    let sent: Vec<_> = effects(&mut commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Shell(ShellRequest::HubSettings {
                set: Some(change),
            })) => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].pointer, "/agents/lookout/name");
    assert_eq!(sent[0].value, "Ada Byron");

    // An edit in progress survives an unrelated status event...
    assert!(view.sessions.adopt_lookout_document(&serde_json::json!({
        "sessionId": "look", "state": "noticing", "unread": 1, "name": "Iris",
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Status);
    assert_eq!(typed(&visual), "  Ada   Byron ");
    // ...and the hub's new name replaces it.
    assert!(view.sessions.adopt_lookout_document(&serde_json::json!({
        "sessionId": "look", "state": "noticing", "unread": 1, "name": "Ada Byron",
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Status);
    assert_eq!(typed(&visual), "Ada Byron");

    // A hub without the Lookout: the field cannot save.
    view.sessions.set_lookout(None);
    live(&workspace, &mut visual, view, SidebarView::Status);
    workspace.read_with(&visual, |this, _| assert!(!this.assistant_name_writable()));
    let _ = effects(&mut commands);
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.save_assistant_name(cx)));
    assert!(!effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Shell(ShellRequest::HubSettings {
            set: Some(_)
        }))
    )));
}

/// Settings → Assistant → "Running summaries": the hub's
/// `agents.lookout.summaries` (on unless false), switched through the hub
/// settings write.
#[gpui::test]
fn the_running_summaries_setting_saves_to_the_hub_config(cx: &mut TestAppContext) {
    use wks_native::requests::ShellRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(2400.)));
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle", "name": "Iris"}),
    ));
    view.put_request(RequestState {
        number: 1,
        request: ShellRequest::HubSettings { set: None }.into(),
        loading: false,
        error: None,
        value: Arc::new(wks_native::shell::hub_settings::hub_settings(
            &serde_json::json!({}),
        )),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view.clone()), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(crate::ui::shell::settings::SettingsSection::Assistant, cx);
        })
    });
    redraw(&mut visual);
    assert!(visual.debug_bounds("running-summaries-switch").is_some());
    // A hub that never set it reads as on.
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras
                .hub_settings
                .as_ref()
                .map(|s| s.lookout_summaries),
            Some(true)
        )
    });
    let _ = effects(&mut commands);
    click(&mut visual, "running-summaries-switch");
    let sent: Vec<_> = effects(&mut commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Shell(ShellRequest::HubSettings {
                set: Some(change),
            })) => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].pointer, "/agents/lookout/summaries");
    assert_eq!(sent[0].value, false);
    // A failed write shows under this setting only, never also under the
    // assistant's name (both live under `agents.lookout`).
    view.put_request(RequestState {
        number: 2,
        request: ShellRequest::HubSettings {
            set: Some(wks_native::shell::hub_settings::HubChange::new(
                "/agents/lookout/summaries",
                false,
            )),
        }
        .into(),
        loading: false,
        error: Some("config.save requires the server owner".into()),
        value: Arc::new(serde_json::Value::Null),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view.clone()), window, cx)
        })
    });
    redraw(&mut visual);
    assert!(visual.debug_bounds("running-summaries-status").is_some());
    assert!(visual.debug_bounds("assistant-name-status").is_none());
    // Off on the hub reads as off.
    let off = wks_native::shell::hub_settings::hub_settings(
        &serde_json::json!({"agents": {"lookout": {"summaries": false}}}),
    );
    assert_eq!(off["lookoutSummaries"], false);
}

/// Right-click the Lookout row.
fn right_click_lookout(visual: &mut VisualTestContext) {
    let bounds = visual.debug_bounds("sidebar-lookout").unwrap();
    visual.simulate_mouse_down(
        bounds.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.simulate_mouse_up(
        bounds.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
}

/// The row menu's "Start fresh conversation" asks the hub for a fresh
/// `lookout.open` and opens the new conversation once it is live.
#[gpui::test]
fn the_rows_menu_starts_a_fresh_conversation_and_follows_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.selected = Some("look".into());
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    right_click_lookout(&mut visual);
    assert!(visual.debug_bounds("lookout-menu-fresh").is_some());
    click(&mut visual, "lookout-menu-fresh");
    workspace.read_with(&visual, |this, _| assert!(this.lookout.menu.is_none()));
    let sent = lookout_requests(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [SessionsRequest::OpenLookout {
                provider: None,
                model: None,
                fresh: true
            }]
        ),
        "{sent:?}"
    );

    // The hub ends `look` and answers `look-2`, which the status names.
    view.put_request(RequestState {
        number: 6,
        request: SessionsRequest::OpenLookout {
            provider: None,
            model: None,
            fresh: true,
        }
        .into(),
        loading: false,
        value: Arc::new(serde_json::json!({
            "sessionId": "look-2", "started": true, "fresh": "asked",
        })),
        error: None,
    });
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look-2", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert!(selections(&mut commands).is_empty(), "not live yet");
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "look-2".into(),
        lookout: true,
        mode: Some("input".into()),
        ..Default::default()
    });
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(selections(&mut commands), ["look-2"]);
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert!(selections(&mut commands).is_empty(), "opened once");
}

/// A conversation the hub replaced on its own (an idle reset when a
/// message went in, or a reset from another client) is followed while the
/// old one is open here, and only then.
#[gpui::test]
fn a_conversation_the_hub_replaced_is_followed_from_the_old_one(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster_with_lookout();
    view.sessions.selected = Some("look".into());
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "look-2".into(),
        lookout: true,
        mode: Some("input".into()),
        ..Default::default()
    });
    assert!(view.sessions.adopt_lookout_document(&serde_json::json!({
        "sessionId": "look-2", "state": "idle",
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(selections(&mut commands), ["look-2"]);
    view.sessions.selected = Some("look-2".into());
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);

    // Somewhere else: a replacement does not take the user away.
    view.sessions.selected = Some("b".into());
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "look-3".into(),
        lookout: true,
        mode: Some("input".into()),
        ..Default::default()
    });
    assert!(view.sessions.adopt_lookout_document(&serde_json::json!({
        "sessionId": "look-3", "state": "idle",
    })));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert!(selections(&mut commands).is_empty());
}

/// Settings → Assistant → "Assistant folder" and "Fresh conversation
/// after": saved as `agents.lookout.cwd` and
/// `agents.lookout.freshAfterIdleHours` through the hub settings write.
#[gpui::test]
fn the_assistant_folder_and_idle_reset_settings_save_to_the_hub_config(cx: &mut TestAppContext) {
    use wks_native::requests::ShellRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(2400.)));
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle", "name": "Iris"}),
    ));
    view.put_request(RequestState {
        number: 1,
        request: ShellRequest::HubSettings { set: None }.into(),
        loading: false,
        error: None,
        value: Arc::new(wks_native::shell::hub_settings::hub_settings(
            &serde_json::json!({"agents": {"lookout": {"cwd": "~/juno"}}}),
        )),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view.clone()), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(crate::ui::shell::settings::SettingsSection::Assistant, cx);
        })
    });
    redraw(&mut visual);
    assert!(visual.debug_bounds("assistant-folder-input").is_some());
    assert!(visual.debug_bounds("assistant-idle-choice").is_some());
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.extras.assistant_folder.read(cx).value().to_string(),
            "~/juno"
        );
        assert_eq!(
            this.extras
                .hub_settings
                .as_ref()
                .map(|s| s.lookout_fresh_after_idle_hours),
            Some(8)
        );
    });
    let hub_writes = |commands: &mut tokio::sync::mpsc::Receiver<Command>| -> Vec<_> {
        effects(commands)
            .into_iter()
            .filter_map(|c| match c {
                Command::Request(ContextRequest::Shell(ShellRequest::HubSettings {
                    set: Some(change),
                })) => Some(change),
                _ => None,
            })
            .collect()
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras
                .assistant_folder
                .update(cx, |input, cx| input.set_value("  /srv/juno ", window, cx))
        })
    });
    let _ = effects(&mut commands);
    click(&mut visual, "assistant-folder-save");
    let sent = hub_writes(&mut commands);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].pointer, "/agents/lookout/cwd");
    assert_eq!(sent[0].value, "/srv/juno");

    click(&mut visual, "assistant-idle-3");
    let sent = hub_writes(&mut commands);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].pointer, "/agents/lookout/freshAfterIdleHours");
    assert_eq!(sent[0].value, 24);
}

/// Settings → Assistant → "Skills": the user's own skills as the hub
/// lists them, each with its author, and a delete that takes a second
/// click and answers with the refreshed list.
#[gpui::test]
fn settings_lists_the_users_skills_and_deletes_one_on_a_second_click(cx: &mut TestAppContext) {
    use wks_native::requests::{ContextRequest, FleetRequest};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(4000.)));
    let mut view = roster_with_lookout();
    view.sessions.set_lookout(status(
        serde_json::json!({"sessionId": "look", "state": "idle", "name": "Iris"}),
    ));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view.clone()), window, cx);
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(crate::ui::shell::settings::SettingsSection::Assistant, cx);
        })
    });
    redraw(&mut visual);
    assert!(
        effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Fleet(FleetRequest::Skills))
        )),
        "opening Settings reads the skills"
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Skills),
        1,
        serde_json::json!({"skills":[
            {"name":"release-notes","description":"Draft release notes","by":"assistant"},
            {"name":"weekly","description":"Weekly summary","by":"user"}
        ]}),
    );
    redraw(&mut visual);
    assert!(visual.debug_bounds("skill-row-0").is_some());
    assert!(visual.debug_bounds("skill-row-1").is_some());
    workspace.read_with(&visual, |this, _| {
        let rows = this.skill_rows().unwrap();
        assert_eq!(rows[0].author("Iris").as_deref(), Some("Written by Iris"));
    });
    // The first click only arms the delete.
    click(&mut visual, "skill-remove-1");
    assert!(!effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Fleet(FleetRequest::SkillRemove { .. }))
    )));
    click(&mut visual, "skill-remove-1");
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Fleet(FleetRequest::SkillRemove { name })) if name == "weekly"
    )));
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::SkillRemove {
            name: "weekly".into(),
        }),
        2,
        serde_json::json!({"skills":[
            {"name":"release-notes","description":"Draft release notes","by":"assistant"}
        ]}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.skill_rows().unwrap().len(), 1);
    });
}

/// Settings → Chat → "Simplified chat" is the hub's `ui.simpleChat`: a change on
/// another device shows here, a switch here is saved there, and a client that
/// may not save the hub's config keeps its own.
#[gpui::test]
fn simplified_chat_follows_the_hub(cx: &mut TestAppContext) {
    use wks_native::requests::ShellRequest;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(2400.)));
    let answer = |number, on: Option<bool>, may_save: bool| {
        let mut view = roster_with_lookout();
        if !may_save {
            view.shell.methods = Some(vec!["config.get".into()].into());
        }
        view.put_request(RequestState {
            number,
            request: ShellRequest::HubSettings { set: None }.into(),
            loading: false,
            error: None,
            value: Arc::new(wks_native::shell::hub_settings::hub_settings(
                &serde_json::json!({"ui": {"simpleChat": on}}),
            )),
        });
        Arc::new(view)
    };
    let show = |visual: &mut VisualTestContext, view: Arc<View>| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.settings_path = None;
                this.update_view(view, window, cx);
            })
        });
        workspace.read_with(visual, |this, _| this.settings.simplified_chat)
    };
    assert!(show(&mut visual, answer(1, Some(true), true)));
    // Nobody has chosen on this hub: this device's own stays.
    assert!(show(&mut visual, answer(2, None, true)));
    assert!(!show(&mut visual, answer(3, Some(false), true)));
    assert!(!show(&mut visual, answer(4, Some(true), false)));

    // Switched here: sent to the hub, and shown once the hub has it.
    show(&mut visual, answer(5, Some(false), true));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Settings, window, cx);
            this.enter_settings_section(crate::ui::shell::settings::SettingsSection::Chat, cx);
        })
    });
    redraw(&mut visual);
    let _ = effects(&mut commands);
    click(&mut visual, "simple-chat-switch");
    let sent: Vec<_> = effects(&mut commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Shell(ShellRequest::HubSettings {
                set: Some(change),
            })) => Some((change.pointer, change.value)),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [("/ui/simpleChat", true.into())]);
    assert!(!workspace.read_with(&visual, |this, _| this.settings.simplified_chat));
    assert!(show(&mut visual, answer(6, Some(true), true)));
}
