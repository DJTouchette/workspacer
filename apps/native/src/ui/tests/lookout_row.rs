//! The Lookout row: the Triage view's fixed row above Pinned (a dot on the
//! collapsed rail), fed by `lookout.status` and `lookout.changed`; a click
//! opens the Lookout's Session or starts one.
use super::*;
use wks_native::{
    requests::SessionsRequest,
    sessions::lookout::LookoutState,
    shell::navigation::{SessionSection, SidebarView},
};

fn status(value: serde_json::Value) -> Option<wks_native::sessions::lookout::LookoutStatus> {
    wks_native::wire::dto::lookout::status(&value)
}

/// a and b, plus the Lookout's own Session (marked on its row).
fn roster_with_lookout() -> View {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "look".into(),
        label: "Lookout".into(),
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
    workspace.read_with(visual, |this, _| this.lookout_summary())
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
    assert_eq!(summary(&workspace, &visual).as_deref(), Some("Nothing new"));
    // It sits above the session list (and so above Pinned).
    let row = visual.debug_bounds("sidebar-lookout").unwrap();
    let first = visual.debug_bounds("sidebar-session-0").unwrap();
    assert!(row.bottom() <= first.top(), "{row:?} {first:?}");

    // The Status view is unchanged: no row, and the Lookout's Session is
    // listed like any other.
    live(&workspace, &mut visual, view, SidebarView::Status);
    workspace.read_with(&visual, |this, _| assert!(!this.lookout_shown()));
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
            "Nothing new",
            LookoutState::Idle,
        ),
        (
            serde_json::json!({"sessionId": "look", "state": "noticing", "unread": 4}),
            "4 new",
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
                model: None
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
    assert_eq!(summary(&workspace, &visual).as_deref(), Some("Nothing new"));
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
        }
        .into(),
        loading: false,
        value: Arc::new(serde_json::Value::Null),
        error: Some("no provider can run the Lookout".into()),
    });
    live(&workspace, &mut visual, view, SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Could not start the Lookout: no provider can run the Lookout"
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
    assert_eq!(summary(&workspace, &visual).as_deref(), Some("Nothing new"));
    // `lookout.changed` carries the whole status, as the controller adopts it.
    assert!(view.sessions.adopt_lookout_document(&serde_json::json!({
        "sessionId": "look", "state": "noticing", "unread": 7,
        "counts": {"needsYou": 0, "working": 2},
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    assert_eq!(summary(&workspace, &visual).as_deref(), Some("7 new"));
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
    workspace.read_with(&visual, |this, _| assert!(!this.lookout_shown()));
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
