//! The tool rail's cards: what each shows, and that its actions act.
use super::*;
use wks_native::shell::navigation::RailCard;
use wks_native::workspace::pull_requests::Link;

fn open(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, card: RailCard, width: f32) {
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
            this.settings.rail_card = card;
            this.update_view(Arc::new(view), window, cx);
            cx.notify();
        })
    });
    visual.run_until_parked();
    settle_title(workspace, visual);
}

#[gpui::test]
fn every_card_keeps_the_tools_and_yields_to_the_pill_when_narrow(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    for card in RailCard::ALL {
        let shown = match card {
            RailCard::Tools => "tool-rail",
            RailCard::Live => "rail-live",
            _ => "rail-card",
        };
        open(&workspace, &mut visual, card, 1800.);
        let rail = visual.debug_bounds(shown).expect(shown);
        for tool in ["open-changes", "open-terminal", "open-handoff"] {
            let at = visual.debug_bounds(tool).unwrap();
            assert!(
                rail.contains(&at.center()),
                "{card:?}: {tool} {at:?} in {rail:?}"
            );
        }
    }
    open(&workspace, &mut visual, RailCard::Next, 1600.);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.rail_card(), RailCard::Tools, "{:?}", this.chat_width)
    });
    assert!(visual.debug_bounds("tool-rail").is_some());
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
    open(&workspace, &mut visual, RailCard::Live, 1800.);
    assert_eq!(shown(&mut visual), [false, false, true, true]);
    open(&workspace, &mut visual, RailCard::Live, 1300.);
    assert_eq!(shown(&mut visual), [true, true, false, false]);
    open(&workspace, &mut visual, RailCard::Tools, 1800.);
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
    open(&workspace, &mut visual, RailCard::Live, 1300.);
    assert_eq!(shown(&mut visual), [true, false, false]);
    open(&workspace, &mut visual, RailCard::Live, 1700.);
    assert_eq!(shown(&mut visual), [false, true, false]);
    click(&mut visual, "rail-live-plan");
    assert_eq!(shown(&mut visual), [false, true, true]);
    click(&mut visual, "rail-live-plan");
    assert_eq!(shown(&mut visual), [false, true, false]);
}

#[gpui::test]
fn the_task_list_opens_itself_only_in_the_free_margin(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    open(&workspace, &mut visual, RailCard::Live, 1920.);
    let list = visual
        .debug_bounds("rail-plan")
        .expect("open beside the rail");
    let column = visual.debug_bounds("chat-composer").unwrap();
    assert!(list.left() >= column.right(), "{list:?} over {column:?}");
}

/// A suggested request is written into the composer, never sent.
#[gpui::test]
fn a_suggested_request_waits_in_the_composer(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    open(&workspace, &mut visual, RailCard::Next, 1800.);
    while commands.try_effect().is_ok() {}
    click(&mut visual, "rail-fix-checks");
    workspace.read_with(&visual, |this, cx| {
        let draft = this.composer.read(cx).value();
        assert!(draft.contains("checks on #12"), "{draft}");
    });
    assert!(
        !effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Act { .. }))
    );
}
