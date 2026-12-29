//! A chat that shares the window lays itself out in the room it was given.
use super::*;

/// Gives the chat `room`, or the whole window back.
fn give_room(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    room: Option<gpui::Bounds<gpui::Pixels>>,
) {
    workspace.update(visual, |this, cx| {
        this.chat_room = room;
        cx.notify();
    });
    visual.run_until_parked();
}

fn room(x: f32, y: f32, width: f32, height: f32) -> gpui::Bounds<gpui::Pixels> {
    gpui::Bounds::new(gpui::point(px(x), px(y)), size(px(width), px(height)))
}

/// Alone in the window, a chat goes by the window's size: narrow and short at
/// the sizes it always was.
#[gpui::test]
fn a_chat_with_the_window_to_itself_goes_by_the_window(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    for (width, height, expected) in [
        (1600., 900., (false, false)),
        (900., 620., (false, false)),
        (899., 700., (true, false)),
        (1000., 619., (false, true)),
    ] {
        visual.simulate_resize(size(px(width), px(height)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, _| {
                assert_eq!(this.chat_fit(window), expected, "{width}x{height}");
                assert_eq!(this.window_fit(window), expected, "{width}x{height}");
                assert_eq!(this.chat_size(window), window.viewport_size());
            })
        });
    }
}

/// In a column of a wide window it goes by the column, while the window's own
/// parts keep going by the window.
#[gpui::test]
fn a_chat_that_shares_the_window_goes_by_its_own_room(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1600.), px(900.)));
    for (width, height, expected) in [
        (400., 900., (true, false)),
        (587., 900., (true, false)),
        (588., 900., (false, false)),
        (640., 440., (false, true)),
    ] {
        give_room(&workspace, &mut visual, Some(room(320., 0., width, height)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, _| {
                assert_eq!(this.chat_fit(window), expected, "{width}x{height}");
                assert_eq!(this.window_fit(window), (false, false));
            })
        });
    }
}

/// Only the chat under the window's caption buttons makes way for them, and
/// only a chat at the top of the window drags it.
#[gpui::test]
fn only_the_chat_under_the_caption_buttons_makes_way_for_them(cx: &mut TestAppContext) {
    let _caption = CaptionPreview::new();
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1100.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx)
        })
    });
    let mut title = |given| {
        visual.update(|window, _| window.clear_debug_bounds());
        give_room(&workspace, &mut visual, given);
        (
            workspace.read_with(&visual, |this, _| this.header_bounds.size.width),
            visual.debug_bounds("chat-drag-region").is_some(),
        )
    };
    let alone = title(None);
    assert!(alone.1);
    assert_eq!(title(Some(room(700., 0., 400., 900.))), alone);
    let (left, drags) = title(Some(room(312., 0., 388., 900.)));
    assert!(left > alone.0, "{left:?} takes the room the buttons do not");
    assert!(drags);
    let (below, drags) = title(Some(room(312., 450., 788., 450.)));
    assert_eq!(below, left);
    assert!(!drags);
}

/// What the chat caps by height follows its room, not the taller window:
/// each part is as high as in a window of that height.
#[gpui::test]
fn heights_follow_the_room(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.show_terminal(window, cx);
            this.composer.update(cx, |input, cx| {
                input.set_value("line\n".repeat(12), window, cx)
            });
        })
    });
    let mut heights = |window_height: f32, given| {
        visual.simulate_resize(size(px(1600.), px(window_height)));
        give_room(&workspace, &mut visual, given);
        settle(&mut visual);
        let composer = workspace.read_with(&visual, |this, _| this.composer_dock_bounds);
        let menu = visual.update(|window, cx| {
            workspace.update(cx, |this, _| this.composer_menu_room(px(32.), window))
        });
        (
            bounds_of(&mut visual, "terminal-panel").size.height,
            composer.size.height,
            menu,
        )
    };
    let tall = heights(900., None);
    let short = heights(440., None);
    assert!(short.0 < tall.0 && short.1 < tall.1 && short.2 < tall.2);
    assert_eq!(heights(900., Some(room(320., 0., 1280., 440.))), short);
}

/// Two chats in one window: a panel that scrolls inside a message keeps the
/// wheel in either of them, whichever was drawn first.
#[gpui::test]
fn each_chat_keeps_the_wheel_over_its_own_panels(cx: &mut TestAppContext) {
    struct Pair(Vec<Entity<Workspace>>);
    impl Render for Pair {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().flex().children(
                self.0
                    .iter()
                    .map(|chat| div().w(px(1000.)).h_full().child(chat.clone())),
            )
        }
    }
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
    });
    let mut chats = Vec::new();
    // Held so the controllers' channels stay open.
    let mut channels = Vec::new();
    let window = cx.add_window(|window, cx| {
        for _ in 0..2 {
            let (controller, commands, updates) = Controller::test_channels();
            channels.push((commands, updates));
            chats.push(cx.new(|cx| {
                let mut chat = Workspace::new(controller, true, window, cx);
                chat.settings.reduce_motion = true;
                chat.settings.simplified_chat = false;
                chat
            }));
        }
        let pair = cx.new(|_| Pair(chats.clone()));
        Root::new(pair, window, cx)
    });
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    visual.simulate_resize(size(px(2000.), px(700.)));
    let mut items: Vec<Item> = (0..30)
        .map(|i| Item {
            kind: "assistant_text".into(),
            text: format!("Message {i}"),
            ..Default::default()
        })
        .collect();
    items.push(Item {
        kind: "tool_use".into(),
        id: "fail-1".into(),
        name: "Bash".into(),
        input: serde_json::json!({"command":"cargo test"}),
        ..Default::default()
    });
    items.push(Item {
        kind: "tool_result".into(),
        tool_use_id: "fail-1".into(),
        is_error: true,
        content: (0..200).map(|n| format!("line {n}\n")).collect(),
        ..Default::default()
    });
    for chat in &chats {
        let mut view = state("a");
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: items.len() as u64,
            first_seq: 1,
            items: items.clone(),
        });
        visual.update(|window, cx| {
            chat.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
    }
    settle(&mut visual);
    // The selector names the last one drawn; the other sits a chat to its left.
    let last = bounds_of(&mut visual, "tool-details").center();
    assert!(last.x > px(1000.));
    let beside = [0, 1].map(|ix| {
        chats[ix].read_with(&visual, |this, _| this.list.viewport_bounds().left()) + px(8.)
    });
    let mut wheel = |x: gpui::Pixels| {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(x, last.y),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
            ..Default::default()
        });
        [0, 1].map(|ix| chats[ix].read_with(&visual, |this, _| this.smooth_scroll.gliding()))
    };
    assert_eq!(wheel(last.x - px(1000.)), [false, false]);
    assert_eq!(wheel(last.x), [false, false]);
    // Beside the panels each glides its own conversation.
    assert_eq!(wheel(beside[0]), [true, false]);
    assert_eq!(wheel(beside[1]), [true, true]);
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(800));
    visual.run_until_parked();
}
