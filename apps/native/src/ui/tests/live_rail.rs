//! The live rail: what it takes over from the title and the chat, and where.
use super::*;
use wks_native::workspace::pull_requests::Link;

fn open(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, width: f32) {
    visual.simulate_resize(size(px(width), px(1000.)));
    let mut view = state("a");
    let link = Link::parse(&serde_json::json!({
        "url": "https://github.com/acme/app/pull/12", "provider": "github", "number": 12,
        "state": "open", "targetBranch": "main",
        "checks": {"state": "failing", "total": 5, "failed": 2}}));
    for session in Arc::make_mut(&mut view.sessions.roster)
        .iter_mut()
        .filter(|s| s.id == "a")
    {
        session.pull_request = link.clone();
        session.background_tasks = 2;
        session.plan = wks_native::conversation::plan::Plan::from_row(&serde_json::json!({
            "steps": [{"content": "Read", "status": "completed"},
                {"content": "Write", "status": "in_progress"}]}));
    }
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view), window, cx);
            cx.notify();
        })
    });
    visual.run_until_parked();
    settle_title(workspace, visual);
}

#[gpui::test]
fn the_live_rail_keeps_the_tools_and_yields_to_the_title_when_narrow(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    open(&workspace, &mut visual, 1800.);
    let rail = visual.debug_bounds("rail-live").expect("live rail");
    for tool in ["open-changes", "open-terminal", "open-handoff"] {
        let at = visual.debug_bounds(tool).unwrap();
        assert!(rail.contains(&at.center()), "{tool} {at:?} in {rail:?}");
    }
    open(&workspace, &mut visual, 1300.);
    workspace.read_with(&visual, |this, _| assert!(!this.live_rail_shows(false)));
}

/// The live rail takes the pull request and the background work out of the
/// title; where it does not fit, the title has them again.
#[gpui::test]
fn the_live_rail_and_the_title_never_both_count(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let shown = |visual: &mut VisualTestContext| {
        visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        visual.run_until_parked();
        ["title-pr", "title-tasks", "rail-live-pr", "rail-live-tasks"]
            .map(|id| visual.debug_bounds(id).is_some())
    };
    open(&workspace, &mut visual, 1800.);
    assert_eq!(shown(&mut visual), [false, false, true, true]);
    open(&workspace, &mut visual, 1300.);
    assert_eq!(shown(&mut visual), [true, true, false, false]);
    workspace.update(&mut visual, |this, _| this.settings.tool_rail = false);
    open(&workspace, &mut visual, 1800.);
    assert_eq!(shown(&mut visual), [true, true, false, false]);
}

/// The task list leaves the chat for the rail: open beside it where the
/// margin has room, else behind its ring until asked for.
#[gpui::test]
fn the_live_rail_holds_the_task_list(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let shown = |visual: &mut VisualTestContext| {
        visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        visual.run_until_parked();
        ["pinned-plan", "rail-live-plan", "rail-plan"].map(|id| visual.debug_bounds(id).is_some())
    };
    open(&workspace, &mut visual, 1300.);
    assert_eq!(shown(&mut visual), [true, false, false]);
    open(&workspace, &mut visual, 1700.);
    assert_eq!(shown(&mut visual), [false, true, false]);
    click(&mut visual, "rail-live-plan");
    assert_eq!(shown(&mut visual), [false, true, true]);
    click(&mut visual, "rail-live-plan");
    assert_eq!(shown(&mut visual), [false, true, false]);
}

#[gpui::test]
fn the_task_list_opens_itself_only_in_the_free_margin(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    open(&workspace, &mut visual, 1920.);
    let list = visual
        .debug_bounds("rail-plan")
        .expect("open beside the rail");
    let column = visual.debug_bounds("chat-composer").unwrap();
    assert!(list.left() >= column.right(), "{list:?} over {column:?}");
}

/// A short window keeps the whole rail between the title and the composer.
#[gpui::test]
fn a_short_window_never_puts_the_rail_under_the_composer(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    open(&workspace, &mut visual, 1800.);
    visual.simulate_resize(size(px(1800.), px(480.)));
    visual.run_until_parked();
    settle_title(&workspace, &mut visual);
    let rail = visual.debug_bounds("rail-live").unwrap();
    let composer = visual.debug_bounds("chat-composer").unwrap();
    assert!(
        rail.bottom() <= composer.top(),
        "{rail:?} over {composer:?}"
    );
}
