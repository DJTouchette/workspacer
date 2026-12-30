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
                // a is open, so it stays listed though Later is collapsed.
                (SessionSection::Later, 1, 1, Some(true)),
                // b keeps its child c.
                (SessionSection::Done, 2, 0, Some(true)),
            ]
        );
        // Other collapsed rows are not listed, so keys never land on them.
        assert_eq!(this.visible_sessions(cx), vec![3, 0]);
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

/// A picked count never hides what somebody asks to see: the next session that
/// waits, a project just opened, the last list seen once the hub is away, or
/// that the collapsed rail is narrowed.
#[gpui::test]
fn a_picked_count_gives_way(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = state("busy");
    let sessions = Arc::make_mut(&mut view.sessions.roster);
    sessions.clear();
    for (id, mode) in [("busy", "responding"), ("asks", "input"), ("idle", "input")] {
        sessions.push(Session {
            id: id.into(),
            label: id.into(),
            cwd: format!("/w/{id}").into(),
            mode: Some(mode.into()),
            ..Default::default()
        });
    }
    sessions[1].approval = Some(wks_native::wire::dto::session::approval(
        &serde_json::json!({"toolName": "Bash"}),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let listed = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, cx| this.visible_sessions(cx).len())
    };
    let working = |visual: &mut VisualTestContext| {
        workspace.update(visual, |this, cx| {
            this.project_filter = None;
            this.triage.mark = Some(wks_native::kernel::sidebar::mark::Mark::Working);
            cx.notify();
        });
        visual.run_until_parked();
    };
    working(&mut visual);
    assert_eq!(listed(&visual), 1);

    // The next one that waits is found, and shown.
    let _ = effects(&mut commands);
    visual.simulate_keystrokes("ctrl-j");
    visual.run_until_parked();
    assert_eq!(listed(&visual), 3);
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == "asks"))
    );

    // The rail says that it is narrowed, and clears it.
    working(&mut visual);
    workspace.update(&mut visual, |this, cx| {
        this.sidebar_collapsed = true;
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(listed(&visual), 1);
    click(&mut visual, "rail-mark-filter");
    assert_eq!(listed(&visual), 3);

    // The hub goes away: no row has a mark, and all of them stay.
    working(&mut visual);
    let mut away = view.clone();
    away.shell.connected = false;
    live(&workspace, &mut visual, away, SidebarView::Triage);
    assert_eq!(listed(&visual), 3);
    live(&workspace, &mut visual, view, SidebarView::Triage);
    assert_eq!(listed(&visual), 1, "back, and still picked");

    // A new session in an idle project: its sessions are what is listed.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.new_agent_in_project("/w/idle".into(), window, cx)
        })
    });
    visual.run_until_parked();
    assert_eq!(listed(&visual), 1);
    workspace.read_with(&visual, |this, _| assert!(this.triage.mark.is_none()));
}

/// The counts above the list say what the rows are at; one of them, clicked,
/// lists only those, and a search shows what is set aside too.
#[gpui::test]
fn counts_narrow_the_list_and_search_opens_the_folds(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("idle");
    let sessions = Arc::make_mut(&mut view.sessions.roster);
    sessions.clear();
    for (id, parent, mode) in [
        ("idle", "", "input"),
        ("lead", "", "input"),
        ("worker", "lead", "responding"),
        ("away", "", "responding"),
    ] {
        sessions.push(Session {
            id: id.into(),
            label: id.into(),
            parent_session_id: parent.into(),
            mode: Some(mode.into()),
            ..Default::default()
        });
    }
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 1, "done": {"away": {"at": 1}},
    })));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let listed = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, cx| {
            this.visible_sessions(cx)
                .into_iter()
                .map(|ix| this.view.sessions.roster[ix].id.to_string())
                .collect::<Vec<_>>()
        })
    };
    let all = listed(&visual);
    assert_eq!(all.len(), 3, "{all:?}");
    workspace.read_with(&visual, |this, cx| {
        let counts: Vec<_> = this.mark_counts(cx).iter().map(|(_, n)| *n).collect();
        assert_eq!(counts, [0, 0, 0, 2], "what is Done is not counted");
    });
    assert!(visual.debug_bounds("sidebar-count-waiting").is_none());
    click(&mut visual, "sidebar-count-working");
    assert_eq!(listed(&visual), ["lead", "worker"], "under its manager");
    click(&mut visual, "sidebar-count-working");
    assert_eq!(listed(&visual), all);

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.search
                .update(cx, |search, cx| search.set_value("away", window, cx));
        })
    });
    visual.run_until_parked();
    assert_eq!(listed(&visual), ["away"], "though Done is closed");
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
        // The first page, and the open s0 (done first, so listed last).
        assert_eq!((done.count, done.rows.len(), done.more), (40, 11, 29));
        // Most recently done first.
        assert_eq!(this.view.sessions.roster[done.rows[0].index].id, "s39");
        assert_eq!(this.view.sessions.roster[done.rows[10].index].id, "s0");
    });
    click(&mut visual, "sidebar-show-more");
    workspace.read_with(&visual, |this, cx| {
        let done = &this.listed_sections(cx)[0];
        assert_eq!((done.rows.len(), done.more), (36, 4));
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

fn receipt(
    number: u64,
    change: TriageChange,
    error: Option<&str>,
) -> wks_native::sessions::state::TriageReceipt {
    wks_native::sessions::state::TriageReceipt {
        number,
        change,
        error: error.map(str::to_owned),
    }
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

#[gpui::test]
fn writing_to_a_done_lineage_brings_its_root_back(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster();
    view.sessions.selected = Some("c".into());
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 1,
        "done": {"b": {"at": 1}},
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("carry on");
    visual.simulate_keystrokes("ctrl-enter");
    let sent = effects(&mut commands);
    assert!(
        matches!(&sent[0], Command::Act { session, action: Action::Send(text) } if session == "c" && text == "carry on")
    );
    let restored: Vec<_> = sent
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(wks_native::requests::ContextRequest::Sessions(
                SessionsRequest::ChangeTriage { change },
            )) => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(
        restored,
        [TriageChange::Restore {
            session: "b".into()
        }]
    );
    // Later stays Later: writing is not bringing it back.
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 2,
        "later": {"b": {"until": null, "at": 1}},
    })));
    show(&workspace, &mut visual, view.clone());
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("keep going");
    visual.simulate_keystrokes("ctrl-enter");
    assert!(changes(&mut commands).is_empty());
    // A lineage not set aside: only the message goes.
    view.sessions
        .set_triage(triage(serde_json::json!({"version": 3})));
    show(&workspace, &mut visual, view);
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("more");
    visual.simulate_keystrokes("ctrl-enter");
    assert!(changes(&mut commands).is_empty());
}

#[gpui::test]
fn the_open_lineage_stays_listed_in_a_collapsed_section(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster();
    view.sessions.selected = Some("c".into());
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 1,
        "done": {"b": {"at": 1}},
        "later": {"a": {"until": null, "at": 1}},
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    workspace.read_with(&visual, |this, cx| {
        // d is idle; b's lineage (holding the open c) stays under Done.
        assert_eq!(this.visible_sessions(cx), vec![3, 1, 2]);
        let done = this
            .listed_sections(cx)
            .into_iter()
            .find(|s| s.section == SessionSection::Done)
            .unwrap();
        assert_eq!(
            (done.collapsed, done.count, done.rows.len()),
            (Some(true), 2, 2)
        );
        assert_eq!(this.listed_count(cx), 4, "the header counts collapsed rows");
    });
    view.sessions.selected = Some("a".into());
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.visible_sessions(cx), vec![3, 0]);
    });
}

#[gpui::test]
fn pins_move_among_those_listed_and_quick_moves_wait_their_turn(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = roster();
    // "hidden" is pinned but not listed (gone, or filtered out).
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 5,
        "pinned": {
            "a": {"order": 0, "at": 1},
            "hidden": {"order": 1, "at": 1},
            "d": {"order": 2, "at": 1},
            "b": {"order": 3, "at": 1},
        },
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let _ = effects(&mut commands);
    // Rows: a, d, b (pinned), c (b's child).
    right_click(&mut visual, "sidebar-session-1");
    assert!(visual.debug_bounds("session-menu-move-up").is_some());
    click(&mut visual, "session-menu-move-down");
    let first = TriageChange::Reorder {
        sessions: vec!["a".into(), "b".into(), "d".into()],
        if_version: Some(5),
    };
    assert_eq!(changes(&mut commands), std::slice::from_ref(&first));
    // b (still listed third) moved up before the hub answered: held, then
    // computed from the answer, where b is second.
    right_click(&mut visual, "sidebar-session-2");
    click(&mut visual, "session-menu-move-up");
    assert!(changes(&mut commands).is_empty(), "waits for the first");
    // The answer lands: the held move is computed from it.
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 6,
        "pinned": {
            "a": {"order": 0, "at": 1},
            "b": {"order": 1, "at": 1},
            "d": {"order": 2, "at": 1},
            "hidden": {"order": 3, "at": 1},
        },
    })));
    view.sessions
        .triage_receipts
        .push_back(receipt(1, first, None));
    show(&workspace, &mut visual, view);
    assert_eq!(
        changes(&mut commands),
        [TriageChange::Reorder {
            sessions: vec!["b".into(), "a".into(), "d".into()],
            if_version: Some(6),
        }]
    );
}

#[gpui::test]
fn a_failed_change_says_why_but_a_lost_race_only_re_reads(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster();
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    let done = TriageChange::Done {
        session: "b".into(),
    };
    view.sessions.triage_receipts.push_back(receipt(
        1,
        done.clone(),
        Some("sessionTriage: version conflict (expected 1, current 2)"),
    ));
    show(&workspace, &mut visual, view.clone());
    workspace.read_with(&visual, |this, _| assert!(this.extras.notice.is_empty()));
    view.sessions
        .triage_receipts
        .push_back(receipt(2, done, Some("the hub is busy")));
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Could not mark the session done: the hub is busy"
        )
    });
}

#[gpui::test]
fn a_new_window_does_not_replay_earlier_failures(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster();
    view.sessions.triage_receipts.push_back(receipt(
        7,
        TriageChange::Done {
            session: "b".into(),
        },
        Some("the hub is busy"),
    ));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    workspace.read_with(&visual, |this, _| assert!(this.extras.notice.is_empty()));
    // A failure after the window opened is still said.
    view.sessions.triage_receipts.push_back(receipt(
        8,
        TriageChange::Pin {
            session: "a".into(),
        },
        Some("at most 1000 sessions can be pinned"),
    ));
    show(&workspace, &mut visual, view);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Could not pin the session: at most 1000 sessions can be pinned"
        )
    });
}

#[gpui::test]
fn the_triage_view_redraws_for_its_ages_and_at_the_next_wake(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let now = wks_native::conversation::timing::now_ms();
    let mut view = roster();
    live(&workspace, &mut visual, view.clone(), SidebarView::Status);
    workspace.read_with(&visual, |this, _| {
        assert!(this.triage.clock.is_none(), "nothing to redraw for")
    });
    // A Later tag in the Status view: redraw when it comes back.
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 1,
        "later": {"a": {"until": now + 5_000, "at": 1}},
    })));
    show(&workspace, &mut visual, view.clone());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.triage.clock.as_ref().map(|c| c.0), Some(now + 5_000))
    });
    // The Triage view also ticks for ages.
    view.sessions
        .set_triage(triage(serde_json::json!({"version": 2})));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        let at = this.triage.clock.as_ref().map(|c| c.0).unwrap();
        assert!(at > now && at <= now + 61_000, "{at}");
    });
}

#[gpui::test]
fn another_machines_session_offers_no_triage(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster();
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "hub:box/x".into(),
        label: "Remote".into(),
        mode: Some("input".into()),
        ..Default::default()
    });
    view.sessions
        .set_triage(triage(serde_json::json!({"version": 1})));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    let ix = workspace.read_with(&visual, |this, cx| {
        this.visible_sessions(cx)
            .iter()
            .position(|&ix| this.view.sessions.roster[ix].id == "hub:box/x")
            .unwrap()
    });
    assert!(ix < 5);
    let selector: &'static str = Box::leak(format!("sidebar-session-{ix}").into_boxed_str());
    let done: &'static str = Box::leak(format!("sidebar-done-{ix}").into_boxed_str());
    assert!(visual.debug_bounds(done).is_none());
    right_click(&mut visual, selector);
    assert!(visual.debug_bounds("session-menu").is_some());
    for item in [
        "session-menu-pin",
        "session-menu-done",
        "session-menu-later-open",
    ] {
        assert!(visual.debug_bounds(item).is_none(), "{item}");
    }
}

#[gpui::test]
fn a_root_the_lookout_placed_says_so_and_why(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster();
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 3,
        // d: pinned by the Lookout; a: done by the Lookout without a reason;
        // b: the user's own Done.
        "pinned": {"d": {"order": 0, "at": 1, "by": "lookout", "reason": "You asked to keep it close"}},
        "done": {
            "a": {"at": 1, "by": "lookout"},
            "b": {"at": 1},
        },
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.moved_note("d").as_deref(),
            Some("Pinned by Juno: You asked to keep it close")
        );
        assert_eq!(this.moved_note("a").as_deref(), Some("Moved by Juno"));
        assert_eq!(this.moved_note("b"), None, "the user's own mark");
        assert_eq!(this.moved_note("c"), None, "not a root");
        assert_eq!(
            this.row_triage("d", 0, None, false).1.as_deref(),
            Some("by Juno")
        );
        assert_eq!(this.row_triage("b", 0, None, false).1, None);
        // A child row carries none of it.
        assert_eq!(this.row_triage("d", 1, None, false).1, None);
    });
    // Malformed: another author, a reason of another type, a long reason.
    let long = "x".repeat(300);
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 4,
        "pinned": {"d": {"order": 0, "at": 1, "by": "someone"}},
        "done": {
            "a": {"at": 1, "by": "lookout", "reason": 7},
            "b": {"at": 1, "by": true, "reason": "no"},
        },
        "later": {"c": {"until": null, "at": 1, "by": "lookout", "reason": long}},
    })));
    live(&workspace, &mut visual, view.clone(), SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.moved_note("d"), None);
        assert_eq!(this.moved_note("a").as_deref(), Some("Moved by Juno"));
        assert_eq!(this.moved_note("b"), None);
        let set = this.view.sessions.triage_set().unwrap();
        assert_eq!(
            set.by_lookout.later["c"].as_deref().map(str::len),
            Some(200),
            "cut to 200"
        );
    });
    // The Status view keeps its own tags and says nothing of the author.
    live(&workspace, &mut visual, view, SidebarView::Status);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.moved_note("a"), None);
        assert_eq!(
            this.row_triage("a", 0, None, false).1.as_deref(),
            Some("Done")
        );
    });
}

#[gpui::test]
fn a_root_its_merge_moved_says_so(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster();
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 3,
        "done": {"a": {"at": 1, "by": "merge"}},
        "later": {"d": {"until": null, "at": 1, "by": "merge"}},
    })));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.moved_note("a").as_deref(),
            Some("Moved to Done: its pull request was merged")
        );
        let tag = |root| this.row_triage(root, 0, None, false).1;
        assert_eq!(tag("a").as_deref(), Some("Merged"));
        assert_eq!(tag("d"), None, "only Done is the merge's");
    });
}

#[gpui::test]
fn a_root_the_assistant_placed_carries_its_custom_name(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = roster();
    view.sessions
        .set_lookout(wks_native::wire::dto::lookout::status(
            &serde_json::json!({"state": "idle", "name": "Iris"}),
        ));
    view.sessions.set_triage(triage(serde_json::json!({
        "version": 3,
        "pinned": {"d": {"order": 0, "at": 1, "by": "lookout", "reason": "Keep it close"}},
        "done": {"a": {"at": 1, "by": "lookout"}},
    })));
    live(&workspace, &mut visual, view, SidebarView::Triage);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.moved_note("d").as_deref(),
            Some("Pinned by Iris: Keep it close")
        );
        assert_eq!(this.moved_note("a").as_deref(), Some("Moved by Iris"));
        assert_eq!(
            this.row_triage("d", 0, None, false).1.as_deref(),
            Some("by Iris")
        );
    });
}
