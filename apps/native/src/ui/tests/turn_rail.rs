//! The marks at the chat's left edge: what they show, and going places.
use super::*;

fn conversation(turns: usize, paragraphs: usize) -> View {
    let mut items = Vec::new();
    for i in 0..turns {
        for (kind, text) in [
            ("user_message", format!("Question {i}")),
            (
                "assistant_text",
                format!(
                    "Answer {i}\n\n{}",
                    "A paragraph of the reply.\n\n".repeat(paragraphs)
                ),
            ),
        ] {
            items.push(Item {
                kind: kind.into(),
                text,
                ..Default::default()
            });
        }
    }
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

/// The marks the last frame painted, top to bottom, with their colors.
fn marks(visual: &mut VisualTestContext) -> Vec<(gpui::Bounds<gpui::Pixels>, gpui::Hsla)> {
    let Some(rail) = visual.debug_bounds("turn-rail") else {
        return Vec::new();
    };
    visual.update(|window, _| {
        window
            .rendered_fills()
            .into_iter()
            .filter(|(b, _)| {
                rail.contains(&b.origin) && b.size.height == px(2.) && b.size.width <= px(16.)
            })
            .collect()
    })
}

/// The marks painted as in view.
fn lit(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) -> Vec<usize> {
    let text: gpui::Hsla = rgb(workspace.read_with(visual, |this, _| this.palette().text)).into();
    marks(visual)
        .into_iter()
        .enumerate()
        .filter(|(_, (_, color))| *color == text)
        .map(|(ix, _)| ix)
        .collect()
}

fn top_row(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> usize {
    workspace.read_with(visual, |this, _| this.list.logical_scroll_top().item_ix)
}

fn move_to(visual: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, held: bool) {
    visual.simulate_mouse_move(
        at,
        held.then_some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
}

#[gpui::test]
fn the_turn_rail_marks_what_is_in_view(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, conversation(12, 6));
    assert_eq!(marks(&mut visual).len(), 12);
    // At the end of the chat, where the list itself names no top row.
    workspace.read_with(&visual, |this, _| assert!(this.follow));
    let end = lit(&workspace, &mut visual);
    assert_eq!(end.last(), Some(&11));
    assert!(end.len() < 6, "only what shows: {end:?}");
    // Scrolled back, the same frame marks what it drew.
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(px(600.), px(300.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(20_000.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let start = lit(&workspace, &mut visual);
    assert!(start.last() < Some(&11), "{start:?}");
}

#[gpui::test]
fn a_mark_goes_to_its_message_and_a_drag_scrubs(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, conversation(12, 6));
    let at = |visual: &mut VisualTestContext, ix: usize| marks(visual)[ix].0.center();
    let third = at(&mut visual, 3);
    visual.simulate_mouse_down(third, gpui::MouseButton::Left, Default::default());
    visual.run_until_parked();
    assert_eq!(top_row(&workspace, &visual), 6);
    workspace.read_with(&visual, |this, _| assert!(!this.follow));
    // Held, it follows the pointer, also off the rail's own width.
    let seventh = at(&mut visual, 7);
    move_to(&mut visual, seventh + gpui::point(px(200.), px(0.)), true);
    assert_eq!(top_row(&workspace, &visual), 14);
    visual.simulate_mouse_up(seventh, gpui::MouseButton::Left, Default::default());
    // Released, pointing at another goes nowhere.
    let first = at(&mut visual, 0);
    move_to(&mut visual, first, false);
    assert_eq!(top_row(&workspace, &visual), 14);
    // The last message shows at the end, so the chat follows it again.
    let last = at(&mut visual, 11);
    visual.simulate_click(last, Default::default());
    visual.run_until_parked();
    assert_eq!(
        lit(&workspace, &mut visual).last(),
        Some(&10),
        "11 is pointed at"
    );
    workspace.read_with(&visual, |this, _| assert!(this.follow));
}

#[gpui::test]
fn the_card_waits_for_the_pointer_to_rest(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, conversation(12, 6));
    // By its painted border: a selector's bounds outlive what drew them.
    let card = |visual: &mut VisualTestContext| {
        let bounds = visual.debug_bounds("turn-card")?;
        visual.update(|window, _| {
            window
                .rendered_borders()
                .into_iter()
                .map(|(quad, _)| quad)
                .find(|quad| {
                    (quad.left() - bounds.left()).abs() < px(1.) && quad.size == bounds.size
                })
        })
    };
    let wait = |visual: &mut VisualTestContext| {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(150));
        visual.run_until_parked();
    };
    let mark = marks(&mut visual)[2].0.center();
    // Crossing the rail shows nothing.
    move_to(&mut visual, mark, false);
    assert!(card(&mut visual).is_none());
    move_to(&mut visual, gpui::point(px(600.), px(300.)), false);
    wait(&mut visual);
    assert!(card(&mut visual).is_none());
    // Resting does, and moving on along the rail keeps it up.
    move_to(&mut visual, mark, false);
    wait(&mut visual);
    let shown = card(&mut visual).expect("the card");
    let rail = visual.debug_bounds("turn-rail").unwrap();
    assert!(
        shown.left() >= rail.right(),
        "beside the marks, not over them"
    );
    let next = marks(&mut visual)[9].0.center();
    move_to(&mut visual, next, false);
    assert!(card(&mut visual).is_some());
    move_to(&mut visual, gpui::point(px(600.), px(300.)), false);
    assert!(card(&mut visual).is_none());
}

#[gpui::test]
fn a_chat_with_nowhere_to_go_has_no_marks(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, conversation(1, 6));
    assert!(marks(&mut visual).is_empty());
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 3,
        first_seq: 1,
        items: (0..3)
            .map(|i| Item {
                kind: "user_message".into(),
                text: format!("Short {i}"),
                ..Default::default()
            })
            .collect(),
    });
    show(&workspace, &mut visual, view);
    assert!(marks(&mut visual).is_empty(), "all of it is in view");
}

/// Opening a chat measures only the rows near its end, which can come to less
/// than the pane when the dock hides much of it.
#[gpui::test]
fn a_tall_dock_over_a_fresh_chat_keeps_the_marks(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    // Queued messages dock; a pending card is in the chat instead.
    let mut view = conversation(20, 0);
    Arc::make_mut(&mut view.sessions.roster)[0].queue =
        wks_native::sessions::message_queue::Queue {
            entries: (0..12)
                .map(|n| wks_native::sessions::message_queue::Entry {
                    id: format!("q{n}"),
                    text: format!("Queued {n}"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
    show(&workspace, &mut visual, view);
    // Measured afresh with the dock at its full height.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.remeasure_chat();
            cx.notify();
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.dock_height() > px(250.), "{:?}", this.dock_height());
        assert_eq!(
            this.list.max_offset_for_scrollbar().height,
            px(0.),
            "less is measured than the pane holds"
        );
    });
    // Fewer than one a turn where the dock leaves little room.
    assert!(marks(&mut visual).len() > 10);
}
