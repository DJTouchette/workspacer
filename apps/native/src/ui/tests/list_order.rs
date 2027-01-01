//! The list's order under a resting pointer, and that the open row is in view.
use super::*;

/// Sessions s0 to s`count`, each after the one before it in the list.
fn many(count: usize) -> View {
    let mut view = state("s0");
    let roster = (0..count).map(|i| Session {
        id: format!("s{i}").into(),
        label: format!("Chat {i}"),
        mode: Some("input".into()),
        surfaced_at: Some(1_000_000 - i as i64),
        ..Default::default()
    });
    view.sessions.roster = Arc::new(roster.collect());
    view
}

/// Chat `id` starts a turn, later than anything else.
fn starts(view: &mut View, id: &str, at: i64) {
    let roster = Arc::make_mut(&mut view.sessions.roster);
    let session = roster.iter_mut().find(|s| s.id == id).unwrap();
    session.surfaced_at = Some(2_000_000 + at);
    session.mode = Some("responding".into());
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: &View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_path = None;
            this.update_view(Arc::new(view.clone()), window, cx)
        })
    });
    visual.run_until_parked();
}

fn listed(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Vec<String> {
    workspace.read_with(visual, |this, cx| {
        this.visible_sessions(cx)
            .into_iter()
            .map(|ix| this.view.sessions.roster[ix].id.to_string())
            .collect()
    })
}

fn point_at(visual: &mut VisualTestContext, selector: &'static str) -> gpui::Point<gpui::Pixels> {
    let at = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_mouse_move(at, None, gpui::Modifiers::default());
    visual.run_until_parked();
    at
}

#[gpui::test]
fn no_row_moves_under_a_pointer_on_the_list(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = many(4);
    show(&workspace, &mut visual, &view);
    let at = point_at(&mut visual, "sidebar-archive-2");

    // One below starts a turn, and a new one comes: neither moves a row, and
    // the row still says that it works.
    starts(&mut view, "s3", 0);
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "new".into(),
        surfaced_at: Some(3_000_000),
        ..Default::default()
    });
    show(&workspace, &mut visual, &view);
    assert_eq!(
        listed(&workspace, &visual),
        ["s0", "s1", "s2", "s3", "new"],
        "held"
    );
    assert!(visual.debug_bounds("sidebar-mark-working-3").is_some());
    visual.simulate_click(at, gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(listed(&workspace, &visual), ["s0", "s1", "s3", "new"]);

    // Off the list, the order is the usual one again.
    point_at(&mut visual, "nav-settings");
    assert_eq!(listed(&workspace, &visual), ["new", "s3", "s0", "s1"]);
}

/// A pointer parked on the list leaves it neither out of date for long nor in
/// the way of somebody at the keyboard.
#[gpui::test]
fn a_parked_pointer_lets_the_order_go(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = many(4);
    show(&workspace, &mut visual, &view);
    point_at(&mut visual, "sidebar-session-1");
    starts(&mut view, "s3", 0);
    show(&workspace, &mut visual, &view);
    assert_eq!(listed(&workspace, &visual)[0], "s0");
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(21));
    visual.run_until_parked();
    assert_eq!(listed(&workspace, &visual)[0], "s3", "after a rest");

    point_at(&mut visual, "sidebar-session-2");
    starts(&mut view, "s2", 1);
    show(&workspace, &mut visual, &view);
    assert_eq!(listed(&workspace, &visual)[0], "s3");
    visual.simulate_keystrokes("ctrl-l");
    visual.run_until_parked();
    assert_eq!(listed(&workspace, &visual)[0], "s2", "at a key");
}

/// Children of a chat that goes keep its place while the order is held.
#[gpui::test]
fn children_take_the_place_of_a_parent_that_goes(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = many(5);
    for child in [1, 2] {
        Arc::make_mut(&mut view.sessions.roster)[child].parent_session_id = "s0".into();
    }
    show(&workspace, &mut visual, &view);
    assert_eq!(listed(&workspace, &visual), ["s0", "s1", "s2", "s3", "s4"]);
    point_at(&mut visual, "sidebar-session-0");
    starts(&mut view, "s4", 0);
    Arc::make_mut(&mut view.sessions.roster).remove(0);
    view.sessions.selected = Some("s1".into());
    show(&workspace, &mut visual, &view);
    assert_eq!(listed(&workspace, &visual), ["s1", "s2", "s3", "s4"]);
}

#[gpui::test]
fn a_pointer_that_leaves_the_window_lets_the_order_go(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = many(3);
    show(&workspace, &mut visual, &view);
    let position = point_at(&mut visual, "sidebar-session-0");
    starts(&mut view, "s2", 0);
    show(&workspace, &mut visual, &view);
    assert_eq!(listed(&workspace, &visual)[0], "s0");
    visual.simulate_event(gpui::MouseExitEvent {
        position,
        ..Default::default()
    });
    visual.run_until_parked();
    assert_eq!(listed(&workspace, &visual)[0], "s2");
}

/// Opening a chat may clear the mark it was listed for: with a count clicked
/// it stays where it is, and what nobody opened still leaves.
#[gpui::test]
fn a_chat_opened_from_a_narrowed_list_stays_in_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = many(5);
    let mode = |view: &mut View, at: usize, mode: &str| {
        Arc::make_mut(&mut view.sessions.roster)[at].mode = Some(mode.into());
    };
    for at in 1..4 {
        mode(&mut view, at, "responding");
    }
    show(&workspace, &mut visual, &view);
    click(&mut visual, "sidebar-count-working");
    assert_eq!(listed(&workspace, &visual), ["s1", "s2", "s3"]);
    for (at, id) in [(1, "s1"), (2, "s2")] {
        view.sessions.selected = Some(id.into());
        mode(&mut view, at, "input");
        show(&workspace, &mut visual, &view);
        assert_eq!(listed(&workspace, &visual), ["s1", "s2", "s3"], "{id}");
    }
    mode(&mut view, 3, "input");
    show(&workspace, &mut visual, &view);
    assert_eq!(listed(&workspace, &visual), ["s1", "s2"]);

    // Picked again, it starts over.
    click(&mut visual, "sidebar-count-working");
    assert_eq!(listed(&workspace, &visual).len(), 5);
    mode(&mut view, 4, "responding");
    show(&workspace, &mut visual, &view);
    click(&mut visual, "sidebar-count-working");
    assert_eq!(listed(&workspace, &visual), ["s4"]);
}

#[gpui::test]
fn a_chat_started_here_ends_a_search_that_hides_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = many(3);
    show(&workspace, &mut visual, &view);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.search
                .update(cx, |input, cx| input.set_value("chat 1", window, cx));
            this.spawn_pending = true;
        })
    });
    assert_eq!(listed(&workspace, &visual), ["s1"]);
    Arc::make_mut(&mut view.sessions.roster).push(Session {
        id: "new".into(),
        ..Default::default()
    });
    view.sessions.selected = Some("new".into());
    view.launch.spawn_receipt = Some(wks_native::controller::SpawnReceipt {
        number: 1,
        session: Some("new".into()),
        error: None,
        unsent_message: None,
    });
    show(&workspace, &mut visual, &view);
    assert!(listed(&workspace, &visual).contains(&"new".to_owned()));
}

/// Rows never drawn have no measured height: a far-off chat still ends up in
/// view, and one in view does not move the list.
#[gpui::test]
fn a_chat_opened_by_key_is_scrolled_to(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = many(60);
    Arc::make_mut(&mut view.sessions.roster)[40].approval = Some(
        wks_native::wire::dto::session::approval(&serde_json::json!({"toolName": "Bash"})),
    );
    show(&workspace, &mut visual, &view);
    let in_view = |visual: &VisualTestContext, ix: usize| {
        workspace.read_with(visual, |this, cx| {
            // Every heading above the rows counts as an item.
            let rows = this.sidebar_rows(cx);
            let id = format!("s{ix}");
            let at = rows.iter().position(|row| {
                matches!(row, sessions::sidebar::SidebarRow::Session { index, .. }
                    if this.view.sessions.roster[*index].id == *id)
            });
            let list = this.sidebar_list.viewport_bounds();
            let row = this.sidebar_list.bounds_for_item(at.unwrap());
            row.is_some_and(|row| row.top() >= list.top() && row.bottom() <= list.bottom())
        })
    };
    let top = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            let top = this.sidebar_list.logical_scroll_top();
            (top.item_ix, top.offset_in_item)
        })
    };
    visual.simulate_keystrokes("shift-g");
    visual.run_until_parked();
    assert!(in_view(&visual, 59), "the last");
    visual.simulate_keystrokes("g g");
    visual.run_until_parked();
    assert!(in_view(&visual, 0), "the first");
    let before = top(&visual);
    view.sessions.selected = Some("s0".into());
    show(&workspace, &mut visual, &view);
    visual.simulate_keystrokes("j");
    visual.run_until_parked();
    assert_eq!(top(&visual), before, "the next is in view");
    visual.simulate_keystrokes("ctrl-j");
    visual.run_until_parked();
    assert!(in_view(&visual, 40), "the next that waits");
}

/// One in a closed Later is listed once it is the open one, and scrolled to.
#[gpui::test]
fn a_chat_opened_from_a_closed_section_is_scrolled_to(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = many(60);
    view.sessions
        .set_triage(Some(wks_native::sessions::sets::TriageSet {
            version: 1,
            later: [("s40".into(), Default::default())].into(),
            ..Default::default()
        }));
    show(&workspace, &mut visual, &view);
    assert!(!listed(&workspace, &visual).contains(&"s40".to_owned()));
    visual.simulate_keystrokes("ctrl-k");
    visual.simulate_input("Chat 40");
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        let at = this.sidebar_rows(cx).iter().position(|row| {
            matches!(
                row,
                sessions::sidebar::SidebarRow::Session { index: 40, .. }
            )
        });
        let row = this.sidebar_list.bounds_for_item(at.unwrap());
        let list = this.sidebar_list.viewport_bounds();
        assert!(row.is_some_and(|row| row.bottom() <= list.bottom()));
    });
}
