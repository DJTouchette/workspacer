//! The Triage view: a device setting that lists sessions by the hub's
//! shared pins and Later/Done marks (`sessionTriage`), and the actions that
//! change them.
use super::*;
use wks_native::{
    requests::SessionsRequest,
    sessions::requests::TriageChange,
    shell::navigation::{SessionSection, SidebarView},
};

fn triage(value: serde_json::Value) -> Option<wks_native::sessions::sets::TriageSet> {
    Some(wks_native::wire::dto::session_sets::triage_set(&value).unwrap())
}

fn changes(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<TriageChange> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(wks_native::requests::ContextRequest::Sessions(
                SessionsRequest::ChangeTriage { change },
            )) => Some(change),
            _ => None,
        })
        .collect()
}

/// Four roots and a child: c is b's worker.
fn roster() -> View {
    let mut view = state("a");
    let roster = Arc::make_mut(&mut view.sessions.roster);
    roster.push(Session {
        id: "c".into(),
        parent_session_id: "b".into(),
        label: "Child".into(),
        mode: Some("input".into()),
        ..Default::default()
    });
    roster.push(Session {
        id: "d".into(),
        label: "Delta".into(),
        mode: Some("input".into()),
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
    visual.run_until_parked();
}

#[gpui::test]
fn the_sidebar_view_is_picked_in_settings_and_saved_on_this_device(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let path = std::env::temp_dir().join(format!("native-triage-{}.json", std::process::id()));
    // Tall enough that Appearance's rows are all on screen.
    visual.simulate_resize(size(px(1000.), px(2400.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_path = Some(path.clone());
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.simulate_keystrokes("g s");
    visual.run_until_parked();
    assert!(visual.debug_bounds("setting-sidebar-view").is_some());
    click(&mut visual, "sidebar-view-1");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.settings.sidebar_view, SidebarView::Triage)
    });
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains(r#""sidebar_view": "triage""#), "{saved}");
    let loaded = wks_native::shell::navigation::Settings::load(&path).unwrap();
    assert_eq!(loaded.sidebar_view, SidebarView::Triage);
    let _ = std::fs::remove_file(&path);
}

#[gpui::test]
fn the_triage_view_lists_the_hubs_document_with_later_and_done_collapsed(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster();
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 2,
        "pinned": {"d": {"order": 0, "at": 1}},
        "later": {"a": {"until": null, "at": 1}},
        "done": {"b": {"at": 1}},
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    workspace.read_with(&visual, |this, cx| {
        let listed: Vec<_> = this
            .listed_sections(cx)
            .into_iter()
            .map(|s| (s.section, s.count, s.rows.len(), s.collapsed))
            .collect();
        assert_eq!(
            listed,
            vec![
                (SessionSection::Pinned, 1, 1, None),
                (SessionSection::Later, 1, 0, Some(true)),
                // b keeps its child c.
                (SessionSection::Done, 2, 0, Some(true)),
            ]
        );
        // Collapsed rows are not listed, so keys never land on them.
        assert_eq!(this.visible_sessions(cx), vec![3]);
    });
    // Line 1 of a Later root names its time once opened.
    click(&mut visual, "sidebar-section-toggle-later");
    click(&mut visual, "sidebar-section-toggle-done");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.visible_sessions(cx), vec![3, 0, 1, 2]);
    });
    // The Status view keeps its board and tags what is set aside.
    live(&workspace, &mut visual, view, SidebarView::Status);
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.session_sections(cx).len(), 1);
        assert_eq!(this.session_sections(cx)[0].0, SessionSection::Inactive);
        assert_eq!(
            this.row_triage("a", 0, None, false).1.as_deref(),
            Some("Later")
        );
        assert_eq!(
            this.row_triage("b", 1, None, false).1.as_deref(),
            Some("Done")
        );
        assert_eq!(
            this.row_triage("d", 0, None, false).1,
            None,
            "pins are not tagged"
        );
    });
}

#[gpui::test]
fn done_pages_ten_lineages_then_twenty_five_more(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("s0");
    let mut done = serde_json::Map::new();
    Arc::make_mut(&mut view.sessions.roster).clear();
    for i in 0..40 {
        Arc::make_mut(&mut view.sessions.roster).push(Session {
            id: format!("s{i}").into(),
            mode: Some("input".into()),
            ..Default::default()
        });
        done.insert(format!("s{i}"), serde_json::json!({"at": i}));
    }
    view.sessions
        .set_triage(triage(serde_json::json!({"version": 1, "done": done})));
    // Tall enough for the first page and its "Show more".
    visual.simulate_resize(size(px(2000.), px(1600.)));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    click(&mut visual, "sidebar-section-toggle-done");
    workspace.read_with(&visual, |this, cx| {
        let done = &this.listed_sections(cx)[0];
        assert_eq!((done.count, done.rows.len(), done.more), (40, 10, 30));
        // Most recently done first.
        assert_eq!(this.view.sessions.roster[done.rows[0].index].id, "s39");
    });
    click(&mut visual, "sidebar-show-more");
    workspace.read_with(&visual, |this, cx| {
        let done = &this.listed_sections(cx)[0];
        assert_eq!((done.rows.len(), done.more), (35, 5));
    });
}

#[gpui::test]
fn menu_and_row_actions_send_triage_changes_for_the_lineage_root(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster();
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 5,
        "pinned": {"a": {"order": 0, "at": 1}, "d": {"order": 1, "at": 1}},
    })));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let _ = effects(&mut commands);
    // Rows: a, d (pinned); b, c (idle).
    let ids = workspace.read_with(&visual, |this, cx| {
        this.visible_sessions(cx)
            .into_iter()
            .map(|ix| this.view.sessions.roster[ix].id.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(ids, ["a", "d", "b", "c"]);

    // The child's menu marks its root done.
    right_click(&mut visual, "sidebar-session-3");
    click(&mut visual, "session-menu-done");
    assert_eq!(
        changes(&mut commands),
        [TriageChange::Done {
            session: "b".into()
        }]
    );
    // Do later until brought back.
    right_click(&mut visual, "sidebar-session-2");
    click(&mut visual, "session-menu-later-open");
    assert_eq!(
        changes(&mut commands),
        [TriageChange::Later {
            session: "b".into(),
            until: None
        }]
    );
    // Moving the second pin up sends the whole order, at the version read.
    right_click(&mut visual, "sidebar-session-1");
    assert!(visual.debug_bounds("session-menu-move-down").is_none());
    click(&mut visual, "session-menu-move-up");
    assert_eq!(
        changes(&mut commands),
        [TriageChange::Reorder {
            sessions: vec!["d".into(), "a".into()],
            if_version: Some(5),
        }]
    );
    // The row's own Mark done.
    click(&mut visual, "sidebar-done-2");
    assert_eq!(
        changes(&mut commands),
        [TriageChange::Done {
            session: "b".into()
        }]
    );
    // A child row has none.
    assert!(visual.debug_bounds("sidebar-done-3").is_none());
}

#[test]
fn a_change_event_older_than_the_held_document_is_ignored() {
    let mut sessions = wks_native::sessions::state::SessionsState::default();
    let doc = |version: i64, done: &str| serde_json::json!({"version": version, "done": {done: {"at": 1}}});
    // After a (re)connect the first document is taken whatever its version.
    assert!(sessions.adopt_triage_document(&doc(7, "a")));
    assert!(!sessions.adopt_triage_document(&doc(6, "b")));
    assert!(!sessions.adopt_triage_document(&doc(7, "b")));
    assert!(sessions.triage_set().unwrap().done.contains_key("a"));
    assert!(sessions.adopt_triage_document(&doc(8, "b")));
    assert!(sessions.triage_set().unwrap().done.contains_key("b"));
    // Not a document: ignored, the held one stays.
    assert!(!sessions.adopt_triage_document(&serde_json::json!({"ok": false})));
    sessions.resync_sets();
    assert!(sessions.adopt_triage_document(&doc(0, "c")));
}

fn right_click(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not on screen"));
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
