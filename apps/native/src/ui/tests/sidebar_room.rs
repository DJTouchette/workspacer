//! What the sidebar keeps in view when there is little room, or a filter on.
use super::split::Fixture;
use super::*;
use wks_native::shell::splits::{self, Split, Splits};

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        // Earlier frames' bounds stay until cleared.
        window.clear_debug_bounds();
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
}

fn search(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, query: &'static str) {
    visual.update(|window, cx| {
        window.clear_debug_bounds();
        workspace.update(cx, |this, cx| {
            this.search
                .update(cx, |input, cx| input.set_value(query, window, cx));
            cx.notify();
        })
    });
    visual.run_until_parked();
}

/// A search left on shows, docked and in the rail, and one click clears it.
#[gpui::test]
fn a_search_is_cleared_where_it_shows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, state("a"));
    let left = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, cx| {
            (
                this.search.read(cx).value().to_string(),
                this.visible_sessions(cx).len(),
            )
        })
    };
    assert!(visual.debug_bounds("clear-search").is_none());
    search(&workspace, &mut visual, "beta");
    assert_eq!(left(&visual).1, 1);
    click(&mut visual, "clear-search");
    assert_eq!(left(&visual), (String::new(), 2));

    search(&workspace, &mut visual, "beta");
    assert!(visual.debug_bounds("rail-search-on").is_none());
    click(&mut visual, "sidebar-toggle");
    assert!(visual.debug_bounds("rail-search-on").is_some());
    click(&mut visual, "sidebar-search");
    click(&mut visual, "clear-search");
    assert_eq!(left(&visual), (String::new(), 2));

    // Cleared in a flyout, it does not come back as that closes.
    search(&workspace, &mut visual, "beta");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_peek(shell::portrait::Peek::Pinned, cx);
            this.clear_search(window, cx);
            this.close_peek(window, cx);
        })
    });
    assert_eq!(left(&visual).0, "");
}

/// Many splits leave the sessions their room in a low window, fold into their
/// heading, and the rail counts those it leaves out.
#[gpui::test]
fn splits_leave_the_sessions_room(cx: &mut TestAppContext) {
    let folder = std::env::temp_dir().join(format!("native-split-room-{}", std::process::id()));
    let settings = folder.join("settings.json");
    let pairs = ["ab", "ac", "ad", "bc", "bd", "cd"];
    let split = |(at, pair): (usize, &&str)| Split {
        id: at as u64 + 1,
        chats: pair.chars().map(String::from).collect(),
        shares: vec![0.5, 0.5],
        ..Default::default()
    };
    let mut kept = Splits::default();
    kept.all.extend(pairs.iter().enumerate().map(split));
    splits::save(&splits::path(&settings), "hub", &kept).unwrap();
    let mut f = Fixture::new(cx, 820., Some(settings));
    f.visual.simulate_resize(size(px(820.), px(560.)));
    f.settle();
    assert!(f.drawn("sidebar-splits-rows"));
    let rows = f.visual.debug_bounds("sidebar-splits-rows").unwrap();
    assert!(rows.size.height <= px(112.), "{rows:?}");
    let second = f.visual.debug_bounds("sidebar-session-1").unwrap();
    let footer = f.visual.debug_bounds("nav-menu").unwrap();
    assert!(second.bottom() < footer.top(), "{second:?} {footer:?}");

    // The last one, opened, is scrolled to.
    let window = f.window.clone();
    f.visual.update(|win, cx| {
        window.update(cx, |this, cx| this.open_split_on(6, None, win, cx));
    });
    f.settle();
    assert!(f.drawn("split-row-6"));
    let open = f.visual.debug_bounds("split-row-6").unwrap();
    assert!(
        open.top() >= rows.top() && open.bottom() <= rows.bottom() + px(1.),
        "{open:?}"
    );

    for height in [1200., 480.] {
        f.visual.simulate_resize(size(px(820.), px(height)));
        f.settle();
    }
    assert!(f.drawn("split-row-6"));
    let rows = f.visual.debug_bounds("sidebar-splits-rows").unwrap();
    let open = f.visual.debug_bounds("split-row-6").unwrap();
    assert!(open.bottom() <= rows.bottom() + px(1.), "{open:?} {rows:?}");
    f.visual.simulate_resize(size(px(820.), px(560.)));

    click(&mut f.visual, "sidebar-splits-toggle");
    assert!(!f.drawn("sidebar-splits-rows") && f.drawn("sidebar-splits"));
    window.update(&mut f.visual, |this, _| this.sidebar_collapsed = true);
    assert!(f.drawn("split-rail-more"));
    let _ = std::fs::remove_dir_all(folder);
}

/// In a low window the overload card leaves its agents to the Hosts page.
#[gpui::test]
fn the_overload_card_is_short_in_a_low_window(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    let uses = |id: &str| {
        serde_json::json!({"sessionId": id, "cpuPct": 60.0, "memoryMb": 6200, "processes": 14,
            "programs": [{"name": "rustc", "count": 8}]})
    };
    let sample = serde_json::json!({"host": "studio", "sampledAt": 1,
        "cpu": {"cores": 8, "usagePct": 99.0, "usageAvgPct": 97.0},
        "memory": {"totalMb": 32000, "availableMb": 9000},
        "overload": {"since": 5, "causes": ["cpu"]},
        "sessions": {"live": 2, "working": 2, "uses": {"cpuPct": 84.0, "memoryMb": 9100},
            "heaviest": [uses("a"), uses("b")]}});
    view.topology
        .note_overload("hosts.resources", None, &sample);
    visual.simulate_resize(size(px(1000.), px(800.)));
    show(&workspace, &mut visual, view.clone());
    assert!(visual.debug_bounds("overload-agent-0").is_some());

    visual.simulate_resize(size(px(820.), px(560.)));
    show(&workspace, &mut visual, view);
    assert!(visual.debug_bounds("overload-agent-0").is_none());
    for selector in ["overload-banner", "overload-hosts", "overload-dismiss"] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    let second = visual.debug_bounds("sidebar-session-1").unwrap();
    let footer = visual.debug_bounds("nav-menu").unwrap();
    assert!(second.bottom() < footer.top(), "{second:?} {footer:?}");
}

fn inside(outer: gpui::Bounds<gpui::Pixels>, inner: gpui::Bounds<gpui::Pixels>) -> bool {
    inner.left() >= outer.left() && inner.right() <= outer.right()
}

/// At its narrowest the sidebar keeps a row's state and every count whole.
#[gpui::test]
fn the_narrowest_sidebar_shows_states_and_counts(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    workspace.update(&mut visual, |this, _| this.settings.sidebar_width = 200.);
    let mut view = state("idle");
    let roster = ["asks", "fails", "works", "done", "idle"].map(|id| Session {
        id: id.into(),
        label: id.into(),
        provider: "claude".into(),
        model: "claude-opus-4-5".into(),
        cwd: "/work/a-project-with-a-long-name".into(),
        mode: Some(if id == "works" { "responding" } else { "input" }.into()),
        ..Default::default()
    });
    view.sessions.roster = Arc::new(roster.to_vec());
    let sessions = Arc::make_mut(&mut view.sessions.roster);
    sessions[0].mode = Some("question".into());
    sessions[0].questions = Some(wks_native::wire::dto::session::question_set(
        &serde_json::json!([{"question": "Which?"}]),
    ));
    sessions[1].last_turn = Some(wks_native::kernel::turn::TurnEnd {
        outcome: wks_native::kernel::turn::TurnOutcome::Failed,
        at: 1,
        reason: None,
        reply: None,
    });
    sessions[3].last_turn =
        super::same_marks::ended(wks_native::kernel::turn::TurnOutcome::Finished);
    view.sessions
        .set_unseen(super::finished_turns::unseen(1, &["done"]));
    show(&workspace, &mut visual, view);
    let heading = visual.debug_bounds("sidebar-sessions-heading").unwrap();
    for mark in ["waiting", "failed", "finished", "working"] {
        let chip = bounds_of(&mut visual, &format!("sidebar-count-{mark}"));
        assert!(inside(heading, chip), "{mark}: {heading:?} {chip:?}");
    }
    for ix in 0..4 {
        let row = bounds_of(&mut visual, &format!("sidebar-session-{ix}"));
        let status = bounds_of(&mut visual, &format!("sidebar-status-{ix}"));
        assert!(inside(row, status), "{ix}: {row:?} {status:?}");
    }
}

/// A search that finds the assistant's row does not say that nothing matches.
#[gpui::test]
fn finding_the_assistant_is_a_match(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.sessions
        .set_lookout(wks_native::wire::dto::lookout::status(
            &serde_json::json!({"state": "off"}),
        ));
    show(&workspace, &mut visual, view);
    search(&workspace, &mut visual, "lookout");
    assert!(visual.debug_bounds("sidebar-lookout").is_some());
    assert!(visual.debug_bounds("sidebar-empty").is_none());
    search(&workspace, &mut visual, "nothing like it");
    assert!(visual.debug_bounds("sidebar-empty").is_some());
}

/// Long names beside it leave the folder's name a part of the line.
#[gpui::test]
fn long_names_leave_the_folder_its_place(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let id = "hub:a-linked-machine-with-quite-a-long-name/s1";
    let mut view = state(id);
    view.sessions.roster = Arc::new(vec![Session {
        id: id.into(),
        label: "There".into(),
        provider: "claude".into(),
        model: "claude-opus-4-5".into(),
        cwd: "/work/a-project".into(),
        mode: Some("responding".into()),
        ..Default::default()
    }]);
    let link = wks_native::topology::federation::Link {
        connected: true,
        ..Default::default()
    };
    let peers = &mut view.topology.peers;
    peers.read = true;
    peers
        .links
        .insert("a-linked-machine-with-quite-a-long-name".into(), link);
    show(&workspace, &mut visual, view);
    let row = visual.debug_bounds("sidebar-session-0").unwrap();
    let folder = visual.debug_bounds("sidebar-folder-0").unwrap();
    assert!(folder.size.width >= px(24.), "{folder:?}");
    let filter = visual.debug_bounds("sidebar-host-filter").unwrap();
    let machine = visual.debug_bounds("host-filter-2").unwrap();
    assert!(inside(filter, machine), "{filter:?} {machine:?}");
    for selector in ["sidebar-folder-0", "sidebar-status-0", "sidebar-host-0"] {
        let part = visual.debug_bounds(selector).unwrap();
        assert!(
            part.left() >= row.left() && part.right() <= row.right(),
            "{selector}"
        );
    }
}
