//! The composer and dock: sending, drafts, attachments and layout.
use super::*;

#[gpui::test]
fn keyboard_send_preserves_unicode_and_failed_drafts(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx)
        })
    });
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("résumé 🦀");
    visual.simulate_keystrokes("ctrl-enter");
    let Command::Act {
        session,
        action: Action::Send(text),
    } = commands
        .try_effect()
        .expect("send shortcut reaches controller")
    else {
        panic!("wrong action");
    };
    assert_eq!(session, "a");
    assert_eq!(text, "résumé 🦀");
    let mut failed = state("a");
    failed.sessions.receipt = Some(ActionReceipt {
        number: 1,
        session: "a".into(),
        action: Action::Send(text.clone()),
        error: Some("Disconnected; outcome unknown".into()),
        refusal: None,
        delivered: Default::default(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(failed), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), text);
        })
    });
}

/// Settings → Keyboard → Send messages with Enter: Enter sends (queued
/// while the agent works), Shift+Enter adds a line, an IME composition
/// keeps its Enter, a busy composer swallows nothing into the draft, and
/// the default Ctrl/Cmd+Enter mode keeps Enter as a newline.
#[gpui::test]
fn enter_sends_setting_swaps_send_and_newline_in_the_composer_only(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut working = state("a");
    Arc::make_mut(&mut working.sessions.roster)[0].mode = Some("responding".into());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.enter_sends = true;
            this.update_view(Arc::new(working), window, cx)
        })
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("line one");
    visual.simulate_keystrokes("shift-enter");
    visual.simulate_input("line two");
    // An open IME composition: Enter belongs to the input method.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "に", None, window, cx)
            })
        })
    });
    visual.simulate_keystrokes("enter");
    assert!(
        commands.try_effect().is_err(),
        "composition Enter never sends"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.replace_text_in_range(None, "", window, cx);
                input.unmark_text(window, cx);
                let value = input.value().to_string();
                let trimmed = value.trim_end_matches('\n').to_owned();
                input.set_value(trimmed, window, cx);
            })
        })
    });
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.composer.read(cx).value().as_ref(),
            "line one\nline two"
        )
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.focus(window, cx))
        })
    });
    visual.simulate_keystrokes("enter");
    match commands.try_effect() {
        Ok(Command::Act {
            session,
            action: Action::Send(text),
        }) => {
            assert_eq!(session, "a");
            assert_eq!(text, "line one\nline two", "queued while working");
        }
        other => panic!("Enter sends: {:?}", other.map(|_| ())),
    }
    let mut busy = state("a");
    busy.shell.busy = true;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(busy), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("held", window, cx));
            this.composer
                .update(cx, |input, cx| input.focus(window, cx));
        })
    });
    visual.simulate_keystrokes("enter");
    assert!(commands.try_effect().is_err(), "busy: nothing sent");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_ref(), "held")
    });
    // Default mode: Enter is a newline and only Ctrl/Cmd+Enter sends.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.enter_sends = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("first", window, cx));
            this.composer
                .update(cx, |input, cx| input.focus(window, cx));
        })
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("end enter");
    assert!(commands.try_effect().is_err(), "plain Enter does not send");
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_ref(), "first\n")
    });
    visual.simulate_keystrokes("ctrl-enter");
    assert!(matches!(
        commands.try_effect(),
        Ok(Command::Act {
            action: Action::Send(_),
            ..
        })
    ));
}

/// A pasted or attached image shows as a thumbnail read back from the hub
/// before sending (PDFs keep their chip); Remove still discards it, and
/// the composer has no separate Paste-image button.
#[gpui::test]
fn draft_images_preview_as_thumbnails_and_stay_removable(cx: &mut TestAppContext) {
    use base64::Engine;
    use wks_native::requests::SessionsRequest;

    use wks_native::requests::ContextRequest;
    use wks_native::requests::RequestState;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let shot = "/hub/uploads/a/Screenshot.png";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.unsent_mut().attachments.insert(
                "a".into(),
                vec![
                    ("Screenshot.png".into(), shot.into()),
                    ("brief.pdf".into(), "/hub/uploads/a/brief.pdf".into()),
                ],
            );
            cx.notify();
        })
    });
    visual.run_until_parked();
    let mut requested = None;
    while let Ok(command) = commands.try_effect() {
        if let Command::Request(ContextRequest::Sessions(SessionsRequest::Previews { paths })) =
            command
        {
            requested = Some(paths);
        }
    }
    assert_eq!(
        requested.as_deref(),
        Some(&[shot.to_owned()][..]),
        "the image (not the PDF) is read back from the hub"
    );
    assert!(
        visual.debug_bounds("draft-attachment-0").is_some(),
        "loading chip"
    );
    assert!(
        visual.debug_bounds("draft-attachment-1").is_some(),
        "PDF chip"
    );
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(4, 3)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    let mut next = state("a");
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
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(next), window, cx))
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("draft-thumbnail-0").is_some(),
        "image draft renders as a thumbnail"
    );
    assert!(visual.debug_bounds("draft-attachment-1").is_some());
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.attachment_text("a", "look"),
            format!("[Image: {shot}]\n[PDF: /hub/uploads/a/brief.pdf]\nlook")
        );
        let _ = cx;
    });
    // Remove sits on the thumbnail's corner.
    let thumb = visual.debug_bounds("draft-thumbnail-0").unwrap();
    visual.simulate_click(
        gpui::point(thumb.right() - px(14.), thumb.top() + px(14.)),
        gpui::Modifiers::none(),
    );
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.unsent().attachments["a"],
            vec![(
                "brief.pdf".to_owned(),
                "/hub/uploads/a/brief.pdf".to_owned()
            )]
        );
    });
}

#[gpui::test]
fn late_send_completion_does_not_clear_another_sessions_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("Alpha draft", window, cx));
            this.send(&SendMessage, window, cx);
            this.update_view(Arc::new(state("b")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("Beta draft", window, cx));
            let mut acknowledged = state("b");
            acknowledged.sessions.receipt = Some(ActionReceipt {
                number: 1,
                session: "a".into(),
                action: Action::Send("Alpha draft".into()),
                error: None,
                refusal: None,
                delivered: Default::default(),
            });
            this.update_view(Arc::new(acknowledged), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "Beta draft");
            assert!(!this.unsent().drafts.contains_key("a"));
        })
    });
}

#[gpui::test]
fn conversation_retry_and_first_message_keep_the_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = state("a");
            next.conversation.loading = true;
            this.update_view(Arc::new(next), window, cx);
            this.composer.update(cx, |input, cx| {
                input.set_value("Retain my draft", window, cx)
            });
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("state-conversation-loading").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = state("a");
            next.shell.notice = "Conversation unavailable: request timed out".into();
            this.update_view(Arc::new(next), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("state-conversation-error").is_some());
    let retry = visual.debug_bounds("retry-empty").unwrap();
    visual.simulate_click(retry.center(), gpui::Modifiers::default());
    assert!(matches!(commands.try_effect().unwrap(), Command::Refresh));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx)
        })
    });
    visual.run_until_parked();
    let write = visual.debug_bounds("focus-first-message").unwrap();
    visual.simulate_click(write.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(visual.update(|window, cx| {
        workspace
            .read(cx)
            .composer
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }));
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_str(), "Retain my draft")
    });
    assert!(commands.try_effect().is_err());
}

#[gpui::test]
fn chat_and_composer_share_centered_edges_with_compact_approval(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.sessions.roster = Arc::new(vec![Session {
        id: "a".into(),
        label: "Alpha".into(),
        approval: Some(wks_native::wire::dto::session::approval(
            &serde_json::json!({
                "toolName": "Bash", "toolInput": {"command": "cargo test"}
            }),
        )),
        ..Default::default()
    }]);
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 1,
        first_seq: 1,
        items: vec![Item {
            kind: "assistant_text".into(),
            text: "Ready for review".into(),
            ..Default::default()
        }],
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    for (width, height) in [(1600., 900.), (1000., 700.), (720., 480.)] {
        visual.simulate_resize(size(px(width), px(height)));
        visual.run_until_parked();
        let chat = visual.debug_bounds("chat-content-column").unwrap();
        let composer = visual.debug_bounds("chat-composer").unwrap();
        assert!(
            (f32::from(chat.left() - composer.left())).abs() < 1.,
            "{width}x{height}: chat={chat:?}, composer={composer:?}"
        );
        assert!((f32::from(chat.right() - composer.right())).abs() < 1.);
        workspace.read_with(&visual, |this, _| {
            assert!(
                (f32::from(chat.center().x - this.list.viewport_bounds().center().x)).abs() < 1.
            );
            assert!(this.composer_dock_bounds.top() - this.header_bounds.bottom() > px(140.));
        });
    }
}

#[gpui::test]
fn floating_composer_keeps_the_last_message_clear_without_shortening_the_viewport(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 30,
        first_seq: 1,
        items: (0..30)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nA paragraph in the conversation."),
                ..Default::default()
            })
            .collect(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let last_row = visual.debug_bounds("last-transcript-row").unwrap();
    let initial_height = workspace.read_with(&visual, |this, _| {
        let dock = this.composer_dock_bounds;
        assert!(dock.size.height > px(60.));
        assert!(this.header_bounds.size.height > px(30.));
        assert!(this.list.viewport_bounds().top() < this.header_bounds.bottom());
        assert!(this.list.viewport_bounds().bottom() > dock.top() + px(60.));
        assert!(last_row.bottom() <= dock.top());
        dock.size.height
    });
    visual.simulate_keystrokes("ctrl-l");
    visual.simulate_input("First line\nSecond line\nThird line\nFourth line");
    visual.run_until_parked();
    let last_row = visual.debug_bounds("last-transcript-row").unwrap();
    workspace.read_with(&visual, |this, _| {
        assert!(this.composer_dock_bounds.size.height > initial_height);
        assert!(last_row.bottom() <= this.composer_dock_bounds.top());
    });
    visual.simulate_resize(size(px(720.), px(480.)));
    visual.run_until_parked();
    let last_row = visual.debug_bounds("last-transcript-row").unwrap();
    workspace.read_with(&visual, |this, _| {
        assert!(this.composer_dock_bounds.top() > px(180.));
        assert!(last_row.bottom() <= this.composer_dock_bounds.top());
    });
}

/// Bug #26: a wheel over the conversation dock's gutters (its padding,
/// the gaps between cards) must never scroll the composer's top edge
/// under a clip, at any size, interface size or card/draft growth.
/// Scroll state survives renders, so each variant inherits the previous
/// one's wheels, as an intermittent real session would.
#[gpui::test]
fn conversation_dock_wheel_never_clips_the_composer_top(cx: &mut TestAppContext) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_zoom(1.);
        }
    }
    let _reset = Reset;
    let _caption = CaptionPreview::new();
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let view = |approval: bool, questions: bool| {
        let mut view = if questions {
            question_state()
        } else {
            state("a")
        };
        if approval {
            Arc::make_mut(&mut view.sessions.roster)[0].approval = Some(
                wks_native::wire::dto::session::approval(&serde_json::json!({
                    "toolName": "Bash", "toolInput": {"command": "cargo test"}
                })),
            );
        }
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 20,
            first_seq: 1,
            items: (0..20)
                .map(|i| Item {
                    kind: "assistant_text".into(),
                    text: format!("Message {i}\n\nA paragraph in the conversation."),
                    ..Default::default()
                })
                .collect(),
        });
        Arc::new(view)
    };
    let wheels = |dock: gpui::Bounds<gpui::Pixels>, composer: gpui::Bounds<gpui::Pixels>| {
        [
            gpui::point(dock.left() + px(2.), composer.center().y),
            gpui::point(dock.right() - px(2.), composer.top() + px(4.)),
            gpui::point(dock.center().x, dock.top() + px(2.)),
            gpui::point(dock.center().x, dock.bottom() - px(2.)),
        ]
    };
    let mut checked = 0;
    for zoom_steps in [0, 3] {
        for _ in 0..zoom_steps {
            visual.simulate_keystrokes("ctrl-=");
        }
        for (width, height) in [(1000., 700.), (720., 480.), (1600., 900.), (860., 560.)] {
            for (approval, questions, files, draft) in [
                (false, false, false, ""),
                (true, false, false, ""),
                (false, true, false, ""),
                (false, false, true, "one\ntwo\nthree\nfour"),
            ] {
                visual.simulate_resize(size(px(width), px(height)));
                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.update_view(view(approval, questions), window, cx);
                        let attached = if files {
                            vec![
                                ("screen.png".into(), "/remote/screen.png".into()),
                                ("spec.pdf".into(), "/remote/spec.pdf".into()),
                            ]
                        } else {
                            vec![]
                        };
                        this.unsent_mut().attachments.insert("a".into(), attached);
                        this.composer
                            .update(cx, |input, cx| input.set_value(draft, window, cx));
                    })
                });
                visual.run_until_parked();
                let case = format!(
                    "{width}x{height} zoom+{zoom_steps} approval={approval} questions={questions} files={files}"
                );
                let dock = visual.debug_bounds("conversation-dock").unwrap();
                let cards = visual.debug_bounds("conversation-dock-cards").unwrap();
                let composer = visual.debug_bounds("chat-composer").unwrap();
                let send = visual.debug_bounds("composer-send").unwrap();
                // The composer sits below the cards' clip, never under it,
                // with Send inside the dock and the window.
                // (Half a pixel: layout rounds fractional card heights.)
                assert!(
                    composer.top() >= cards.bottom() - px(0.5),
                    "{case}: {composer:?} under {cards:?}"
                );
                assert!(
                    composer.top() >= dock.top() + px(4.),
                    "{case}: {composer:?} in {dock:?}"
                );
                assert!(
                    send.bottom() <= dock.bottom() && dock.bottom() <= px(height),
                    "{case}: {send:?} in {dock:?}"
                );
                checked += 1;
                for position in wheels(dock, composer) {
                    for delta in [
                        gpui::ScrollDelta::Lines(gpui::point(0., -3.)),
                        gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-60.))),
                    ] {
                        visual.simulate_event(gpui::ScrollWheelEvent {
                            position,
                            delta,
                            ..Default::default()
                        });
                        visual.run_until_parked();
                        assert_eq!(
                            visual.debug_bounds("chat-composer").unwrap(),
                            composer,
                            "{case}: wheel {delta:?} at {position:?} moved the composer"
                        );
                        assert_eq!(
                            visual.debug_bounds("conversation-dock").unwrap(),
                            dock,
                            "{case}"
                        );
                    }
                }
                // Cards that do not fit scroll inside their own region:
                // a wheel over them reaches the approval actions.
                if approval {
                    // (Debug bounds outlive their element; read it only here.)
                    let card = visual.debug_bounds("approval-card").unwrap();
                    visual.simulate_event(gpui::ScrollWheelEvent {
                        position: card.center(),
                        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-2000.))),
                        ..Default::default()
                    });
                    visual.run_until_parked();
                    let card = visual.debug_bounds("approval-card").unwrap();
                    assert!(
                        card.bottom() <= cards.bottom() + px(0.5),
                        "{case}: {card:?} in {cards:?}"
                    );
                    assert_eq!(
                        visual.debug_bounds("chat-composer").unwrap(),
                        composer,
                        "{case}"
                    );
                }
            }
        }
        visual.simulate_keystrokes("ctrl-0");
    }
    assert_eq!(checked, 32);
}

#[gpui::test]
fn short_physical_windows_bound_long_notices_and_many_attachments(cx: &mut TestAppContext) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_zoom(1.);
        }
    }
    let _reset = Reset;
    let _caption = CaptionPreview::new();
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    for scale in [1., 1.25, 1.5, 2.] {
        set_zoom(scale);
        // Raw GPUI pixels: zoom must not enlarge the physical test window.
        visual.simulate_resize(size(gpui::px(720.), gpui::px(480.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.apply_typography(cx);
                let mut next = question_state();
                Arc::make_mut(&mut next.sessions.roster)[0].merge(&serde_json::json!({
                    "statusLine": {"contextUsedPct": 42.0, "contextWindowSize": 200000}
                }));
                next.shell.notice = format!(
                    "Model change refused: {}",
                    "The host returned a detailed explanation. ".repeat(40)
                );
                this.update_view(Arc::new(next), window, cx);
                this.unsent_mut().attachments.insert(
                    "a".into(),
                    (0..12)
                        .map(|i| {
                            (
                                format!("document-{i}.pdf"),
                                format!("/remote/document-{i}.pdf"),
                            )
                        })
                        .collect(),
                );
                this.composer.update(cx, |input, cx| {
                    input.set_value("one\ntwo\nthree\nfour", window, cx)
                });
            })
        });
        visual.run_until_parked();
        let header = workspace.read_with(&visual, |this, _| this.header_bounds);
        let dock = visual.debug_bounds("conversation-dock").unwrap();
        // A pending question keeps the agent busy: Send now is the
        // composer's trailing control.
        let send = visual.debug_bounds("composer-send-now").unwrap();
        assert!(
            header.bottom() + gpui::px(if scale < 2. { 24. } else { 0. }) <= dock.top(),
            "scale {scale}: header {header:?}, dock {dock:?}"
        );
        assert!(
            send.bottom() <= gpui::px(480.)
                && send.top() > header.bottom()
                && send.right() <= gpui::px(720.),
            "scale {scale}: send {send:?}, header {header:?}"
        );
        let before = visual.debug_bounds("chat-composer").unwrap();
        assert!(
            before.top() >= header.bottom() && before.bottom() <= gpui::px(480.),
            "scale {scale}: composer {before:?}"
        );
        let tray = visual.debug_bounds("title-island-notices").unwrap();
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: tray.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-100_000.))),
            ..Default::default()
        });
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds("chat-composer").unwrap(), before);
        let message = visual.debug_bounds("island-notice-status").unwrap();
        assert!(
            message.bottom() <= tray.bottom() + gpui::px(1.),
            "full notice can be scrolled to its end: {message:?} {tray:?}"
        );
    }
}

#[gpui::test]
fn response_actions_preserve_drafts_and_validate_worker_ownership(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("My draft", window, cx));
            this.card_action(
                "a",
                &wks_native::conversation::presentation::CardAction::FillComposer {
                    label: "Continue".into(),
                    text: "Proposed follow-up".into(),
                },
                window,
                cx,
            );
            assert_eq!(
                this.composer.read(cx).value().as_ref(),
                "My draft\nProposed follow-up"
            );
            this.card_action(
                "a",
                &wks_native::conversation::presentation::CardAction::OpenWorker {
                    label: "Unrelated".into(),
                    session_id: "b".into(),
                },
                window,
                cx,
            );
            assert!(this.local_notice.contains("not a live worker"));
        });
    });
    assert!(
        commands.try_effect().is_err(),
        "prefills do not send and unrelated workers do not open"
    );
}

#[gpui::test]
fn an_explicit_target_never_sends_to_the_default_session(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_session(Some("b".into()));
            this.composer.update(cx, |input, cx| {
                input.set_value("targeted message", window, cx)
            });
            this.update_view(Arc::new(state("a")), window, cx);
            this.send(&SendMessage, window, cx);
            assert!(this.view.sessions.selected.is_none());
        })
    });
    assert!(matches!(commands.try_effect().unwrap(),Command::Select(id) if id == "b"));
    assert!(commands.try_effect().is_err());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("b")), window, cx);
            this.composer.update(cx, |input, cx| {
                input.set_value("still targeted", window, cx)
            });
            let mut disappeared = state("a");
            disappeared.sessions.roster = Arc::new(vec![disappeared.sessions.roster[0].clone()]);
            this.update_view(Arc::new(disappeared), window, cx);
            this.send(&SendMessage, window, cx);
            assert!(!this.view.shell.connected);
            assert_eq!(this.view.selected_id(), Some("b"));
        })
    });
    assert!(commands.try_effect().is_err());
}

#[gpui::test]
fn secondary_views_preserve_drafts_and_only_request_reads(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("unsent work", window, cx));
            this.open_feature(Screen::Changes, window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "unsent work");
            this.open_feature(Screen::Session, window, cx);
            this.show_screen(Screen::Conversation, window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "unsent work");
        })
    });
    assert!(matches!(
        commands.try_effect().unwrap(),
        Command::Request(wks_native::requests::ContextRequest::Workspace(
            wks_native::requests::WorkspaceRequest::Changes { .. }
        ))
    ));
    assert!(matches!(
        commands.try_effect().unwrap(),
        Command::Request(wks_native::requests::ContextRequest::Workspace(
            wks_native::requests::WorkspaceRequest::BranchChanges { .. }
        ))
    ));
    assert!(matches!(
        commands.try_effect().unwrap(),
        Command::Request(wks_native::requests::ContextRequest::Workspace(
            wks_native::requests::WorkspaceRequest::Fetch { refresh: false, .. }
        ))
    ));
    assert!(commands.try_effect().is_err());
}

#[gpui::test]
fn attachment_receipts_preserve_new_drafts_and_other_sessions(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.unsent_mut().attachments.insert(
                "a".into(),
                vec![("screen.png".into(), "/remote/screen.png".into())],
            );
            this.composer
                .update(cx, |input, cx| input.set_value("inspect this", window, cx));
            this.send(&SendMessage, window, cx);
            this.update_view(Arc::new(state("b")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("other draft", window, cx));
            let mut next = state("b");
            next.sessions.receipt = Some(ActionReceipt {
                number: 1,
                session: "a".into(),
                action: Action::Send("[Image: /remote/screen.png]\ninspect this".into()),
                error: None,
                refusal: None,
                delivered: Default::default(),
            });
            this.update_view(Arc::new(next), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "other draft");
            assert!(!this.unsent().drafts.contains_key("a"));
            assert!(this.unsent().attachments["a"].is_empty());
        })
    });
    assert!(
        matches!(commands.try_effect().unwrap(), Command::Act { session, action:Action::Send(text) } if session == "a" && text.contains("[Image: /remote/screen.png]"))
    );
}

/// A send no longer holds the controller, so a Stop sent after it can be
/// answered first: the send's own receipt, settling later with a lower
/// number, still retires its draft and attachments (not left to be sent
/// twice), and the Stop's never takes them away while the send waits.
#[gpui::test]
fn a_send_answered_after_a_later_stop_still_clears_its_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let sent = || Action::Send("[Image: /remote/screen.png]\ninspect this".into());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.unsent_mut().attachments.insert(
                "a".into(),
                vec![("screen.png".into(), "/remote/screen.png".into())],
            );
            this.composer
                .update(cx, |input, cx| input.set_value("inspect this", window, cx));
            this.send(&SendMessage, window, cx);
            // The Stop (action 2) settles while the send (action 1) waits.
            let mut stopped = state("a");
            stopped.sessions.sending.push((1, "a".into()));
            stopped.sessions.push_receipt(ActionReceipt {
                number: 2,
                session: "a".into(),
                action: Action::Stop,
                error: None,
                refusal: None,
                delivered: Default::default(),
            });
            this.update_view(Arc::new(stopped.clone()), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "inspect this");
            assert_eq!(this.unsent().attachments["a"].len(), 1);
            // Then the send's own answer.
            let mut answered = stopped;
            answered.sessions.sending.clear();
            answered.sessions.push_receipt(ActionReceipt {
                number: 1,
                session: "a".into(),
                action: sent(),
                error: None,
                refusal: None,
                delivered: Default::default(),
            });
            this.update_view(Arc::new(answered), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "");
            assert!(this.unsent().attachments["a"].is_empty());
            assert!(!this.unsent().sent_drafts.contains_key("a"));
        })
    });
    assert!(
        matches!(commands.try_effect().unwrap(), Command::Act { session, action: Action::Send(text) } if session == "a" && text == "[Image: /remote/screen.png]\ninspect this")
    );
}

/// Two receipts settling between two reads of the view are both acted on,
/// whatever their order: the newest alone is not all there is.
#[gpui::test]
fn receipts_settling_in_one_read_are_all_acted_on(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.unsent_mut().attachments.insert(
                "a".into(),
                vec![("screen.png".into(), "/remote/screen.png".into())],
            );
            this.composer
                .update(cx, |input, cx| input.set_value("inspect this", window, cx));
            this.send(&SendMessage, window, cx);
            let mut next = state("a");
            next.sessions.push_receipt(ActionReceipt {
                number: 1,
                session: "a".into(),
                action: Action::Send("[Image: /remote/screen.png]\ninspect this".into()),
                error: None,
                refusal: None,
                delivered: Default::default(),
            });
            next.sessions.push_receipt(ActionReceipt {
                number: 2,
                session: "a".into(),
                action: Action::Stop,
                error: None,
                refusal: None,
                delivered: Default::default(),
            });
            this.update_view(Arc::new(next), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "");
            assert!(this.unsent().attachments["a"].is_empty());
        })
    });
}

#[gpui::test]
fn failed_attachment_send_keeps_original_draft_and_file(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.unsent_mut().attachments.insert(
                "a".into(),
                vec![("screen.png".into(), "/remote/screen.png".into())],
            );
            this.composer
                .update(cx, |input, cx| input.set_value("inspect this", window, cx));
            this.send(&SendMessage, window, cx);
            let mut next = state("a");
            next.sessions.receipt = Some(ActionReceipt {
                number: 1,
                session: "a".into(),
                action: Action::Send("[Image: /remote/screen.png]\ninspect this".into()),
                error: Some("Disconnected; outcome unknown".into()),
                refusal: None,
                delivered: Default::default(),
            });
            this.update_view(Arc::new(next), window, cx);
            assert_eq!(this.composer.read(cx).value().as_ref(), "inspect this");
            assert_eq!(this.unsent().attachments["a"].len(), 1);
        })
    });
}

#[gpui::test]
fn normal_text_paste_still_reaches_the_composer(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            cx.write_to_clipboard(ClipboardItem::new_string("ordinary paste".into()));
            this.composer
                .update(cx, |input, cx| input.focus(window, cx));
        })
    });
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    });
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_ref(), "ordinary paste")
    });
    assert!(commands.try_effect().is_err());
}

#[gpui::test]
fn deny_with_note_sends_the_note_and_closes_with_its_approval(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let show = |visual: &mut VisualTestContext, approval: Option<serde_json::Value>| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut view = state("a");
                Arc::make_mut(&mut view.sessions.roster)[0].approval = approval
                    .as_ref()
                    .map(wks_native::wire::dto::session::approval);
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
    };
    let bash = serde_json::json!({"toolName": "Bash", "toolInput": {"command": "rm -rf build"}});
    show(&mut visual, Some(bash.clone()));
    effects(&mut commands);
    click(&mut visual, "deny-with-note");
    // An empty note sends nothing.
    click(&mut visual, "deny-note-send");
    assert!(effects(&mut commands).is_empty());
    visual.simulate_input("clean with cargo clean instead");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    match effects(&mut commands).as_slice() {
        [
            Command::Act {
                session,
                action: Action::DenyWithNote(note, _),
            },
        ] => {
            assert_eq!(session, "a");
            assert_eq!(note, "clean with cargo clean instead");
        }
        other => panic!("expected one deny with note, got {} commands", other.len()),
    }
    workspace.read_with(&visual, |this, cx| {
        assert!(!this.extras.deny_open);
        assert_eq!(this.extras.deny_note.read(cx).value().as_ref(), "");
        assert_eq!(
            this.composer.read(cx).value().as_ref(),
            "",
            "the draft is untouched"
        );
    });
    // Opened for one approval, it closes when that approval is resolved.
    click(&mut visual, "deny-with-note");
    show(&mut visual, None);
    workspace.read_with(&visual, |this, _| assert!(!this.extras.deny_open));
}

#[gpui::test]
fn a_finished_plan_reads_as_a_plan_with_approve_and_keep_planning(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].approval = Some(
                wks_native::wire::dto::session::approval(&serde_json::json!({
                    "toolName": "ExitPlanMode",
                    "toolInput": {"plan": "## Plan\n\n1. Add the parser\n2. Wire the CLI"},
                })),
            );
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    effects(&mut commands);
    assert!(visual.debug_bounds("plan-card").is_some());
    assert!(visual.debug_bounds("plan-body").is_some());
    click(&mut visual, "plan-revise");
    visual.simulate_input("split step 1 into lexer and parser");
    click(&mut visual, "deny-note-send");
    assert!(matches!(effects(&mut commands).as_slice(),
        [Command::Act { action: Action::DenyWithNote(note, _), .. }]
            if note == "split step 1 into lexer and parser"));
    click(&mut visual, "plan-approve");
    assert!(matches!(
        effects(&mut commands).as_slice(),
        [Command::Act {
            action: Action::Approve(true, _),
            ..
        }]
    ));
}

#[gpui::test]
fn a_spent_usage_window_offers_the_other_agent_or_waiting(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let show = |visual: &mut VisualTestContext, status: serde_json::Value| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                let mut view = state("a");
                let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
                session.provider = "claude".into();
                session.cwd = "/project".into();
                session.merge(&serde_json::json!({"statusLine": status}));
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
    };
    let reset = wks_native::conversation::timing::now_ms() / 1000 + 2 * 3600 + 600;
    show(
        &mut visual,
        serde_json::json!({"fiveHourPct": 100.0, "fiveHourResetsAt": reset}),
    );
    assert!(visual.debug_bounds("limit-card").is_some());
    effects(&mut commands);
    click(&mut visual, "limit-handoff");
    // At once: the agent out of usage is not asked for anything first.
    let sent = effects(&mut commands);
    let [Command::Handoff(request)] = sent.as_slice() else {
        panic!("one switch, got {} commands", sent.len());
    };
    assert!(request.switch);
    assert_eq!(
        request.brief,
        wks_native::launch::handoff::Brief::Mechanical
    );
    assert_eq!(
        request.successor.provider,
        wks_native::kernel::Provider::Codex
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Conversation)
    });
    visual.run_until_parked();
    click(&mut visual, "limit-dismiss");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.limit_dismissed,
            Some(("a".into(), "5-hour", Some(reset)))
        );
        let now = wks_native::conversation::timing::now_ms() / 1000;
        assert!(
            this.view.sessions.roster[0].limits.exhausted(now).is_some(),
            "dismissing hides the card, not the limit"
        );
    });
}

/// The card offers the user's other signed-in Claude accounts with what each
/// has left, and goes on with one only when it is pressed.
#[gpui::test]
fn a_spent_usage_window_offers_the_other_claude_accounts(cx: &mut TestAppContext) {
    use wks_native::wire::dto::usage::usage_report;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let now = wks_native::conversation::timing::now_ms() / 1000;
    let account = |id: &str, pct: f64| {
        let window = serde_json::json!({"used_percent":{"state":"ok","value":pct},
            "resets_at":now + 7_200,"is_current":true});
        serde_json::json!({"label":id,"is_default":id == "default",
            "profiles":[{"id":id,"name":id}],"windows":{"five_hour":window}})
    };
    let accounts = [
        account("default", 100.),
        account("work", 40.),
        account("old", 100.),
    ];
    let report = serde_json::json!({"providers":[{"provider":"claude","accounts":accounts}]});
    let show = |visual: &mut VisualTestContext, provider: &str| {
        visual.update(|window, cx| {
            window.clear_debug_bounds();
            workspace.update(cx, |this, cx| {
                this.demo = false;
                let mut view = state("a");
                view.usage.settle(Some(usage_report(&report)), None);
                let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
                session.provider = provider.into();
                session.background_tasks = 1;
                session.merge(&serde_json::json!({"settings":{"profileId":"default"},
                    "statusLine":{"fiveHourPct":100.0,"fiveHourResetsAt":now + 7_200}}));
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
    };
    show(&mut visual, "claude");
    assert!(visual.debug_bounds("limit-account-left-1").is_some());
    assert!(visual.debug_bounds("limit-account-ends").is_some());
    assert!(
        visual.debug_bounds("limit-account-2").is_none(),
        "not its own"
    );
    effects(&mut commands);
    click(&mut visual, "limit-account-1");
    assert!(
        sent_actions(&mut commands).is_empty(),
        "that one is spent too"
    );
    click(&mut visual, "limit-account-0");
    let sent = sent_actions(&mut commands);
    let [action @ Action::ContinueOnAccount { name, .. }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(name, "work");
    let (method, params) = action.wire("a");
    assert_eq!(method, wks_native::kernel::methods::SESSIONS_END_AND_RESUME);
    assert_eq!(
        params,
        serde_json::json!({"sessionId":"a","profileId":"work"})
    );

    show(&mut visual, "codex");
    assert!(visual.debug_bounds("limit-card").is_some());
    assert!(
        visual.debug_bounds("limit-account-0").is_none(),
        "Claude's only"
    );
}

/// A turn the limit cut short can go on by itself at the reset, and the card
/// is gone once that has passed.
#[gpui::test]
fn a_turn_cut_short_by_a_limit_can_continue_at_the_reset(cx: &mut TestAppContext) {
    use wks_native::sessions::message_queue::Op;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let now = wks_native::conversation::timing::now_ms();
    let show = |visual: &mut VisualTestContext, resets_at: i64, row: serde_json::Value| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                let mut view = state("a");
                let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
                session.provider = "codex".into();
                session.merge(&serde_json::json!({
                    "statusLine": {"fiveHourPct": 100.0, "fiveHourResetsAt": resets_at}}));
                session.merge(&row);
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
    };
    let limit = serde_json::json!({"outcome": "limit", "at": now});
    let ahead = now / 1000 + 3_600;
    show(&mut visual, ahead, serde_json::json!({}));
    assert!(visual.debug_bounds("limit-card").is_some());
    assert!(visual.debug_bounds("limit-continue").is_none());
    show(&mut visual, ahead, serde_json::json!({"lastTurn": limit}));
    effects(&mut commands);
    click(&mut visual, "limit-continue");
    let armed = serde_json::json!({"lastTurn": limit, "queuedMessages": [],
        "continuesAt": ahead * 1000});
    show(&mut visual, ahead, armed);
    click(&mut visual, "limit-continue");
    let ops: Vec<_> = sent_actions(&mut commands);
    assert!(
        matches!(
            ops.as_slice(),
            [
                Action::Queue(Op::AtReset(true)),
                Action::Queue(Op::AtReset(false))
            ]
        ),
        "{ops:?}"
    );
    visual.update(|window, _| window.clear_debug_bounds());
    show(
        &mut visual,
        now / 1000 - 1,
        serde_json::json!({"lastTurn": limit}),
    );
    assert!(visual.debug_bounds("limit-card").is_none());
}

fn composer_draft(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) {
    let text = text.to_owned();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| {
                input.set_value(text, window, cx);
                input.focus(window, cx);
            })
        })
    });
    visual.run_until_parked();
}

fn composer_value(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    })
}

fn sent_actions(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<Action> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_effect() {
        if let Command::Act { action, .. } = command {
            out.push(action);
        }
    }
    out
}

/// A Claude stream session mid-turn, and a Claude terminal session beside it.
fn image_sessions() -> View {
    let mut next = state("a");
    let sessions = Arc::make_mut(&mut next.sessions.roster);
    sessions[0].provider = "claude".into();
    sessions[0].transport = "stream".into();
    sessions[0].mode = Some("responding".into());
    sessions[1].provider = "claude".into();
    sessions[1].transport = "pty".into();
    next
}

/// On a Claude stream (or Codex) session a small image goes as a real image
/// (`images` on sessions.sendMessage) and is only named in the text; an
/// oversize image and a PDF stay path markers; a terminal session gets
/// markers for everything; and images refuse the queue with a notice.
#[gpui::test]
fn stream_sessions_send_small_images_as_images_and_refuse_to_queue_them(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let shot = "/hub/uploads/m-1-abcdef01.png";
    let big = "/hub/uploads/m-2-abcdef01.png";
    let pdf = "/hub/uploads/m-3-abcdef01.pdf";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(image_sessions()), window, cx);
            for id in ["a", "b"] {
                this.unsent_mut().attachments.insert(
                    id.into(),
                    vec![
                        ("Screenshot.png".into(), shot.into()),
                        ("Huge.png".into(), big.into()),
                        ("brief.pdf".into(), pdf.into()),
                    ],
                );
            }
            this.unsent_mut()
                .attachment_sizes
                .insert(shot.into(), 1_000);
            this.unsent_mut().attachment_sizes.insert(
                big.into(),
                wks_native::sessions::attachments::MAX_IMAGE_BYTES + 1,
            );
            cx.notify();
        })
    });
    visual.run_until_parked();
    let text = format!("[Image attached: Screenshot.png]\n[Image: {big}]\n[PDF: {pdf}]\nlook");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.attachment_images("a"), vec![shot.to_owned()]);
        assert_eq!(this.attachment_text("a", "look"), text);
        assert!(
            this.attachment_images("b").is_empty(),
            "terminal sessions read paths"
        );
        assert_eq!(
            this.attachment_text("b", "look"),
            format!("[Image: {shot}]\n[Image: {big}]\n[PDF: {pdf}]\nlook")
        );
    });
    // Tab with images attached queues nothing and says why.
    composer_draft(&workspace, &mut visual, "look");
    visual.simulate_keystrokes("tab");
    assert!(sent_actions(&mut commands).is_empty());
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.extras.notice.contains("Images can't be queued"),
            "{}",
            this.extras.notice
        );
    });
    // The steer carries the image; send now carries it with delivery now.
    visual.simulate_keystrokes("ctrl-enter");
    visual.simulate_keystrokes("ctrl-shift-enter");
    let sent = sent_actions(&mut commands);
    assert!(
        matches!(&sent[..], [
            Action::SendImages { text: a, images: ia, now: false },
            Action::SendImages { text: b, images: ib, now: true },
        ] if *a == text && *b == text && ia == &[shot] && ib == &[shot]),
        "{sent:?}"
    );
    assert_eq!(sent[1].sent_text(), Some(text.as_str()));
}

/// Typing `/` opens the session's command menu; arrows move, Enter or Tab
/// inserts (even on a busy composer, where Tab otherwise queues), Esc shuts
/// it for that draft, and once an argument is typed Tab queues again.
#[gpui::test]
fn slash_menu_filters_inserts_and_yields_its_keys_once_closed(cx: &mut TestAppContext) {
    use wks_native::sessions::slash_commands::SlashCommand;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let command = |name: &str, insert: &str| SlashCommand {
        name: name.into(),
        insert: insert.into(),
        description: format!("{name} help"),
        ..Default::default()
    };
    let mut next = state("a");
    {
        let session = &mut Arc::make_mut(&mut next.sessions.roster)[0];
        session.mode = Some("responding".into());
        session.slash_commands = vec![
            command("compact", "/compact"),
            command("code-review", "/code-review"),
            command("review-pr", "$review-pr"),
        ];
    }
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.enter_sends = true;
            this.update_view(Arc::new(next), window, cx)
        })
    });
    visual.run_until_parked();
    composer_draft(&workspace, &mut visual, "");
    visual.simulate_input("/co");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        let rows = this.slash_menu(cx);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].insert, "/code-review");
    });
    assert!(visual.debug_bounds("slash-menu").is_some());
    assert!(visual.debug_bounds("slash-item-1").is_some());
    // Down moves through the rows; Enter inserts instead of sending.
    visual.simulate_keystrokes("down");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(composer_value(&workspace, &mut visual), "/code-review ");
    assert!(
        sent_actions(&mut commands).is_empty(),
        "Enter picked, never sent"
    );
    workspace.read_with(&visual, |this, cx| assert!(this.slash_menu(cx).is_empty()));
    // Up from the first row wraps to the last; Tab inserts on a busy composer.
    composer_draft(&workspace, &mut visual, "");
    visual.simulate_input("/");
    visual.simulate_keystrokes("up");
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    assert_eq!(composer_value(&workspace, &mut visual), "$review-pr ");
    assert!(
        sent_actions(&mut commands).is_empty(),
        "Tab picked, never queued"
    );
    // An argument closes the menu: Tab queues the draft again.
    visual.simulate_input("now");
    assert_eq!(composer_value(&workspace, &mut visual), "$review-pr now");
    visual.simulate_keystrokes("tab");
    let queued = sent_actions(&mut commands);
    assert!(
        matches!(
            &queued[..],
            [Action::Queue(wks_native::sessions::message_queue::Op::Add(text))] if text == "$review-pr now"
        ),
        "{queued:?}"
    );
    // Esc shuts it for this draft; typing reopens it.
    composer_draft(&workspace, &mut visual, "");
    visual.simulate_input("/comp");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| assert!(this.slash_menu(cx).is_empty()));
    assert_eq!(composer_value(&workspace, &mut visual), "/comp");
    visual.simulate_input("a");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| assert_eq!(this.slash_menu(cx).len(), 1));
    // A dismissal belongs to its session: another session's Esc on the
    // same draft leaves this menu open.
    workspace.update(&mut visual, |this, cx| {
        this.extras.slash_dismissed = Some(("b".into(), "/compa".into()));
        assert_eq!(this.slash_menu(cx).len(), 1);
    });
    // A click inserts too.
    let item = visual.debug_bounds("slash-item-0").unwrap();
    visual.simulate_click(item.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    assert_eq!(composer_value(&workspace, &mut visual), "/compact ");
    // A draft that already is the command: Enter sends it rather than
    // adding a space (Tab would still insert).
    composer_draft(&workspace, &mut visual, "");
    visual.simulate_input("/compact");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| assert_eq!(this.slash_menu(cx).len(), 1));
    visual.simulate_keystrokes("enter");
    let sent = sent_actions(&mut commands);
    assert!(
        matches!(&sent[..], [Action::Send(text)] if text == "/compact"),
        "{sent:?}"
    );
}

/// A session with more `/` entries than the menu shows at once: built-ins,
/// two skills and two MCP servers' prompts, listed last by the catalog.
fn slash_catalog_view() -> View {
    use wks_native::sessions::slash_commands::SlashCommand;
    let entry = |name: &str, kind: &str, description: &str| SlashCommand {
        name: name.into(),
        insert: format!("/{name}"),
        description: description.into(),
        kind: kind.into(),
    };
    let mut commands: Vec<SlashCommand> = [
        "add-dir", "agents", "clear", "compact", "config", "context", "cost", "doctor", "help",
        "init", "memory", "model", "review", "status",
    ]
    .iter()
    .map(|name| entry(name, "command", "A built-in command"))
    .collect();
    commands.push(entry("code-review", "skill", "Review the current diff"));
    commands.push(entry("dataviz", "skill", "Charts"));
    commands.push(entry(
        "mcp__demo__greet",
        "command",
        "Greet someone by name",
    ));
    commands.push(entry("mcp__github__review-pr", "command", ""));
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].slash_commands = commands;
    view
}

fn slash_highlighted(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) -> usize {
    workspace.read_with(visual, |this, cx| {
        let rows = this.slash_menu(cx).len();
        this.slash_highlight(rows, cx)
    })
}

fn inside(inner: gpui::Bounds<gpui::Pixels>, outer: gpui::Bounds<gpui::Pixels>) -> bool {
    inner.top() >= outer.top() - px(0.5) && inner.bottom() <= outer.bottom() + px(0.5)
}

/// A bare `/` lists every entry by section and scrolls past eight rows:
/// arrows keep the highlighted row in view (wrapping included), MCP
/// servers below the first screen get a jump link, and picking a prompt
/// still inserts its invocable name.
#[gpui::test]
fn slash_menu_scrolls_to_the_highlight_and_jumps_to_mcp_prompts(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(slash_catalog_view()), window, cx)
        })
    });
    visual.run_until_parked();
    composer_draft(&workspace, &mut visual, "");
    visual.simulate_input("/");
    visual.run_until_parked();
    let rows = workspace.read_with(&visual, |this, cx| this.slash_menu(cx));
    assert_eq!(rows.len(), 18, "nothing is cut off");
    assert_eq!(rows[16].insert, "/mcp__demo__greet");
    assert!(visual.debug_bounds("slash-section-0").is_some());
    let list = visual.debug_bounds("slash-menu-list").unwrap();
    assert!(
        list.size.height <= px(8. * 28.) + px(0.5),
        "eight rows, then it scrolls: {list:?}"
    );
    // Rows well below the fold are not drawn until the list nears them.
    assert!(visual.debug_bounds("slash-item-17").is_none());
    assert!(visual.debug_bounds("slash-section-16").is_none());
    assert!(visual.debug_bounds("slash-mcp-jumps").is_some());
    // Down to the last row: the list follows it.
    for _ in 0..17 {
        visual.simulate_keystrokes("down");
    }
    visual.run_until_parked();
    assert_eq!(slash_highlighted(&workspace, &mut visual), 17);
    let list = visual.debug_bounds("slash-menu-list").unwrap();
    assert!(inside(visual.debug_bounds("slash-item-17").unwrap(), list));
    assert!(visual.debug_bounds("slash-section-14").is_some(), "Skills");
    // Wrapping back to the top brings the first row back.
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    assert_eq!(slash_highlighted(&workspace, &mut visual), 0);
    assert!(inside(visual.debug_bounds("slash-item-0").unwrap(), list));
    // And up from the top wraps to the bottom again.
    visual.simulate_keystrokes("up");
    visual.run_until_parked();
    assert!(inside(visual.debug_bounds("slash-item-17").unwrap(), list));
    // The jump link highlights the server's first prompt and shows it.
    let jump = visual.debug_bounds("slash-jump-demo").unwrap();
    visual.simulate_click(jump.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    assert_eq!(slash_highlighted(&workspace, &mut visual), 16);
    assert!(inside(visual.debug_bounds("slash-item-16").unwrap(), list));
    // With its section's label.
    let label = visual.debug_bounds("slash-section-16").expect("MCP: demo");
    assert!(inside(label, list), "{label:?} in {list:?}");
    // The row reads `demo: greet`; Tab inserts what the CLI invokes.
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    assert_eq!(
        composer_value(&workspace, &mut visual),
        "/mcp__demo__greet "
    );
    // A new draft starts at the top of its own (ranked, unsectioned) list.
    composer_draft(&workspace, &mut visual, "");
    visual.simulate_input("/gre");
    visual.run_until_parked();
    let rows = workspace.read_with(&visual, |this, cx| this.slash_menu(cx));
    assert_eq!(rows[0].insert, "/mcp__demo__greet");
    assert_eq!(rows[0].label(), "demo: greet");
    let offset = workspace.read_with(&visual, |this, _| this.extras.slash_scroll.offset());
    assert_eq!(offset.y, px(0.));
    composer_draft(&workspace, &mut visual, "");
    visual.simulate_input("/demo");
    visual.run_until_parked();
    let rows = workspace.read_with(&visual, |this, cx| this.slash_menu(cx));
    assert_eq!(rows.len(), 1);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(
        composer_value(&workspace, &mut visual),
        "/mcp__demo__greet "
    );
}

/// A session's `/` catalog: `commands` built-ins, then two prompts from
/// the `demo` MCP server.
fn slash_view_with_mcp_after(commands: usize) -> View {
    use wks_native::sessions::slash_commands::SlashCommand;
    let entry = |name: String| SlashCommand {
        insert: format!("/{name}"),
        name,
        description: String::new(),
        kind: "command".into(),
    };
    let mut rows: Vec<SlashCommand> = (0..commands)
        .map(|ix| entry(format!("cmd{ix:02}")))
        .collect();
    rows.push(entry("mcp__demo__greet".into()));
    rows.push(entry("mcp__demo__wave".into()));
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].slash_commands = rows;
    view
}

/// An MCP server gets a jump link exactly when its first prompt is not
/// wholly on the list's first screen: its own section label counts, and so
/// does the height the list actually has (not just the eight-row cap).
#[gpui::test]
fn slash_jump_links_follow_what_the_first_screen_shows(cx: &mut TestAppContext) {
    use super::super::sessions::slash::SlashLayout;
    // Six built-ins push the demo prompt's row (under its label) just past
    // eight rows' height; five leave it whole on screen.
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    // (Five first: the test window keeps bounds of what is no longer drawn.)
    for (commands, jump) in [(5, false), (6, true)] {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(slash_view_with_mcp_after(commands)), window, cx)
            })
        });
        visual.run_until_parked();
        composer_draft(&workspace, &mut visual, "");
        visual.simulate_input("/");
        visual.run_until_parked();
        let list = visual.debug_bounds("slash-menu-list").unwrap();
        assert!(
            list.size.height >= px(8. * 28.) - px(0.5),
            "{commands}: {list:?}"
        );
        assert_eq!(
            visual.debug_bounds("slash-jump-demo").is_some(),
            jump,
            "{commands} built-ins"
        );
        let row = visual.debug_bounds(format!("slash-item-{commands}").leak());
        let whole = row.is_some_and(|row| inside(row, list));
        assert_eq!(whole, !jump, "{commands}: {row:?} in {list:?}");
        composer_draft(&workspace, &mut visual, "");
    }
    // A shorter list hides rows the cap would show.
    let sections = [(0, "Commands".to_owned()), (3, "MCP: demo".to_owned())];
    let layout = SlashLayout::new(5, &sections);
    assert!(layout.on_first_screen(3, px(224.)));
    assert!(!layout.on_first_screen(3, px(3. * 28.)));
    assert!(layout.on_first_screen(2, px(3. * 28. + 20.)));
}

/// `/` on a long catalog draws only the rows near the list's scroll, and
/// moving the highlight across it still brings each row into view.
#[gpui::test]
fn slash_menu_draws_only_the_rows_near_its_scroll(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    let view = slash_view_with_mcp_after(300);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    composer_draft(&workspace, &mut visual, "");
    visual.simulate_input("/");
    visual.run_until_parked();
    let rows = workspace.read_with(&visual, |this, cx| this.slash_menu(cx).len());
    assert_eq!(rows, 302);
    let drawn = |visual: &mut VisualTestContext, range: std::ops::Range<usize>| {
        range
            .filter(|ix| {
                visual
                    .debug_bounds(format!("slash-item-{ix}").leak())
                    .is_some()
            })
            .count()
    };
    let first = drawn(&mut visual, 0..rows);
    assert!(first > 8 && first < 20, "{first} rows drawn of {rows}");
    let list = visual.debug_bounds("slash-menu-list").unwrap();
    // Up from the top wraps to the last row: it is drawn and in view.
    visual.simulate_keystrokes("up");
    visual.run_until_parked();
    assert_eq!(slash_highlighted(&workspace, &mut visual), rows - 1);
    let last = visual.debug_bounds(format!("slash-item-{}", rows - 1).leak());
    assert!(
        last.is_some_and(|b| inside(b, list)),
        "{last:?} in {list:?}"
    );
    // The jump link reaches the server's prompts at the far end too.
    assert!(visual.debug_bounds("slash-jump-demo").is_some());
    // Wheel scrolling draws the rows it reaches (the window follows).
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    assert_eq!(slash_highlighted(&workspace, &mut visual), 0);
    assert!(inside(visual.debug_bounds("slash-item-0").unwrap(), list));
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: list.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-28. * 100.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let offset = workspace.read_with(&visual, |this, _| this.extras.slash_scroll.offset());
    assert!(offset.y < px(-28. * 90.), "{offset:?}");
    let row = (f32::from(-offset.y) / f32::from(px(28.))) as usize;
    let near = drawn(&mut visual, row.saturating_sub(2)..row + 6);
    assert!(
        near >= 6,
        "the rows at the new scroll are drawn: {near} near {row}"
    );
}

/// Beside a question set (the dock's tallest card) in a short window the
/// menu has less room than its two-row floor: the floor and the jump links
/// yield, so the dock never climbs into the title's rows (at most one menu
/// row comes out of the readable strip of transcript under them).
#[gpui::test]
fn slash_menu_beside_a_tall_question_card_keeps_the_title_reserve(cx: &mut TestAppContext) {
    slash_menu_beside_a_tall_question_card(cx);
}

/// The same under the custom caption Windows draws, whose nudge of the
/// title capsule once fed its own measured width back in by half a pixel a
/// frame, so the window never settled.
#[gpui::test]
fn slash_menu_beside_a_tall_question_card_settles_under_the_caption(cx: &mut TestAppContext) {
    let _caption = CaptionPreview::new();
    slash_menu_beside_a_tall_question_card(cx);
}

fn slash_menu_beside_a_tall_question_card(cx: &mut TestAppContext) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_zoom(1.);
        }
    }
    let _reset = Reset;
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = slash_catalog_view();
    let options: Vec<_> = (0..6)
        .map(|ix| serde_json::json!({"label": format!("Option {ix}"), "description": "A choice that needs a line of its own to explain itself"}))
        .collect();
    Arc::make_mut(&mut view.sessions.roster)[0].questions = Some(
        wks_native::wire::dto::session::question_set(&serde_json::json!([
            {"question": "Which way should the migration go?", "options": options}
        ])),
    );
    let view = Arc::new(view);
    let mut tight = 0;
    for zoom_steps in [0, 2] {
        for _ in 0..zoom_steps {
            visual.simulate_keystrokes("ctrl-=");
        }
        for (width, height) in [(720., 480.), (860., 520.), (1000., 560.)] {
            visual.simulate_resize(size(px(width), px(height)));
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| this.update_view(view.clone(), window, cx))
            });
            composer_draft(&workspace, &mut visual, "");
            let case = format!("{width}x{height} zoom+{zoom_steps}");
            let shut = visual.debug_bounds("conversation-dock").unwrap();
            visual.simulate_input("/");
            visual.run_until_parked();
            assert!(visual.debug_bounds("slash-menu").is_some(), "{case}");
            let dock = visual.debug_bounds("conversation-dock").unwrap();
            let title = px(104.);
            assert!(
                dock.top() >= title.min(shut.top()) - px(0.5),
                "{case}: the dock reaches {:?} over the title's {title:?}",
                dock.top()
            );
            let list = visual.debug_bounds("slash-menu-list").unwrap();
            if list.size.height < px(2. * 28.) - px(0.5) {
                tight += 1;
            }
            composer_draft(&workspace, &mut visual, "");
        }
        visual.simulate_keystrokes("ctrl-0");
    }
    assert!(tight >= 1, "some window is tighter than the two-row floor");
}

/// Opening the `/` menu never takes room from the dock's cards: the
/// approval card keeps its height and its actions stay whole, above the
/// composer, while the menu caps (and scrolls) its own list instead.
#[gpui::test]
fn slash_menu_never_squeezes_the_approval_cards_actions(cx: &mut TestAppContext) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_zoom(1.);
        }
    }
    let _reset = Reset;
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = slash_catalog_view();
    Arc::make_mut(&mut view.sessions.roster)[0].approval = Some(
        wks_native::wire::dto::session::approval(&serde_json::json!({
            "toolName": "Bash", "toolInput": {"command": "cargo test"}
        })),
    );
    let view = Arc::new(view);
    let mut whole = 0;
    for zoom_steps in [0, 2] {
        for _ in 0..zoom_steps {
            visual.simulate_keystrokes("ctrl-=");
        }
        for (width, height) in [(1000., 700.), (860., 560.), (720., 480.), (1600., 900.)] {
            visual.simulate_resize(size(px(width), px(height)));
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| this.update_view(view.clone(), window, cx))
            });
            composer_draft(&workspace, &mut visual, "");
            let case = format!("{width}x{height} zoom+{zoom_steps}");
            let measure = |visual: &mut VisualTestContext| {
                let cards = visual.debug_bounds("conversation-dock-cards").unwrap();
                let buttons = ["approve", "deny"].map(|b| visual.debug_bounds(b).unwrap());
                let fits = buttons.iter().all(|b| inside(*b, cards));
                (cards, buttons, fits)
            };
            let (shut, _, fit_shut) = measure(&mut visual);
            let dock_shut = visual.debug_bounds("conversation-dock").unwrap();
            visual.simulate_input("/");
            visual.run_until_parked();
            assert!(visual.debug_bounds("slash-menu").is_some(), "{case}");
            let (open, buttons, fit_open) = measure(&mut visual);
            // The menu never pushes the dock into the title's reserve (the
            // one `dock_cards_budget` keeps), unless it was there already.
            let dock = visual.debug_bounds("conversation-dock").unwrap();
            let reserve = px(104.) + gpui::px(24.);
            assert!(
                dock.top() >= reserve.min(dock_shut.top()) - px(0.5),
                "{case}: the dock reaches {:?} over the reserve {reserve:?}",
                dock.top()
            );
            assert!(
                (open.size.height - shut.size.height).abs() <= px(1.5),
                "{case}: the menu took the cards' room: {shut:?} -> {open:?}"
            );
            assert_eq!(fit_open, fit_shut, "{case}: {buttons:?} in {open:?}");
            let composer = visual.debug_bounds("chat-composer").unwrap();
            let list = visual.debug_bounds("slash-menu-list").unwrap();
            assert!(
                !fit_open || buttons.iter().all(|b| b.bottom() <= composer.top()),
                "{case}: the menu covers the actions"
            );
            assert!(
                list.top() >= open.bottom(),
                "{case}: {list:?} under {open:?}"
            );
            assert!(
                list.size.height >= px(28.) - px(0.5),
                "{case}: the menu keeps a row: {list:?}"
            );
            if fit_open {
                whole += 1;
                // The approval stays whole however far the menu scrolls.
                for _ in 0..12 {
                    visual.simulate_keystrokes("down");
                }
                visual.run_until_parked();
                let (_, buttons, fits) = measure(&mut visual);
                assert!(fits, "{case}: {buttons:?}");
            }
            composer_draft(&workspace, &mut visual, "");
        }
        visual.simulate_keystrokes("ctrl-0");
    }
    assert!(whole >= 4, "the actions fit in most windows: {whole}");
}

/// Text typed onto a draft while its send waits for the hub stays once the
/// send is answered, without the sent message: Enter then sends only what
/// was added, never the sent message a second time.
#[gpui::test]
fn text_typed_onto_a_waiting_send_keeps_only_what_was_added(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    send_and_wait(&workspace, &mut visual, "hi");
    super::kept_sessions::type_on(&workspace, &mut visual, " and more");
    assert_eq!(answered(&workspace, &mut visual, "hi"), "and more");
    assert!(
        matches!(commands.try_effect().unwrap(), Command::Act { action: Action::Send(text), .. } if text == "hi")
    );
}

/// Session "a" sends `text`, and the hub has not answered yet.
fn send_and_wait(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("a")), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
            this.send(&SendMessage, window, cx);
            let mut waiting = state("a");
            waiting.sessions.sending.push((1, "a".into()));
            this.update_view(Arc::new(waiting), window, cx);
            this.composer
                .update(cx, |input, cx| input.focus(window, cx));
        })
    });
    visual.run_until_parked();
}

/// The hub takes the send of `text`: what the composer holds then.
fn answered(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) -> String {
    let mut answered = state("a");
    answered.sessions.push_receipt(ActionReceipt {
        number: 1,
        session: "a".into(),
        action: Action::Send(text.into()),
        error: None,
        refusal: None,
        delivered: Default::default(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(answered), window, cx)
        })
    });
    visual.run_until_parked();
    workspace.read_with(visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    })
}

/// The same words typed again after the draft are a message of their own:
/// they stay once the send is answered.
#[gpui::test]
fn the_sent_words_typed_again_while_it_waits_stay(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    send_and_wait(&workspace, &mut visual, "yes");
    super::kept_sessions::type_on(&workspace, &mut visual, " yes");
    assert_eq!(answered(&workspace, &mut visual, "yes"), "yes");
}

/// A waiting "go" replaced by a message that happens to start with it is
/// not "go" with something added: every character of it stays, pasted over
/// the draft or typed after clearing it.
#[gpui::test]
fn a_new_message_starting_like_the_waiting_one_stays_whole(cx: &mut TestAppContext) {
    for pasted in [true, false] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        send_and_wait(&workspace, &mut visual, "go");
        visual.simulate_keystrokes("secondary-a");
        visual.run_until_parked();
        if pasted {
            visual.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string("google it".into()))
            });
            visual.simulate_keystrokes("secondary-v");
        } else {
            visual.simulate_keystrokes("backspace");
            visual.run_until_parked();
            for key in "google it".chars() {
                visual.simulate_input(&key.to_string());
                visual.run_until_parked();
            }
        }
        visual.run_until_parked();
        workspace.read_with(&visual, |this, cx| {
            assert_eq!(this.composer.read(cx).value(), "google it", "{pasted}");
        });
        assert_eq!(
            answered(&workspace, &mut visual, "go"),
            "google it",
            "{pasted}"
        );
    }
}

/// "a" with a plan waiting.
fn plan_state() -> View {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].approval = Some(
        wks_native::wire::dto::session::approval(&serde_json::json!({
            "toolName": "ExitPlanMode",
            "toolInput": {"plan": "1. Add the parser\n2. Wire the CLI"},
        })),
    );
    view
}

#[gpui::test]
fn a_message_while_a_plan_waits_keeps_planning_and_never_approves(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let draft = |visual: &mut VisualTestContext, text: &str| {
        let text = text.to_owned();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.composer
                    .update(cx, |c, cx| c.set_value(text, window, cx));
                this.composer.update(cx, |c, cx| c.focus(window, cx));
            })
        });
        visual.run_until_parked();
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(plan_state()), window, cx);
            this.unsent_mut()
                .quotes
                .insert("a".into(), vec!["Wire the CLI".into()]);
        })
    });
    draft(&mut visual, "not yet, tests first");
    effects(&mut commands);
    assert!(visual.debug_bounds("composer-send-now").is_none());
    let kept = |sent: Vec<Command>| match sent.as_slice() {
        [
            Command::Act {
                session,
                action: Action::DenyWithNote(note, _),
            },
        ] => {
            assert_eq!(session.as_str(), "a");
            note.clone()
        }
        other => panic!("expected one refusal with a note, got {}", other.len()),
    };
    // The button and the send key do the same, the quote included.
    click(&mut visual, "composer-keep-planning");
    let note = kept(effects(&mut commands));
    assert_eq!(note, "> Wire the CLI\n\nnot yet, tests first");
    // Refused, it stays, and the send key does the same; taken, it goes.
    let answer = |visual: &mut VisualTestContext, number: u64, error: Option<&str>| {
        let mut view = plan_state();
        let card = view.sessions.roster[0].card();
        view.sessions.receipt = Some(ActionReceipt {
            number,
            session: "a".into(),
            action: Action::DenyWithNote(note.clone(), card),
            error: error.map(str::to_owned),
            refusal: None,
            delivered: Default::default(),
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
        workspace.read_with(visual, |this, cx| {
            let quotes = this.unsent().quotes.get("a").map_or(0, Vec::len);
            (this.composer.read(cx).value().to_string(), quotes)
        })
    };
    assert_eq!(
        answer(&mut visual, 1, Some("Disconnected")),
        ("not yet, tests first".to_owned(), 1)
    );
    // The click took the focus.
    draft(&mut visual, "not yet, tests first");
    effects(&mut commands);
    visual.simulate_keystrokes("ctrl-enter");
    assert_eq!(kept(effects(&mut commands)), note);
    assert_eq!(answer(&mut visual, 2, None), (String::new(), 0));
    effects(&mut commands);

    // More than a note can hold is said, not cut or sent.
    draft(&mut visual, &"x".repeat(4001));
    click(&mut visual, "composer-keep-planning");
    assert!(effects(&mut commands).is_empty());
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().len(), 4001)
    });
}
