//! Scrolling the conversation: wheel glide, reading history, the tail.
use super::*;

#[gpui::test]
fn wheel_notches_glide_instead_of_jumping(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let items: Vec<Item> = (0..40)
        .map(|i| Item {
            kind: "assistant_text".into(),
            text: format!("Message {i}\n\nA paragraph to scroll past smoothly."),
            ..Default::default()
        })
        .collect();
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 40,
        first_seq: 1,
        items,
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let top = |visual: &mut gpui::VisualTestContext| {
        visual.debug_bounds("last-transcript-row").unwrap().top()
    };
    let start = top(&mut visual);
    let wheel = |visual: &mut gpui::VisualTestContext, lines: f32| {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(px(600.), px(300.)),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., lines)),
            ..Default::default()
        });
    };
    // One notch toward older messages: no instant jump…
    wheel(&mut visual, 3.);
    visual.run_until_parked();
    assert_eq!(
        top(&mut visual),
        start,
        "the list does not jump on the event"
    );
    // …a partial glide after a frame or two…
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(20));
    visual.run_until_parked();
    let partway = top(&mut visual) - start;
    assert!(
        partway > px(0.) && partway < px(96.),
        "partway: {partway:?}"
    );
    // …and it settles on exactly three lines.
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(600));
    visual.run_until_parked();
    assert!((f32::from(top(&mut visual) - start) - 96.).abs() < 0.01);
    workspace.read_with(&visual, |this, _| assert!(!this.follow, "reading history"));
    // Scrolling back down past the end re-pins the newest message.
    wheel(&mut visual, -30.);
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(800));
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert!(this.follow));
    // Touchpad pixel deltas stay immediate.
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(px(600.), px(300.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(50.))),
        ..Default::default()
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert!(!this.follow));
}

#[gpui::test]
fn wheel_over_a_scrollable_panel_stays_with_the_panel(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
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
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    // Failed calls open their details; the panel scrolls itself.
    let panel = visual.debug_bounds("tool-details").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: panel.center(),
        delta: gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
        ..Default::default()
    });
    workspace.read_with(&visual, |this, _| assert!(!this.smooth_scroll.gliding()));
    // Outside it, the same notch glides the conversation.
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(
            workspace.read_with(&visual, |this, _| this.list.viewport_bounds().left()) + px(8.),
            panel.center().y,
        ),
        delta: gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
        ..Default::default()
    });
    workspace.read_with(&visual, |this, _| assert!(this.smooth_scroll.gliding()));
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(800));
    visual.run_until_parked();
}

#[gpui::test]
fn reading_history_stays_anchored_through_updates_and_scroll_stop(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut items: Vec<Item> = (0..40)
        .map(|i| Item {
            kind: "assistant_text".into(),
            text: format!("Message {i}\n\nA paragraph to read without the view jumping."),
            ..Default::default()
        })
        .collect();
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 40,
        first_seq: 1,
        items: items.clone(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let dock_height = workspace.read_with(&visual, |this, _| this.composer_dock_bounds.size.height);
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(px(600.), px(300.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(350.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let (tracked_row, y) = workspace.read_with(&visual, |this, _| {
        assert!(!this.follow);
        assert_eq!(this.composer_dock_bounds.size.height, dock_height);
        let anchor = this.list.logical_scroll_top();
        // Header notices can change which row intersects the logical top.
        // Track content fully below the header, whose screen position must
        // remain fixed even when that first logical row advances.
        let tracked_row = (anchor.item_ix + 2).min(this.list.item_count() - 1);
        (
            tracked_row,
            this.list.bounds_for_item(tracked_row).unwrap().top()
                + this.header_bounds.size.height
                + px(16.),
        )
    });
    for round in 0..3 {
        items[0].text.push_str(" Changed earlier content.");
        items.push(Item {
            kind: "assistant_text".into(),
            text: format!("New tail {round}"),
            ..Default::default()
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut next = (*this.view).clone();
                next.shell.notice = if round % 2 == 0 {
                    "Refreshing conversation".into()
                } else {
                    String::new()
                };
                next.conversation.transcript.snapshot(ConversationSnapshot {
                    seq: items.len() as u64,
                    first_seq: 1,
                    items: items.clone(),
                });
                this.update_view(Arc::new(next), window, cx);
            })
        });
        visual.run_until_parked();
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(px(600.), px(300.)),
            touch_phase: gpui::TouchPhase::Ended,
            ..Default::default()
        });
        visual.run_until_parked();
        workspace.read_with(&visual, |this, _| {
            assert!(!this.follow);
            assert!(
                (this.list.bounds_for_item(tracked_row).unwrap().top()
                    + this.header_bounds.size.height
                    + px(16.)
                    - y)
                    .abs()
                    < px(1.)
            );
            assert_eq!(this.composer_dock_bounds.size.height, dock_height);
        });
    }
}

#[gpui::test]
fn scrolling_to_the_end_hides_jump_and_resumes_following(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 40,
        first_seq: 1,
        items: (0..40)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nA paragraph."),
                ..Default::default()
            })
            .collect(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    for delta in [350., -100_000.] {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(px(600.), px(300.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(delta))),
            ..Default::default()
        });
        visual.run_until_parked();
        workspace.read_with(&visual, |this, _| {
            assert_eq!(
                this.follow,
                delta < 0.,
                "delta={delta}, viewport={:?}, dock={:?}, tail={:?}, offset={:?}",
                this.list.viewport_bounds(),
                this.composer_dock_bounds,
                this.list.bounds_for_item(39),
                this.list.logical_scroll_top()
            )
        });
        assert_eq!(visual.debug_bounds("jump-latest").is_none(), delta < 0.);
    }
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = (*this.view).clone();
            next.conversation.transcript.delta(
                wks_native::conversation::transcript::Delta {
                    seq: 41,
                    items: vec![Item {
                        kind: "assistant_text".into(),
                        text: "New reply".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                false,
            );
            this.update_view(Arc::new(next), window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.follow);
        assert_eq!(
            this.list.logical_scroll_top().item_ix,
            this.list.item_count()
        );
    });
}

#[gpui::test]
fn reaching_the_tail_after_layout_resumes_follow_without_an_extra_wheel_event(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 60,
        first_seq: 1,
        items: (0..60)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nSome content."),
                ..Default::default()
            })
            .collect(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-u");
    visual.run_until_parked();
    assert!(visual.debug_bounds("jump-latest").is_some());
    for _ in 0..3 {
        visual.simulate_keystrokes("ctrl-d");
        visual.run_until_parked();
    }
    let tail = visual.debug_bounds("last-transcript-row").unwrap();
    workspace.read_with(&visual, |this, _| {
        assert!(tail.bottom() <= this.composer_dock_bounds.top());
        assert!(
            this.follow,
            "visible bottom must resume follow even when no wheel callback runs"
        );
    });
    // GPUI 0.2.2 retains debug_bounds entries across reused frames, so an
    // old selector's presence cannot establish whether a button was drawn.
}

#[gpui::test]
fn page_up_leaves_the_tail_and_repeated_pages_keep_moving(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 100,
        first_seq: 1,
        items: (0..100)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nSome content."),
                ..Default::default()
            })
            .collect(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-u");
    visual.run_until_parked();
    let first = workspace.read_with(&visual, |this, _| {
        assert!(!this.follow);
        this.list.logical_scroll_top().item_ix
    });
    assert!(first < 99);
    visual.simulate_keystrokes("ctrl-u");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.list.logical_scroll_top().item_ix < first)
    });
    let jump = visual.debug_bounds("jump-latest").unwrap();
    visual.simulate_click(jump.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.follow);
        assert_eq!(
            this.list.logical_scroll_top().item_ix,
            this.list.item_count()
        );
    });
}

#[gpui::test]
fn switching_back_lands_on_the_latest_message(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut a = state("a");
            a.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 50,
                first_seq: 1,
                items: (0..50)
                    .map(|i| Item {
                        kind: "user_message".into(),
                        text: format!("Message {i}"),
                        ..Default::default()
                    })
                    .collect(),
            });
            this.update_view(Arc::new(a.clone()), window, cx);
            assert!(this.follow);
            // Scroll up, leave, and come back after new activity.
            this.follow = false;
            this.list.scroll_to(ListOffset {
                item_ix: 12,
                offset_in_item: px(7.),
            });
            this.update_view(Arc::new(state("b")), window, cx);
            let mut loading = state("a");
            loading.conversation.loading = true;
            this.update_view(Arc::new(loading), window, cx);
            a.conversation.transcript.delta(
                wks_native::conversation::transcript::Delta {
                    seq: 51,
                    items: vec![Item {
                        kind: "assistant_text".into(),
                        text: "New activity".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                true,
            );
            this.update_view(Arc::new(a), window, cx);
            assert!(this.follow);
        });
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.follow);
        assert_ne!(this.list.logical_scroll_top().item_ix, 12);
    });
}

#[gpui::test]
fn an_image_preview_arriving_keeps_the_reader_in_place(cx: &mut TestAppContext) {
    use base64::Engine as _;
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 40,
        first_seq: 1,
        items: (0..40)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nA paragraph to keep in view."),
                ..Default::default()
            })
            .collect(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(px(600.), px(300.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(350.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let before = workspace.read_with(&visual, |this, _| {
        assert!(!this.follow);
        this.list.logical_scroll_top()
    });
    assert!(before.item_ix > 0, "reading history, not the first message");
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(4, 3)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    let shot = "/hub/uploads/a/shot.png";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = (*this.view).clone();
            next.put_request(RequestState {
                number: 1,
                request: SessionsRequest::Previews {
                    paths: vec![shot.into()],
                }
                .into(),
                loading: false,
                value: Arc::new(serde_json::json!({
                    shot: {"width":4,"height":3,"dataUrl":format!("data:image/png;base64,{data}")}
                })),
                error: None,
            });
            this.update_view(Arc::new(next), window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(!this.follow);
        let after = this.list.logical_scroll_top();
        assert_eq!(after.item_ix, before.item_ix, "{before:?} -> {after:?}");
        assert!((after.offset_in_item - before.offset_in_item).abs() < px(1.));
    });
}

/// GPUI's `ListState::scroll_to` stores a negative row offset as given (a
/// header shrinking while reading history used to make one), and upstream
/// `scroll_by` then asserted "cannot seek backward" on the next scroll down:
/// on Windows, an abort with nothing in the log (vendor/gpui patch).
#[gpui::test]
fn a_negative_row_offset_then_scrolling_down_does_not_abort(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 40,
        first_seq: 1,
        items: (0..40)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nA paragraph to keep in view."),
                ..Default::default()
            })
            .collect(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let wheel = |visual: &mut gpui::VisualTestContext, lines: f32| {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(px(600.), px(300.)),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., lines)),
            ..Default::default()
        });
        visual.run_until_parked();
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(800));
        visual.run_until_parked();
    };
    wheel(&mut visual, 6.);
    let before = workspace.update(&mut visual, |this, _| {
        assert!(!this.follow, "reading history");
        let anchor = this.scroll_anchor();
        assert!(anchor.item_ix > 0);
        this.list.scroll_to(ListOffset {
            item_ix: anchor.item_ix,
            offset_in_item: -px(60.),
        });
        anchor.item_ix
    });
    wheel(&mut visual, -1.);
    let after = workspace.read_with(&visual, |this, _| this.list.logical_scroll_top());
    assert!(after.offset_in_item >= px(0.), "{after:?}");
    assert!(
        after.item_ix + 1 >= before,
        "scrolled down from {before}: {after:?}"
    );
}

/// Opening a conversation paints its messages once, where they stay. The
/// loading frame's composer carries its status tab ("Loading conversation…"),
/// which makes the dock taller; the first frame with messages has none. The
/// tail space under the messages is laid out against the dock as it is in
/// that frame, not as last measured, so nothing moves a frame later.
#[gpui::test]
fn opening_a_conversation_does_not_shift_it_after_the_first_paint(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.loading = true;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view.clone()), window, cx)
        })
    });
    visual.run_until_parked();
    let loading = workspace.read_with(&visual, |this, _| this.dock_height());
    let items: Vec<Item> = (0..40)
        .map(|i| Item {
            kind: if i % 2 == 0 {
                "user_message"
            } else {
                "assistant_text"
            }
            .into(),
            text: format!("Message {i}\n\nA paragraph."),
            ..Default::default()
        })
        .collect();
    view.conversation.loading = false;
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 40,
        first_seq: 1,
        items,
    });
    // The first frame with messages, built before the dock is measured again.
    let first = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.view = Arc::new(view.clone());
            let _ = this.render_conversation(false, false, window, cx);
            this.dock_height()
        })
    });
    assert!(first < loading, "the status tab's room is gone at once");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view.clone()), window, cx)
        })
    });
    visual.run_until_parked();
    let (settled, measured) = workspace.read_with(&visual, |this, _| {
        (this.dock_height(), this.composer_dock_bounds.size.height)
    });
    assert_eq!(first, settled, "the tail space never moves after it paints");
    assert_eq!(settled, measured);
}

/// A send on a long thread shows its bubble at once, under the last message
/// and above the composer, even when the reader had scrolled up: the
/// transcript's rows have not changed (the hub has not echoed it yet), so
/// nothing else moves the list.
#[gpui::test]
fn a_send_on_a_long_thread_lands_its_bubble_in_view(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, _| window.activate_window());
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 60,
        first_seq: 1,
        items: (0..60)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nSome content."),
                ..Default::default()
            })
            .collect(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let pending = |number: u64, text: &str| wks_native::controller::PendingMessage {
        number,
        session: "a".into(),
        text: text.into(),
        steered: false,
        now: false,
        queued: false,
        accepted: false,
        uuid: None,
        before: None,
        launch: true,
        up: false,
        after_roster: None,
        listed: false,
        resumed: true,
        doubt: None,
        unconfirmed: false,
        taken_at: None,
        shown_at: std::time::Instant::now(),
    };
    let send = |visual: &mut gpui::VisualTestContext, number: u64| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut next = (*this.view).clone();
                next.sessions
                    .pending_messages
                    .push(pending(number, "A message\nwith\nseveral\nlines\nof\ntext"));
                this.update_view(Arc::new(next), window, cx);
            })
        });
        // One frame: the bubble is in view on the frame the send is drawn.
        visual.run_until_parked();
    };
    let in_view = |visual: &mut gpui::VisualTestContext| {
        let bubble = visual
            .debug_bounds("pending-message")
            .expect("bubble drawn");
        workspace.read_with(visual, |this, _| {
            assert!(
                bubble.bottom() <= this.composer_dock_bounds.top(),
                "bubble {bubble:?} under the composer {:?}",
                this.composer_dock_bounds
            );
            assert!(bubble.top() >= this.list.viewport_bounds().top());
            assert!(this.follow);
        });
    };
    send(&mut visual, 1);
    in_view(&mut visual);
    // Reading history, a new send still brings the reader to it.
    visual.simulate_keystrokes("ctrl-u");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert!(!this.follow));
    send(&mut visual, 2);
    in_view(&mut visual);
}

/// A bubble's status changing (sent, taken, queued) re-measures the last
/// row, and keeps the tail only as the transcript's own follow does: in
/// the active window, on the conversation. Away from it, nothing moves the
/// list under the reader.
#[gpui::test]
fn a_bubbles_status_change_scrolls_only_on_the_conversation(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, _| window.activate_window());
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 60,
        first_seq: 1,
        items: (0..60)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nSome content."),
                ..Default::default()
            })
            .collect(),
    });
    view.sessions
        .pending_messages
        .push(wks_native::controller::PendingMessage {
            number: 1,
            session: "a".into(),
            text: "A message".into(),
            steered: false,
            now: false,
            queued: false,
            accepted: false,
            uuid: None,
            before: None,
            launch: false,
            up: false,
            after_roster: None,
            listed: false,
            resumed: false,
            doubt: None,
            unconfirmed: false,
            taken_at: None,
            shown_at: std::time::Instant::now(),
        });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    // Elsewhere (another screen), still following, the list left at its top.
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.screen = Screen::History;
            this.follow = true;
            this.list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        })
    });
    // The hub takes the message: "Sending…" becomes "Sent".
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = (*this.view).clone();
            next.sessions.pending_messages[0].accepted = true;
            this.update_view(Arc::new(next), window, cx);
        })
    });
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.list.logical_scroll_top().item_ix,
            0,
            "nothing moved the list off screen"
        );
    });
}

/// A new thread's first message waits in the dock until the hub's first
/// rows come, then belongs to the transcript. The frame that moves it lays
/// the transcript's tail space out against the dock without it, so the
/// message is placed once and does not drop by its own height a frame later.
#[gpui::test]
fn a_new_threads_first_message_does_not_move_when_its_rows_come(cx: &mut TestAppContext) {
    for echoed in [true, false] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let mut view = state("a");
        view.sessions
            .pending_messages
            .push(wks_native::controller::PendingMessage {
                number: 1,
                session: "a".into(),
                text: "Write a long first message\nover\nseveral\nlines".into(),
                steered: false,
                now: false,
                queued: false,
                accepted: true,
                uuid: None,
                before: None,
                launch: true,
                up: false,
                after_roster: None,
                listed: false,
                resumed: false,
                doubt: None,
                unconfirmed: false,
                taken_at: None,
                shown_at: std::time::Instant::now(),
            });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(view.clone()), window, cx)
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("state-thread-starting").is_some());
        let docked = workspace.read_with(&visual, |this, _| this.dock_height());
        let mut items = vec![Item {
            kind: "user_message".into(),
            text: "Write a long first message\nover\nseveral\nlines".into(),
            ..Default::default()
        }];
        if echoed {
            // The echo retires the bubble.
            view.sessions.pending_messages.clear();
        } else {
            // A row before the echo: the bubble follows it in the list.
            items[0].kind = "assistant_text".into();
            items[0].text = "Looking at the repository first.".into();
        }
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items,
        });
        let first = visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.view = Arc::new(view.clone());
                let _ = this.render_conversation(false, false, window, cx);
                this.dock_height()
            })
        });
        assert!(
            first < docked,
            "echoed={echoed}: the bubble's room is gone at once"
        );
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(view.clone()), window, cx)
            })
        });
        visual.run_until_parked();
        let (settled, measured) = workspace.read_with(&visual, |this, _| {
            (this.dock_height(), this.composer_dock_bounds.size.height)
        });
        assert_eq!(
            first, settled,
            "echoed={echoed}: the tail space never moves"
        );
        assert_eq!(settled, measured);
    }
}

/// The dock's always-present pending section adds no gap of its own: a
/// diff preview below it sits where the dock's cards start when nothing is
/// docked, and one gap below the docked messages (inside their measured
/// room, so it leaves with them) when something is.
#[gpui::test]
fn the_empty_pending_section_adds_no_gap(cx: &mut TestAppContext) {
    for docked in [false, true] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let mut view = state("a");
        let diff = &mut view.workspace.card_diff;
        diff.number = 1;
        diff.loading = true;
        diff.request = Some(wks_native::requests::WorkspaceRequest::CardDiff {
            session: "a".into(),
            path: "src/lib.rs".into(),
        });
        if docked {
            view.sessions
                .pending_messages
                .push(wks_native::controller::PendingMessage {
                    number: 1,
                    session: "a".into(),
                    text: "First".into(),
                    steered: false,
                    now: false,
                    queued: false,
                    accepted: true,
                    uuid: None,
                    before: None,
                    launch: true,
                    up: false,
                    after_roster: None,
                    listed: false,
                    resumed: false,
                    doubt: None,
                    unconfirmed: false,
                    taken_at: None,
                    shown_at: std::time::Instant::now(),
                });
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
        let section = visual.debug_bounds("dock-pending").unwrap();
        let close = visual.debug_bounds("close-card-diff").unwrap();
        // To the pixel: a bubble's height follows its text's line height.
        assert!(
            (close.top() - section.bottom()).abs() < px(1.),
            "docked={docked}: nothing between the section and the preview"
        );
        let room = workspace.read_with(&visual, |this, _| this.dock_pending_room);
        assert_eq!(room, section.size.height);
        if docked {
            assert!(room > px(8.), "the bubble and the gap under it");
        } else {
            assert_eq!(room, px(0.));
        }
    }
}

/// A docked first message taller than the dock's cards may be is clipped
/// by their cap: the dock shrinks by only what of it showed when it leaves,
/// and the transcript's tail space is laid out for that at once, not for
/// its whole height (which would drop the tail space below the composer
/// and jump back a frame later).
#[gpui::test]
fn a_clipped_docked_message_leaves_only_its_shown_room(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    let text = (0..200)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    view.sessions
        .pending_messages
        .push(wks_native::controller::PendingMessage {
            number: 1,
            session: "a".into(),
            text: text.clone(),
            steered: false,
            now: false,
            queued: false,
            accepted: true,
            uuid: None,
            before: None,
            launch: true,
            up: false,
            after_roster: None,
            listed: false,
            resumed: false,
            doubt: None,
            unconfirmed: false,
            taken_at: None,
            shown_at: std::time::Instant::now(),
        });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view.clone()), window, cx)
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.dock_pending_room > this.dock_pending_visible() + px(1.),
            "the message is clipped"
        );
    });
    view.sessions.pending_messages.clear();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 1,
        first_seq: 1,
        items: vec![Item {
            kind: "user_message".into(),
            text,
            ..Default::default()
        }],
    });
    let first = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.view = Arc::new(view.clone());
            let _ = this.render_conversation(false, false, window, cx);
            this.dock_height()
        })
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view.clone()), window, cx)
        })
    });
    visual.run_until_parked();
    let (settled, measured) = workspace.read_with(&visual, |this, _| {
        (this.dock_height(), this.composer_dock_bounds.size.height)
    });
    assert_eq!(settled, measured);
    assert!(settled > px(0.));
    assert_eq!(first, settled, "the tail space never moves");
}
