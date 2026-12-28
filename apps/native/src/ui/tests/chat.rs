//! Chat rendering: Markdown, links, selection, tool cards, timestamps and wakes.
use super::*;
use crate::ui::fleet::fleet_card;
use crate::ui::workspace::file_viewer;

/// Clicks `selector` 20px in, at `y` from its top (centered when `None`),
/// until `done`; a selector a debounced parse has not drawn yet is waited for.
fn click_until(
    visual: &mut VisualTestContext,
    y: Option<gpui::Pixels>,
    selector: &'static str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..100 {
        let Some(bounds) = visual.debug_bounds(selector) else {
            visual.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(20));
            continue;
        };
        let y = y.unwrap_or(bounds.size.height / 2.);
        visual.simulate_click(
            bounds.origin + gpui::point(px(20.), y),
            gpui::Modifiers::default(),
        );
        visual.run_until_parked();
        if done(visual) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("{selector} never responded to a click");
}

#[gpui::test]
fn chat_markdown_follows_the_appearance_syntax_theme(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    for appearance in Appearance::ALL {
        visual.update(|window, cx| {
            configure_theme(appearance, Some(window), cx);
            assert_eq!(
                *gpui_component::Theme::global(cx).highlight_theme,
                *syntax::highlight_theme(appearance)
            );
            workspace.update(cx, |this, cx| {
                this.appearance = appearance;
                let mut view = state("a");
                view.conversation.transcript.snapshot(ConversationSnapshot {
                    seq: 1,
                    first_seq: 1,
                    items: vec![Item {
                        kind: "assistant_text".into(),
                        text: "## Plan\n\n**Bold** and *italic* with `src/main.rs`.\n\n\
                                   - one\n1. two\n\n---\n\n```rust\nfn main() {}\n```\n\n```\nplain\n```"
                            .into(),
                        ..Default::default()
                    }],
                });
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("markdown-inline-live:a:0-0").is_some());
    }
    assert_ne!(
        syntax::highlight_theme(Appearance::Dark),
        syntax::highlight_theme(Appearance::Nord)
    );
}

/// Selection runs from where the drag started to the pointer in reading
/// order. The vendored TextView once selected the rectangle between the
/// two points, so a backward drag up and to the right took in the line
/// above from the start column, text the pointer never reached.
#[gpui::test]
fn chat_selection_follows_the_drag_in_reading_order(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            view.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 1,
                first_seq: 1,
                items: vec![Item {
                    kind: "assistant_text".into(),
                    text: "alpha beta gamma delta\n\nepsilon zeta eta theta".into(),
                    ..Default::default()
                }],
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("markdown-inline-live:a:0-0")
        .expect("assistant markdown");
    // The test text system is monospaced: every glyph is 0.6em wide.
    let font = workspace.read_with(&visual, |this, _| this.settings.text_size as f32);
    let (char_width, line_height) = (font * 0.6, font * 1.6);
    // Just right of the boundary before character `col`.
    let first =
        |col: f32| bounds.origin + gpui::point(px((col + 0.1) * char_width), px(line_height / 2.));
    let second = |col: f32| {
        gpui::point(
            bounds.left() + px((col + 0.1) * char_width),
            bounds.bottom() - px(line_height / 2.),
        )
    };
    let mut copy = |from: gpui::Point<gpui::Pixels>, to: gpui::Point<gpui::Pixels>| {
        let away = bounds.bottom_right() + gpui::point(px(0.), px(40.));
        visual.simulate_click(away, gpui::Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_down(from, gpui::MouseButton::Left, gpui::Modifiers::default());
        visual.simulate_mouse_move(
            to,
            Some(gpui::MouseButton::Left),
            gpui::Modifiers::default(),
        );
        visual.run_until_parked();
        visual.simulate_mouse_up(to, gpui::MouseButton::Left, gpui::Modifiers::default());
        visual.run_until_parked();
        visual.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
        visual.simulate_keystrokes("secondary-c");
        visual.run_until_parked();
        visual
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    };
    // Backward within a line, and its forward twin.
    assert_eq!(copy(first(16.), first(6.)), "beta gamma");
    assert_eq!(copy(first(6.), first(16.)), "beta gamma");
    // Backward up and to the right across paragraphs: from "zeta" back
    // to "gamma". Neither "beta" above nor "zeta" below is reached.
    for copied in [copy(second(8.), first(11.)), copy(first(11.), second(8.))] {
        assert!(
            copied.starts_with("gamma delta") && copied.ends_with("epsilon"),
            "{copied:?}"
        );
        assert!(
            !copied.contains("ta gamma") && !copied.contains("zet"),
            "{copied:?}"
        );
    }
    // Backward up and to the left: "beta" through "epsilon zeta".
    let copied = copy(second(12.), first(6.));
    assert!(
        copied.starts_with("beta gamma delta") && copied.ends_with("epsilon zeta"),
        "{copied:?}"
    );
}

#[gpui::test]
fn bare_paths_in_chat_text_and_code_open_as_files(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // Each message starts with its path, at the left edge of its row.
    let cases = [
        (
            "src/ui/chat.rs:42 changed",
            Some(("/fixture/repo/src/ui/chat.rs", Some(42))),
        ),
        (
            "`package.json` too",
            Some(("/fixture/repo/package.json", None)),
        ),
        (
            "assets/logo.png is new",
            Some(("/fixture/repo/assets/logo.png", None)),
        ),
        ("no paths here, just words", None),
    ];
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/fixture/repo".into();
            view.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 1,
                first_seq: 1,
                items: cases
                    .iter()
                    .map(|(text, _)| Item {
                        kind: "assistant_text".into(),
                        text: (*text).into(),
                        ..Default::default()
                    })
                    .collect(),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    for (row, (text, expected)) in cases.into_iter().enumerate() {
        let key = format!("markdown-inline-live:a:{row}-0").leak();
        let bounds = visual
            .debug_bounds(key)
            .unwrap_or_else(|| panic!("{text:?} renders as its own message"));
        visual.simulate_click(
            bounds.origin + gpui::point(px(12.), bounds.size.height / 2.),
            gpui::Modifiers::default(),
        );
        visual.run_until_parked();
        let previews: Vec<_> = std::iter::from_fn(|| commands.try_effect().ok())
            .filter_map(|command| match command {
                Command::Request(wks_native::requests::ContextRequest::Workspace(
                    wks_native::requests::WorkspaceRequest::FilePreview { target, .. },
                )) => Some((target.path, target.line)),
                _ => None,
            })
            .collect();
        let expected: Vec<_> = expected
            .map(|(path, line)| (path.to_owned(), line))
            .into_iter()
            .collect();
        assert_eq!(previews, expected, "{text:?}");
    }
}

#[gpui::test]
fn a_streaming_message_links_its_latest_text(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let show = |text: &'static str| {
        let workspace = workspace.clone();
        move |window: &mut Window, cx: &mut App| {
            workspace.update(cx, |this, cx| {
                let mut view = state("a");
                Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/fixture/repo".into();
                view.conversation.transcript.snapshot(ConversationSnapshot {
                    seq: 1,
                    first_seq: 1,
                    items: vec![Item {
                        kind: "assistant_text".into(),
                        text: text.into(),
                        ..Default::default()
                    }],
                });
                this.update_view(Arc::new(view), window, cx);
            })
        }
    };
    visual.update(show("src/old.rs is first"));
    visual.run_until_parked();
    // The same message grows in place (a streaming reply). Its text view
    // reparses on a wall-clock throttle that the test clock cannot advance.
    visual.update(show("src/new.rs replaced it"));
    visual.run_until_parked();
    std::thread::sleep(std::time::Duration::from_millis(200));
    visual.run_until_parked();
    let bounds = visual.debug_bounds("markdown-inline-live:a:0-0").unwrap();
    visual.simulate_click(
        bounds.origin + gpui::point(px(12.), bounds.size.height / 2.),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    let previews: Vec<_> = std::iter::from_fn(|| commands.try_effect().ok())
        .filter_map(|command| match command {
            Command::Request(wks_native::requests::ContextRequest::Workspace(
                wks_native::requests::WorkspaceRequest::FilePreview { target, .. },
            )) => Some(target.path),
            _ => None,
        })
        .collect();
    assert_eq!(previews, ["/fixture/repo/src/new.rs"]);
}

#[gpui::test]
fn locations_in_tool_output_open_in_the_tool_working_directory(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let items = vec![
        Item {
            kind: "tool_use".into(),
            id: "fail-1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command":"cargo build", "cwd":"/fixture/crate"}),
            ..Default::default()
        },
        Item {
            kind: "tool_result".into(),
            tool_use_id: "fail-1".into(),
            is_error: true,
            content: "src/main.rs:3:5 mismatched types\n".into(),
            ..Default::default()
        },
    ];
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/fixture/repo".into();
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 2,
        first_seq: 1,
        items,
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    // Failed calls open their details; the output's first line is the location.
    let output = visual
        .debug_bounds("tool-block-text")
        .expect("expanded tool output");
    visual.simulate_click(
        output.origin + gpui::point(px(24.), px(20.)),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    let previews: Vec<_> = std::iter::from_fn(|| commands.try_effect().ok())
        .filter_map(|command| match command {
            Command::Request(wks_native::requests::ContextRequest::Workspace(
                wks_native::requests::WorkspaceRequest::FilePreview { target, .. },
            )) => Some((target.path, target.line, target.column)),
            _ => None,
        })
        .collect();
    assert_eq!(
        previews,
        [("/fixture/crate/src/main.rs".to_owned(), Some(3), Some(5))]
    );
}

#[gpui::test]
fn hovering_a_path_names_it_and_right_click_offers_a_menu(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/fixture/repo".into();
            view.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 1,
                first_seq: 1,
                items: vec![Item {
                    kind: "assistant_text".into(),
                    text: "src/ui/chat.rs:42 changed".into(),
                    ..Default::default()
                }],
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    let message = visual.debug_bounds("markdown-inline-live:a:0-0").unwrap();
    let on_path = message.origin + gpui::point(px(12.), message.size.height / 2.);
    // GPUI never clears a frame's debug bounds, so "gone" is read from state.
    let menu_open = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, _| this.links.menu.is_some())
    };
    let hovered = |visual: &mut VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            this.links
                .hovered
                .as_ref()
                .and_then(|(_, link)| wks_native::conversation::links::describe(link))
        })
    };
    // Hover: the status names the resolved location.
    visual.simulate_mouse_move(on_path, None, gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        hovered(&mut visual).as_deref(),
        Some("/fixture/repo/src/ui/chat.rs:42")
    );
    assert!(visual.debug_bounds("link-status").is_some());
    // Leaving the text clears it.
    visual.simulate_mouse_move(
        message.origin + gpui::point(message.size.width + px(40.), -px(40.)),
        None,
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    assert_eq!(hovered(&mut visual), None);
    // Right-click: a menu, and no file opened.
    visual.simulate_mouse_down(
        on_path,
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.simulate_mouse_up(
        on_path,
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(menu_open(&mut visual), "right-click opens the menu");
    assert!(visual.debug_bounds("link-menu").is_some());
    assert!(
        !std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::Request(wks_native::requests::ContextRequest::Workspace(
                wks_native::requests::WorkspaceRequest::FilePreview { .. }
            ))
        )),
        "a right-click never opens the file"
    );
    // The fixture path is not on this computer: no system actions.
    assert!(visual.debug_bounds("link-menu-open-default").is_none());
    let copy = visual.debug_bounds("link-menu-copy-location").unwrap();
    visual.simulate_click(copy.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual
            .read_from_clipboard()
            .and_then(|c| c.text())
            .as_deref(),
        Some("/fixture/repo/src/ui/chat.rs:42")
    );
    assert!(!menu_open(&mut visual), "an action closes the menu");
    // Open from the menu requests the preview; clicking away just closes.
    visual.simulate_mouse_down(
        on_path,
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.simulate_mouse_up(
        on_path,
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    let open = visual.debug_bounds("link-menu-open").unwrap();
    visual.simulate_click(open.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::Request(wks_native::requests::ContextRequest::Workspace(
                wks_native::requests::WorkspaceRequest::FilePreview { .. }
            ))
        ))
    );
    visual.simulate_mouse_down(
        on_path,
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.simulate_mouse_up(
        on_path,
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!menu_open(&mut visual), "Esc closes it");
    visual.simulate_mouse_down(
        on_path,
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.simulate_mouse_up(
        on_path,
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    visual.simulate_click(
        message.origin + gpui::point(message.size.width / 2., message.size.height + px(80.)),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(!menu_open(&mut visual), "clicking away closes it");
    assert!(
        !std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::Request(wks_native::requests::ContextRequest::Workspace(
                wks_native::requests::WorkspaceRequest::FilePreview { .. }
            ))
        )),
        "the click that closes the menu opens nothing"
    );
}

#[gpui::test]
fn commit_hashes_open_changes_and_references_open_the_linked_repository(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let show = |linked: bool| {
        let workspace = workspace.clone();
        move |window: &mut Window, cx: &mut App| {
            workspace.update(cx, |this, cx| {
                let mut view = state("a");
                let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
                session.cwd = "/fixture/repo".into();
                session.pull_request = linked.then(|| {
                    wks_native::workspace::pull_requests::Link::parse(&serde_json::json!({
                        "url": "https://github.com/o/r/pull/3",
                        "provider": "github",
                        "repo": "o/r",
                        "number": 3
                    }))
                    .unwrap()
                });
                view.conversation.transcript.snapshot(ConversationSnapshot {
                    seq: 1,
                    first_seq: 1,
                    items: ["9a1b2c3 fixed it", "#42 tracks it"]
                        .into_iter()
                        .map(|text| Item {
                            kind: "assistant_text".into(),
                            text: text.into(),
                            ..Default::default()
                        })
                        .collect(),
                });
                this.update_view(Arc::new(view), window, cx);
            })
        }
    };
    let click_row = |visual: &mut VisualTestContext, row: usize| {
        let key = format!("markdown-inline-live:a:{row}-0").leak();
        let bounds = visual.debug_bounds(key).unwrap();
        visual.simulate_click(
            bounds.origin + gpui::point(px(10.), bounds.size.height / 2.),
            gpui::Modifiers::default(),
        );
        visual.run_until_parked();
    };
    // Without a linked pull request, a reference says what it needs.
    visual.update(show(false));
    visual.run_until_parked();
    click_row(&mut visual, 1);
    assert_eq!(visual.opened_url(), None);
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.notice.contains("#42"), "{}", this.extras.notice)
    });
    // With one, it opens in that repository.
    visual.update(show(true));
    visual.run_until_parked();
    click_row(&mut visual, 1);
    assert_eq!(
        visual.opened_url().as_deref(),
        Some("https://github.com/o/r/issues/42")
    );
    // A commit opens Changes on the commit list, reading its patch.
    click_row(&mut visual, 0);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Changes);
        assert_eq!(this.review.commit.as_deref(), Some("9a1b2c3"));
    });
    assert!(
        std::iter::from_fn(|| commands.try_effect().ok()).any(|c| matches!(
            c,
            Command::Request(wks_native::requests::ContextRequest::Workspace(wks_native::requests::WorkspaceRequest::CommitDiff { ref hash, .. }))
                if hash == "9a1b2c3"
        )),
        "the commit's patch is requested"
    );
}

#[gpui::test]
fn markdown_file_link_requests_preview_and_shows_the_result(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/fixture/repo".into();
            view.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 1,
                first_seq: 1,
                items: vec![Item {
                    kind: "assistant_text".into(),
                    text: "[Open README](docs/README.md:12)".into(),
                    ..Default::default()
                }],
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("markdown-inline-live:a:0-0")
        .expect("native inline file link");
    let start = bounds.origin + gpui::point(px(2.), bounds.size.height / 2.);
    let end = bounds.origin + gpui::point(px(90.), bounds.size.height / 2.);
    visual.simulate_mouse_down(start, gpui::MouseButton::Left, gpui::Modifiers::default());
    visual.simulate_mouse_move(
        end,
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    visual.simulate_mouse_up(end, gpui::MouseButton::Left, gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(
        commands.try_effect().is_err(),
        "selecting a link must not open it"
    );
    visual.simulate_click(
        bounds.origin + gpui::point(px(25.), bounds.size.height / 2.),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    let request = commands.try_effect().expect("file click issues a request");
    let Command::Request(wks_native::requests::ContextRequest::Workspace(
        wks_native::requests::WorkspaceRequest::FilePreview { session, target },
    )) = request
    else {
        panic!("file click must request a native preview");
    };
    assert_eq!(session, "a");
    assert_eq!(target.path, "/fixture/repo/docs/README.md");
    assert_eq!(target.line, Some(12));
    let preview = |loading: bool, error: Option<&str>, number: u64| {
        let (session, target, workspace) = (session.clone(), target.clone(), workspace.clone());
        let error = error.map(str::to_owned);
        move |window: &mut Window, cx: &mut App| {
            workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                view.put_request(wks_native::requests::RequestState {
                    request: wks_native::requests::WorkspaceRequest::FilePreview { session, target }.into(),
                    number, loading, error,
                    value: Arc::new(serde_json::json!({"contents":(1..=40).map(|i| format!("line {i}\n")).collect::<String>(),"size":290})),
                });
                this.update_view(Arc::new(view), window, cx);
            })
        }
    };
    visual.update(preview(true, None, 1));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("file-viewer").is_some(),
        "loading opens the sheet"
    );
    assert!(visual.debug_bounds("file-viewer-text").is_none());
    visual.update(preview(false, None, 1));
    visual.run_until_parked();
    assert!(visual.debug_bounds("file-viewer-title").is_some());
    assert!(visual.debug_bounds("file-viewer-text").is_some());
    let (text, cursor) = workspace.read_with(&visual, |this, cx| {
        let pane = this.file_viewer().unwrap().read(cx);
        assert_eq!(
            pane.mode(),
            file_viewer::Mode::Source,
            "a line anchor opens a Markdown file's source at that line"
        );
        let editor = pane.editor().unwrap().read(cx);
        (editor.value().to_string(), editor.cursor_position())
    });
    assert!(text.starts_with("line 1\n"));
    assert_eq!(cursor.line, 11, "line anchors place the cursor on line 12");
    // Editable: typing changes the editor only. Nothing reaches the
    // hub until Save.
    visual.simulate_input("typed");
    visual.run_until_parked();
    let pane = pane_of(&workspace, &visual);
    pane.read_with(&visual, |pane, cx| {
        let value = pane.editor().unwrap().read(cx).value().to_string();
        assert_ne!(value, text);
        assert!(value.contains("typed"));
        assert!(pane.dirty());
    });
    assert!(commands.try_effect().is_err(), "typing sent nothing");
    // Restoring the loaded text leaves nothing unsaved.
    visual.update(|window, cx| {
        let editor = pane.read(cx).editor().unwrap().clone();
        editor.update(cx, |e, cx| e.set_value(text.clone(), window, cx));
    });
    visual.run_until_parked();
    assert!(!pane.read_with(&visual, |p, _| p.dirty()));
    // Wheel over the sheet never scrolls the conversation underneath.
    let top = |this: &Workspace| {
        let top = this.list.logical_scroll_top();
        (top.item_ix, top.offset_in_item)
    };
    let before = workspace.read_with(&visual, |this, _| top(this));
    let sheet = visual.debug_bounds("file-viewer-text").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: sheet.center(),
        delta: gpui::ScrollDelta::Lines(gpui::point(0., -3.)),
        ..Default::default()
    });
    visual.run_until_parked();
    assert_eq!(workspace.read_with(&visual, |this, _| top(this)), before);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.file_viewer().is_none(), "Esc closes the viewer")
    });
    // Later view updates never rebuild a dismissed viewer or take focus.
    visual.update(preview(false, None, 1));
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.file_viewer().is_none());
    });
    // A failed read stays visible as a message inside the sheet.
    visual.update(preview(
        false,
        Some("No file at this path on the session's machine."),
        2,
    ));
    visual.run_until_parked();
    assert!(visual.debug_bounds("file-viewer-error").is_some());
    settle(&mut visual);
    let close = visual.debug_bounds("file-viewer-close").unwrap();
    visual.simulate_click(close.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.file_viewer().is_none(),
            "close button closes the viewer"
        )
    });
}

#[gpui::test]
fn chat_links_route_web_refused_and_image_targets(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/fixture/repo".into();
            view.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 3,
                first_seq: 1,
                items: [
                    "[Docs site](https://example.com/docs)",
                    "[Mail the team](mailto:team@example.com)",
                    "![Screenshot](out/shot.png)",
                ]
                .into_iter()
                .map(|text| Item {
                    kind: "assistant_text".into(),
                    text: text.into(),
                    ..Default::default()
                })
                .collect(),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    // TextView parses Markdown behind a real-time debounce the test
    // executor does not drive, so retry each click within a bounded wait.
    let platform = cx.clone();
    click_until(&mut visual, None, "markdown-inline-live:a:0-0", |_| {
        platform.opened_url().is_some()
    });
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/docs"));
    assert!(commands.try_effect().is_err(), "web links never read files");
    let notice = workspace.clone();
    click_until(&mut visual, None, "markdown-inline-live:a:1-0", |visual| {
        notice.read_with(visual, |this, _| !this.extras.notice.is_empty())
    });
    workspace.read_with(&visual, |this, _| {
        assert!(
            this.extras.notice.contains("mailto"),
            "refusals are visible"
        )
    });
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/docs"));
    assert!(commands.try_effect().is_err());
    // The image is a label, not a client-side load, and opens the viewer.
    let mut request = None;
    click_until(&mut visual, None, "markdown-inline-live:a:2-0", |_| {
        request = commands.try_effect().ok();
        request.is_some()
    });
    let Some(Command::Request(wks_native::requests::ContextRequest::Workspace(
        wks_native::requests::WorkspaceRequest::FilePreview { session, target },
    ))) = request
    else {
        panic!("image click must request a native preview");
    };
    assert_eq!(target.path, "/fixture/repo/out/shot.png");
    assert_eq!(
        target.kind,
        wks_native::conversation::links::FileKind::Image
    );
    let png = {
        use base64::Engine;
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(64, 32)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: wks_native::requests::WorkspaceRequest::FilePreview { session, target }
                    .into(),
                number: 1,
                loading: false,
                error: None,
                value: Arc::new(serde_json::json!({"png":png,"width":64,"height":32,"size":120})),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("file-viewer-image").is_some());
    // Backdrop click closes it. Under an app-drawn caption (Windows) the
    // backdrop starts below the caption strip, so aim inside its bounds.
    let backdrop = visual.debug_bounds("file-viewer-backdrop").unwrap();
    visual.simulate_click(
        backdrop.origin + gpui::point(px(4.), px(4.)),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert!(this.file_viewer().is_none()));
}

// Desktop parity (HtmlResponseCard footer): trusted card actions are one
// compact row of outlined buttons that wraps inside the card when narrow,
// not a full-width stack, and still do what they say.
#[gpui::test]
fn html_card_actions_are_a_compact_wrapping_row(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1000.)));
    let raw = serde_json::json!({
        "v": 1, "title": "Review complete", "fallback": "Ready for review",
        "bodyHtml": "<p>Ready</p>",
        "actions": [
            {"kind": "fill_composer", "label": "Continue", "text": "Carry on"},
            {"kind": "view_diff", "label": "main.rs", "path": "src/main.rs"},
            {"kind": "open_worker", "label": "Worker 1", "sessionId": "b"},
        ],
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            view.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 1,
                first_seq: 1,
                items: vec![Item {
                    kind: "assistant_text".into(),
                    text: format!("```wks-html-card\n{raw}\n```"),
                    ..Default::default()
                }],
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    let actions = |visual: &mut VisualTestContext| {
        (0..3)
            .map(|i| {
                visual
                    .debug_bounds(Box::leak(
                        format!("card-action-live:a:0-0-{i}").into_boxed_str(),
                    ))
                    .unwrap_or_else(|| panic!("card action {i} not rendered"))
            })
            .collect::<Vec<_>>()
    };
    let wide = actions(&mut visual);
    for (i, bounds) in wide.iter().enumerate() {
        assert_eq!(
            bounds.top(),
            wide[0].top(),
            "action {i} left the row: {wide:?}"
        );
        assert!(
            bounds.size.height < px(40.),
            "action {i} is not compact: {bounds:?}"
        );
        assert!(
            bounds.size.width < px(300.),
            "action {i} spans the card: {bounds:?}"
        );
    }
    assert!(wide[0].right() < wide[1].left() && wide[1].right() < wide[2].left());

    visual.simulate_resize(size(px(720.), px(1000.)));
    visual.run_until_parked();
    let card = visual.debug_bounds("html-card-live:a:0-0").unwrap();
    for (i, bounds) in actions(&mut visual).iter().enumerate() {
        assert!(
            bounds.right() <= px(720.),
            "action {i} spilled past the window: {bounds:?}"
        );
        assert!(
            bounds.left() >= card.left(),
            "action {i} left its card: {bounds:?}"
        );
    }

    let prefill = actions(&mut visual)[0].center();
    visual.simulate_click(prefill, gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_ref(), "Carry on");
    });
}

#[gpui::test]
fn html_card_links_route_from_raw_fence_through_sanitizer(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // Tall enough that every card is laid out at once.
    visual.simulate_resize(size(px(1000.), px(1600.)));
    let card = |body: &str| {
        let raw = serde_json::json!({"v":1,"title":"Card","fallback":"Fallback","bodyHtml":body});
        format!("```wks-html-card\n{raw}\n```")
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/fixture/repo".into();
            view.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 5,
                first_seq: 1,
                items: [
                    card("<p><a href='https://example.com/docs?a=1&amp;b=&quot;2&quot;' onclick='x()'>Web docs</a></p>"),
                    card("<p><a href='src/long.rs#L150'>HTML source</a></p>"),
                    card("<p><img src='out/shot.png' alt='HTML image' onerror='x()'></p>"),
                    card("<p><a href='javascript:alert(1)'>Script link</a> <a href='mailto:a@b.c'>Mail</a></p>"),
                    card("<p><img src='https://example.com/x.png' alt='Remote image'>Remote</p>"),
                ]
                .into_iter()
                .map(|text| Item {
                    kind: "assistant_text".into(),
                    text,
                    ..Default::default()
                })
                .collect(),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    // TextView parses HTML behind a real-time debounce; retry clicks.
    let platform = cx.clone();
    click_until(&mut visual, Some(px(8.)), "html-card-live:a:0-0", |_| {
        platform.opened_url().is_some()
    });
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/docs?a=1&b=%222%22"),
        "the web destination survives sanitizing and both HTML parses (then URL-normalized)"
    );
    assert!(commands.try_effect().is_err(), "web links never read files");
    let mut request = None;
    click_until(&mut visual, Some(px(8.)), "html-card-live:a:1-0", |_| {
        request = commands.try_effect().ok();
        request.is_some()
    });
    let Some(Command::Request(wks_native::requests::ContextRequest::Workspace(
        wks_native::requests::WorkspaceRequest::FilePreview { session, target },
    ))) = request
    else {
        panic!("an HTML file link must request a native preview");
    };
    assert_eq!(session, "a");
    assert_eq!(target.path, "/fixture/repo/src/long.rs");
    assert_eq!(target.line, Some(150));
    let mut request = None;
    click_until(&mut visual, Some(px(8.)), "html-card-live:a:2-0", |_| {
        request = commands.try_effect().ok();
        request.is_some()
    });
    let Some(Command::Request(wks_native::requests::ContextRequest::Workspace(
        wks_native::requests::WorkspaceRequest::FilePreview { target, .. },
    ))) = request
    else {
        panic!("an HTML image must request a native preview");
    };
    assert_eq!(target.path, "/fixture/repo/out/shot.png");
    assert_eq!(
        target.kind,
        wks_native::conversation::links::FileKind::Image
    );
    // Refused schemes and remote images were dropped by the sanitizer:
    // nothing opens, nothing is requested, and no router refusal ran.
    for card in ["html-card-live:a:3-0", "html-card-live:a:4-0"] {
        for _ in 0..25 {
            let Some(bounds) = visual.debug_bounds(card) else {
                visual.run_until_parked();
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            };
            visual.simulate_click(
                bounds.origin + gpui::point(px(20.), px(8.)),
                gpui::Modifiers::default(),
            );
            visual.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/docs?a=1&b=%222%22")
    );
    assert!(commands.try_effect().is_err());
    workspace.read_with(&visual, |this, _| assert!(this.extras.notice.is_empty()));
}

#[gpui::test]
fn long_transcript_only_builds_visible_rows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = state("a");
    let mut transcript = Transcript::default();
    transcript.snapshot(ConversationSnapshot {
        seq: 2000,
        first_seq: 1,
        items: (0..2000)
            .map(|i| Item {
                kind: "assistant_text".into(),
                text: format!("Message {i}\n\nA paragraph in a long transcript."),
                ..Default::default()
            })
            .collect(),
    });
    view.conversation.transcript = transcript;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    visual.simulate_resize(size(px(900.), px(650.)));
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        let rendered = this.rendered_rows.borrow().len();
        assert!(
            rendered > 0 && rendered < 100,
            "constructed {rendered} of 2000 rows"
        );
    });
}

#[gpui::test]
fn consecutive_tools_group_expand_and_keep_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 3,
        first_seq: 1,
        items: (0..3)
            .map(|i| Item {
                kind: "tool_use".into(),
                id: format!("call-{i}"),
                name: "Read".into(),
                input: serde_json::json!({"file_path":format!("src/file-{i}.rs")}),
                ..Default::default()
            })
            .collect(),
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("keep my draft", window, cx));
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("tool-activity-group").is_some());
    // Work cards open with one-line steps; the header collapses them.
    assert!(visual.debug_bounds("tool-toggle-0").is_some());
    let open = visual
        .debug_bounds("last-transcript-row")
        .unwrap()
        .size
        .height;
    let toggle = visual.debug_bounds("work-card-toggle").unwrap();
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("last-transcript-row")
            .unwrap()
            .size
            .height
            < open
    );
    let toggle = visual.debug_bounds("work-card-toggle").unwrap();
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    let tool = visual.debug_bounds("tool-toggle-0").unwrap();
    visual.simulate_click(tool.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.composer.read(cx).value().as_ref(), "keep my draft");
        assert_eq!(this.tool_expansion.get("call:call-0"), Some(&true));
    });
    assert!(commands.try_effect().is_err());
}

/// Simplified chat: a turn's work is one line that says how long it took,
/// whatever splits it, and opens into the cards the normal view shows.
#[gpui::test]
fn simplified_chat_folds_a_turns_work_behind_one_line(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(1600.)));
    let item = |minute: i64, value: serde_json::Value| {
        let mut item: Item = serde_json::from_value(value).unwrap();
        let time = chrono::DateTime::from_timestamp(1_790_000_000 + minute * 60, 0).unwrap();
        item.timestamp = Some(time.to_rfc3339());
        item
    };
    let call = |minute, id: &str, name: &str| {
        item(
            minute,
            serde_json::json!({"kind":"tool_use","id":id,"name":name,
                "input":{"file_path":format!("src/{id}.rs"),"description":"Look","prompt":"Look into it."}}),
        )
    };
    let result = |minute, id: &str| {
        item(
            minute,
            serde_json::json!({"kind":"tool_result","tool_use_id":id,"content":"ok"}),
        )
    };
    let says = |minute, text: &str| {
        item(
            minute,
            serde_json::json!({"kind":"assistant_text","text":text}),
        )
    };
    let mut items = vec![
        item(
            0,
            serde_json::json!({"kind":"user_message","text":"Fix it"}),
        ),
        says(0, "I will look first."),
        call(1, "one", "Read"),
        result(1, "one"),
        says(1, "Now the second file."),
        call(2, "two", "Read"),
        result(2, "two"),
        call(3, "sub", "Agent"),
        result(4, "sub"),
        says(4, "All done."),
    ];
    let view = |items: &[Item]| {
        let mut view = state("a");
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: items.len() as u64,
            first_seq: 1,
            items: items.to_vec(),
        });
        view
    };
    let show = |visual: &mut VisualTestContext, view: View, simple: bool| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.settings.simplified_chat = simple;
                this.update_view(Arc::new(view), window, cx);
                this.remeasure_chat();
                window.clear_debug_bounds();
                cx.notify();
            })
        });
        visual.run_until_parked();
    };
    let repaint = |visual: &mut VisualTestContext| {
        visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        visual.run_until_parked();
    };
    let cards = ["tool-activity-group", "orchestration-card"];
    show(&mut visual, view(&items), false);
    assert!(visual.debug_bounds("work-line").is_none());
    let normal = cards.map(|card| visual.debug_bounds(card).expect(card).size);

    show(&mut visual, view(&items), true);
    let line = visual.debug_bounds("work-line:Worked for 4 min").unwrap();
    assert!(visual.debug_bounds("work-line-arrow").is_some());
    assert!(line.size.height < px(40.));
    for card in cards {
        assert!(visual.debug_bounds(card).is_none(), "{card} is folded");
    }
    // The question, the line and the reply are all there is.
    let last = visual.debug_bounds("last-transcript-row").unwrap();
    assert!(last.top() - line.bottom() < px(16.), "{line:?} {last:?}");
    visual.simulate_click(line.center(), gpui::Modifiers::default());
    repaint(&mut visual);
    for (card, size) in cards.into_iter().zip(normal) {
        assert_eq!(visual.debug_bounds(card).expect(card).size, size, "{card}");
    }
    // An earlier page of the same turn, or more of it, leaves it open.
    items.insert(1, call(0, "zero", "Read"));
    show(&mut visual, view(&items), true);
    assert!(visual.debug_bounds("tool-activity-group").is_some());
    let line = visual.debug_bounds("work-line").unwrap();
    visual.simulate_click(line.center(), gpui::Modifiers::default());
    repaint(&mut visual);
    assert!(visual.debug_bounds("tool-activity-group").is_none());

    // At work the time grows; waiting on an answer it stands still.
    items.truncate(4);
    let mut working = view(&items);
    working.shell.connected = true;
    Arc::make_mut(&mut working.sessions.roster)[0].mode = Some("responding".into());
    assert!(working.sessions.roster[0].working());
    show(&mut visual, working.clone(), true);
    assert!(visual.debug_bounds("work-line-working").is_some());
    Arc::make_mut(&mut working.sessions.roster)[0].approval =
        Some(wks_native::wire::dto::session::approval(
            &serde_json::json!({"toolName":"Bash","toolInput":{"command":"ls"}}),
        ));
    show(&mut visual, working, true);
    assert!(visual.debug_bounds("work-line-working").is_none());
    assert!(visual.debug_bounds("work-line:Worked for 1 min").is_some());
    assert!(visual.debug_bounds("approval-card").is_some());
}

/// A plain reply says how long it took too, on a line that opens nothing.
#[gpui::test]
fn a_plain_reply_has_a_line_that_does_not_open(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    let items: Vec<Item> = serde_json::from_value(serde_json::json!([
        {"kind":"user_message","text":"Is it on?","timestamp":"2026-01-01T10:00:00Z"},
        {"kind":"assistant_text","text":"Yes.","timestamp":"2026-01-01T10:02:00Z"}
    ]))
    .unwrap();
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 2,
        first_seq: 1,
        items,
    });
    for simplified in [false, true] {
        let view = Arc::new(view.clone());
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.settings.simplified_chat = simplified;
                this.update_view(view, window, cx);
                this.remeasure_chat();
                window.clear_debug_bounds();
                cx.notify();
            })
        });
        visual.run_until_parked();
        let line = visual.debug_bounds("work-line:Worked for 2 min");
        assert_eq!(line.is_some(), simplified);
    }
    assert!(visual.debug_bounds("work-line-arrow").is_none());
    let line = visual.debug_bounds("work-line").unwrap();
    visual.simulate_click(line.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| assert!(this.chat.open.is_empty()));
}

/// A subagent that waits on you shows through the fold; one at work does not.
#[gpui::test]
fn a_subagent_that_needs_you_stays_in_view(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    let items: Vec<Item> = serde_json::from_value(serde_json::json!([
        {"kind":"user_message","text":"Go"},
        {"kind":"tool_use","id":"sub","name":"Agent","input":{"description":"Look","prompt":"Look into it."}},
        {"kind":"assistant_text","text":"It is on its way."}
    ]))
    .unwrap();
    for (status, shown) in [("running", false), ("waiting_approval", true)] {
        let mut view = state("a");
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 3,
            first_seq: 1,
            items: items.clone(),
        });
        Arc::make_mut(&mut view.sessions.roster)[0].merge(&serde_json::json!({
            "subagents":[{"id":"x","toolUseId":"sub","description":"Look","status":status}]
        }));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.settings.simplified_chat = true;
                this.update_view(Arc::new(view), window, cx);
                window.clear_debug_bounds();
                cx.notify();
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("work-line").is_some());
        let card = visual.debug_bounds("orchestration-card");
        assert_eq!(card.is_some(), shown, "{status}");
    }
}

#[gpui::test]
fn orchestration_calls_use_the_work_card_shell(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 1,
        first_seq: 1,
        items: vec![Item {
            kind: "tool_use".into(),
            id: "skill-0".into(),
            name: "Skill".into(),
            input: serde_json::json!({"skill":"review"}),
            ..Default::default()
        }],
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let card = visual.debug_bounds("orchestration-card").unwrap();
    let toggle = visual.debug_bounds("tool-toggle-0").unwrap();
    assert!(visual.debug_bounds("tool-activity-group").is_none());
    // The header row spans the card, inset only by its border.
    assert!(toggle.size.width + px(4.) >= card.size.width);
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.tool_expansion.get("call:skill-0"), Some(&true));
    });
}

#[gpui::test]
fn message_timestamps_are_below_user_assistant_and_tool_content(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    for role in ["user_message", "assistant_text", "tool_use"] {
        let mut view = state("a");
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![Item {
                kind: role.into(),
                text: "A message to timestamp".into(),
                id: "timestamped".into(),
                name: "Read".into(),
                input: serde_json::json!({"file_path":"src/main.rs"}),
                ..Default::default()
            }],
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
        let footer = visual.debug_bounds("message-timestamp-footer").unwrap();
        let row = visual.debug_bounds("last-transcript-row").unwrap();
        assert!(footer.top() > row.top() + row.size.height / 2.);
    }
}

#[gpui::test]
fn tool_cards_expand_without_sending_and_code_languages_are_highlighted(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 2,
        first_seq: 1,
        items: vec![
            Item {
                kind: "tool_use".into(),
                id: "call".into(),
                name: "Bash".into(),
                input: serde_json::json!({"command":"printf hello"}),
                ..Default::default()
            },
            Item {
                kind: "tool_result".into(),
                tool_use_id: "call".into(),
                content: "hello".into(),
                ..Default::default()
            },
        ],
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let collapsed = visual.debug_bounds("last-transcript-row").unwrap();
    let toggle = visual.debug_bounds("tool-toggle-0").unwrap();
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("last-transcript-row")
            .unwrap()
            .size
            .height
            > collapsed.size.height
    );
    assert!(commands.try_effect().is_err());
    let toggle = visual.debug_bounds("tool-toggle-0").unwrap();
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual
            .debug_bounds("last-transcript-row")
            .unwrap()
            .size
            .height,
        collapsed.size.height
    );
    for (language, code) in [
        ("rust", "fn main() { let count = 42; }"),
        ("typescript", "const count: number = 42;"),
        ("diff", "@@ -1 +1 @@\n-old\n+new\n"),
    ] {
        let mut highlighter = gpui_component::highlighter::SyntaxHighlighter::new(language);
        highlighter.update(None, &gpui_component::input::Rope::from_str(code));
        let styles = highlighter.styles(
            &(0..code.len()),
            &gpui_component::highlighter::HighlightTheme::default_dark(),
        );
        assert!(
            !styles.is_empty(),
            "{language} must have real syntax highlighting"
        );
    }
}

#[gpui::test]
fn open_tool_cards_survive_reseeds_and_late_results(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let call = Item {
        kind: "tool_use".into(),
        id: "stable-call".into(),
        name: "Bash".into(),
        input: serde_json::json!({"command":"cargo test"}),
        ..Default::default()
    };
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 1,
        first_seq: 1,
        items: vec![call.clone()],
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let closed_height = visual
        .debug_bounds("last-transcript-row")
        .unwrap()
        .size
        .height;
    let toggle = visual.debug_bounds("tool-toggle-0").unwrap();
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    for _ in 0..3 {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                view.conversation.transcript.snapshot(ConversationSnapshot {
                    seq: 3,
                    first_seq: 1,
                    items: vec![
                        Item {
                            kind: "assistant_text".into(),
                            text: "Running the checks.".into(),
                            ..Default::default()
                        },
                        call.clone(),
                        Item {
                            kind: "tool_result".into(),
                            tool_use_id: "stable-call".into(),
                            content: "All tests passed".into(),
                            ..Default::default()
                        },
                    ],
                });
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("last-transcript-row")
                .unwrap()
                .size
                .height
                > closed_height
        );
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.tool_expansion.get("call:stable-call"), Some(&true))
        });
    }
    // A deliberate collapse must also survive the next server snapshot.
    let toggle = visual.debug_bounds("tool-toggle-0").unwrap();
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.conversation.transcript.snapshot(ConversationSnapshot {
                seq: 1,
                first_seq: 1,
                items: vec![call],
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.tool_expansion.get("call:stable-call"), Some(&false))
    });
    assert_eq!(
        visual
            .debug_bounds("last-transcript-row")
            .unwrap()
            .size
            .height,
        closed_height
    );
}

#[gpui::test]
fn structured_results_render_in_assistant_and_completion_messages(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _updates) = fixture(cx);
    for text in [
        "Done\n```wks-result\n{\"merged\":true,\"caveats\":[\"Not checked\"],\"customField\":{\"count\":2}}\n```",
        "[fleet] Worker finished:\n- Builder (session:b, cwd /repo) — last reply: Done\n\nStructured result — Builder (session:b):\n{\"ok\":true}",
        "```wks-result\ninvalid JSON\n```",
    ] {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut view = state("a");
                view.conversation.transcript.snapshot(ConversationSnapshot {
                    seq: 1,
                    first_seq: 1,
                    items: vec![Item {
                        kind: if text.starts_with("[fleet]") {
                            "user_message"
                        } else {
                            "assistant_text"
                        }
                        .into(),
                        text: text.into(),
                        ..Default::default()
                    }],
                });
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("structured-result-card").is_some());
    }
}

fn fleet_wake_view(wake: &str, approval: bool) -> View {
    let mut view = state("manager");
    let mut sessions = fleet_sessions();
    if approval {
        sessions[2].approval = Some(wks_native::wire::dto::session::approval(
            &serde_json::json!({"toolName":"Bash"}),
        ));
    }
    view.sessions.roster = Arc::new(sessions);
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 2,
        first_seq: 1,
        items: vec![
            Item {
                kind: "user_message".into(),
                text: "Keep going with the plan.".into(),
                ..Default::default()
            },
            Item {
                kind: "user_message".into(),
                text: wake.into(),
                timestamp: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            },
        ],
    });
    view
}

const BLOCKED_WAKE: &str = "[supervisor] An agent is now blocked on a decision:\n- Native editor · terminal · Git (session:worker-1, approval)\nRun a /supervise pass now.";

#[gpui::test]
fn fleet_wakes_render_as_named_worker_cards_not_user_bubbles(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(fleet_wake_view(BLOCKED_WAKE, true)), window, cx);
            this.composer
                .update(cx, |input, cx| input.set_value("My draft", window, cx));
            let fleet = wks_native::conversation::presentation::fleet(BLOCKED_WAKE).unwrap();
            // Named for the worker, not "You", and never its raw UUID.
            assert_eq!(this.fleet_title(&fleet), "Native editor · terminal · Git");
        })
    });
    visual.run_until_parked();
    let card = visual.debug_bounds("fleet-card").unwrap();
    let column = visual.debug_bounds("chat-content-column").unwrap();
    // A full-width card, not a right-aligned 85% user bubble.
    assert!(card.size.width >= column.size.width - px(8.));
    assert!(visual.debug_bounds("fleet-card-status").is_some());
    let header = visual.debug_bounds("fleet-card-header").unwrap();
    assert!(header.size.height <= px(56.), "header {:?}", header.size);
    // Compact icon actions, not wide text buttons.
    let open = visual.debug_bounds("fleet-entry-open-0").unwrap();
    let reply = visual.debug_bounds("fleet-entry-reply-0").unwrap();
    assert!(open.size.width <= px(32.) && reply.size.width <= px(32.));
    // The whole single-worker card stays compact.
    assert!(card.size.height <= px(140.), "card {:?}", card.size);
    // Approval vs resolved follows the live session.
    let status = |this: &Workspace| {
        let fleet = wks_native::conversation::presentation::fleet(BLOCKED_WAKE).unwrap();
        let live = this
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == "worker-1");
        fleet_card::entry_status(fleet.kind, &fleet.entries[0], live, this.palette()).0
    };
    workspace.read_with(&visual, |this, _| {
        assert_eq!(status(this), "Needs approval")
    });
    // A watch for a moment is no crossed threshold; a number is.
    workspace.read_with(&visual, |this, _| {
        for (what, want) in [
            ("finished its turn", "Finished"),
            ("waiting for approval; arm another watch", "Waiting"),
            ("ended; this watch is over", "Ended"),
            ("tokens 1,000 ≥ 900", "Threshold crossed"),
        ] {
            let wake = format!("[fleet] A threshold you asked to be told about has been crossed:\n- Worker (session:worker-1, cwd /p) — crossed: {what}");
            let fleet = wks_native::conversation::presentation::fleet(&wake).unwrap();
            let got = fleet_card::entry_status(fleet.kind, &fleet.entries[0], None, this.palette());
            assert_eq!(got.0, want);
        }
    });
    // Open selects the direct worker; Reply keeps the draft.
    visual.simulate_click(open.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(matches!(next_effect(&mut commands), Some(Command::Select(id)) if id == "worker-1"));
    visual.simulate_click(reply.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.composer.read(cx).value().as_ref(),
            "My draft\nRe: session:worker-1 (Native editor · terminal · Git) — "
        );
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(fleet_wake_view(BLOCKED_WAKE, false)), window, cx);
            assert_eq!(status(this), "Resolved");
        })
    });
    // The original wake is a secondary disclosure.
    visual.run_until_parked();
    let toggle = visual.debug_bounds("fleet-toggle-Original wake").unwrap();
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(this.chat.open.values().any(|open| *open));
    });
    // Toggled closed by mouse, the chip keeps no "still on" accent ring;
    // reached by keyboard it shows one.
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert!(!this.chat.open.values().any(|open| *open));
    });
    let toggle = visual.debug_bounds("fleet-toggle-Original wake").unwrap();
    assert!(!accent_border(&workspace, &mut visual, toggle));
    visual.simulate_keystrokes("tab shift-tab");
    visual.run_until_parked();
    assert!(accent_border(&workspace, &mut visual, toggle));
}

#[gpui::test]
fn multi_worker_wakes_share_a_title_and_guard_foreign_sessions(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _) = fixture(cx);
    let wake = "[fleet] Worker finished:\n- Native controls (session:worker-2, cwd /home/u/.workspacer/worktrees/workspacer/native-controls-projects-codex) — last reply: Done\n- Someone else's (session:foreign, cwd /x) — FAILED: API failed\nReview each.";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = fleet_wake_view(wake, false);
            let sessions = Arc::make_mut(&mut view.sessions.roster);
            sessions.push(Session {
                id: "foreign".into(),
                parent_session_id: "another-manager".into(),
                ..Default::default()
            });
            this.update_view(Arc::new(view), window, cx);
            let fleet = wks_native::conversation::presentation::fleet(wake).unwrap();
            assert_eq!(this.fleet_title(&fleet), "2 sessions");
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("fleet-entry-status-0").is_some());
    assert!(visual.debug_bounds("fleet-entry-status-1").is_some());
    assert!(visual.debug_bounds("fleet-card-status").is_none());
    // Another manager's worker cannot be opened from this conversation.
    let foreign = visual.debug_bounds("fleet-entry-open-1").unwrap();
    visual.simulate_click(foreign.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(next_effect(&mut commands).is_none());
    let own = visual.debug_bounds("fleet-entry-open-0").unwrap();
    visual.simulate_click(own.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(matches!(next_effect(&mut commands), Some(Command::Select(id)) if id == "worker-2"));
}

/// The hub's update about a linked pull request is Workspacer's card, not a
/// "You" bubble: it opens the pull request and collapses a long comment.
#[gpui::test]
fn link_updates_render_as_workspacer_cards_not_user_bubbles(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    let long = "  > word\n".repeat(20);
    let text = format!(
        "[pull request] New review comments on acme/app #12 https://github.com/acme/app/pull/12 (3 new):\n\n- src/a.rs:3 (thread T1)\n  rev:\n  > Rename it\n  sam:\n{long}\n- src/b.rs:9 (thr\n  … (more in the pull_request tool)\n\nRead the full threads."
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(fleet_wake_view(&text, false)), window, cx)
        })
    });
    visual.run_until_parked();
    let card = visual.debug_bounds("link-update-card").unwrap();
    let column = visual.debug_bounds("chat-content-column").unwrap();
    assert!(card.size.width >= column.size.width - px(8.));
    assert!(visual.debug_bounds("fleet-card").is_none());
    assert!(visual.debug_bounds("link-update-card-status").is_some());
    assert!(visual.debug_bounds("link-update-shortened").is_some());
    assert!(visual.debug_bounds("link-update-entry-1").is_none());
    // The chat follows its end; bring the card's header into view.
    workspace.update(&mut visual, |this, cx| {
        this.list.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        cx.notify();
    });
    visual.run_until_parked();
    let open = visual.debug_bounds("link-update-open").unwrap();
    visual.simulate_click(open.center(), gpui::Modifiers::default());
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/acme/app/pull/12")
    );
    let closed = visual.debug_bounds("link-update-comment-0-1").unwrap();
    let toggle = visual.debug_bounds("fleet-toggle-Full comment").unwrap();
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    let opened = visual.debug_bounds("link-update-comment-0-1").unwrap();
    assert!(opened.size.height > closed.size.height * 2.);
}

/// A ticket's update is the same card, opening the ticket.
#[gpui::test]
fn ticket_updates_render_as_workspacer_cards(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    let text = "[ticket] Updates on PROJ-7 Fix login https://acme.atlassian.net/browse/PROJ-7 (2 new):\n\n- Status changed from Open to Done by lead (event ticket-done)\n\n- New comment (event comment)\n  ada:\n  > Thanks\n\nThis is information from the issue tracker.";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(fleet_wake_view(text, false)), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("link-update-card").is_some());
    assert!(visual.debug_bounds("link-update-entry-1").is_some());
    assert!(visual.debug_bounds("link-update-comment-1-0").is_some());
    let open = visual.debug_bounds("link-update-open").unwrap();
    visual.simulate_click(open.center(), gpui::Modifiers::default());
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://acme.atlassian.net/browse/PROJ-7")
    );
}

/// What happened on the pull request: its title, and its text without an
/// author; kinds of a newer hub draw too.
#[gpui::test]
fn link_update_events_render_with_their_text(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    let text = "[pull request] Updates on acme/app #12 https://github.com/acme/app/pull/12 (4 new):\n\n- CI failed on 4f2a9c1d: 1 of 5 checks (event ci-failed)\n  > lint https://ci.test/1\n\n- Approved by rev (event approved)\n\n- Moved (event status-changed)\n\n- src/a.rs:3 (thread T1)\n  rev:\n  > Rename it\n\nLook into it.";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(fleet_wake_view(text, false)), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("link-update-card").is_some());
    assert!(visual.debug_bounds("link-update-entry-3").is_some());
    assert!(visual.debug_bounds("link-update-comment-0-0").is_some());
    assert!(visual.debug_bounds("link-update-comment-1-0").is_none());
    // The user's decision about a ticket change draws the same way.
    let text = "[ticket proposal] The user decided on PROJ-7 https://j.test/browse/PROJ-7 (1 new):\n\n- Rejected: comment on PROJ-7 (event rejected)\n  > Too early.\n\nTake it into account.";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(fleet_wake_view(text, false)), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("link-update-card").is_some());
    assert!(visual.debug_bounds("link-update-comment-0-0").is_some());
}

#[gpui::test]
fn malformed_link_updates_keep_the_ordinary_bubble(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let view = fleet_wake_view(
                "[pull request] New review comments on acme/app #12 https://github.com/acme/app/pull/12 (1 new):\n\n- not a thread\n  rev:\n  > Hi",
                false,
            );
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("link-update-card").is_none());
    assert!(visual.debug_bounds("last-transcript-row").is_some());
}

/// A message the assistant sent says so above its words, without the hub's
/// header line; the user's own does not.
#[gpui::test]
fn another_agents_message_names_its_sender(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    let text = "[fleet] session:juno-1 (Juno, the user's assistant) says:\nRun it again.";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = fleet_wake_view(text, false);
            view.conversation.transcript.rows.truncate(1);
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sent-message").is_some());
    assert!(visual.debug_bounds("agent-message-sender").is_none());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(fleet_wake_view(text, false)), window, cx)
        })
    });
    visual.run_until_parked();
    let sender = visual.debug_bounds("agent-message-sender").unwrap();
    let bubble = visual.debug_bounds("sent-message").unwrap();
    assert!(sender.bottom() <= bubble.top() && sender.right() <= bubble.right() + px(1.));
    // One line of words: the header is not in the bubble.
    assert!(bubble.size.height < px(60.), "{bubble:?}");
    // The assistant's mark goes before its name.
    let mark = visual.debug_bounds("assistant-mark").unwrap();
    assert!(mark.left() >= sender.left() && mark.bottom() <= bubble.top());
}

/// The mark is the assistant's alone, whatever another agent is called.
#[gpui::test]
fn another_agent_named_juno_has_no_assistant_mark(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let text = "[fleet] session:w1 (Juno) says:\nRun it again.";
            this.update_view(Arc::new(fleet_wake_view(text, false)), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("agent-message-sender").is_some());
    assert!(visual.debug_bounds("assistant-mark").is_none());
}

#[gpui::test]
fn ordinary_user_messages_keep_their_bubble(cx: &mut TestAppContext) {
    // A fresh window: no card has ever rendered (see debug_bounds note).
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let view = fleet_wake_view("[fleet] Worker finished: not a bullet list", false);
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("fleet-card").is_none());
    assert!(visual.debug_bounds("last-transcript-row").is_some());
}

/// Your message is as wide as its words, up to a limit, and its time sits in
/// the line under it, at the bubble's right edge.
#[gpui::test]
fn your_message_is_as_wide_as_its_words_with_its_time_under_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    let mut show = |id: &str, text: &str| {
        let mut view = state(id);
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![Item {
                kind: "user_message".into(),
                text: text.into(),
                timestamp: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            }],
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
        (
            visual.debug_bounds("sent-message").unwrap(),
            visual.debug_bounds("message-timestamp-footer").unwrap(),
            visual.debug_bounds("chat-content-column").unwrap(),
        )
    };
    let (short, time, column) = show("a", "Continue");
    let (long, _, _) = show("b", &"Please carry on with the queue. ".repeat(30));
    assert!(short.size.width < px(160.), "{short:?}");
    assert!(short.size.height < px(48.), "one line: {short:?}");
    assert!(time.top() >= short.bottom(), "{time:?} under {short:?}");
    assert!((time.right() - short.right()).abs() < px(1.));
    assert!((short.right() - column.right()).abs() < px(1.));
    assert!((long.right() - column.right()).abs() < px(1.));
    let share = long.size.width / column.size.width;
    assert!((0.8..=0.86).contains(&share), "wraps at a limit: {share}");
}

#[gpui::test]
fn timestamps_keep_clear_space_from_neighbouring_cards(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    let stamp = Some(chrono::Utc::now().to_rfc3339());
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 3,
        first_seq: 1,
        items: vec![
            Item {
                kind: "tool_use".into(),
                id: "snap".into(),
                name: "mcp__workspacer__get_snapshot".into(),
                input: serde_json::json!({"sessionId":"x"}),
                timestamp: stamp.clone(),
                ..Default::default()
            },
            Item {
                kind: "tool_result".into(),
                tool_use_id: "snap".into(),
                text: "ok".into(),
                timestamp: stamp.clone(),
                ..Default::default()
            },
            Item {
                kind: "assistant_text".into(),
                text: "Approved it.".into(),
                timestamp: stamp.clone(),
                ..Default::default()
            },
        ],
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
    let card = visual.debug_bounds("tool-activity-group").unwrap();
    let footer = visual.debug_bounds("work-card-timestamp").unwrap();
    let next = visual.debug_bounds("last-transcript-row").unwrap();
    let above = footer.top() - card.bottom();
    let below = next.top() - footer.bottom();
    assert!(
        above >= px(crate::ui::tokens::chat::META_GAP_ABOVE - 0.5),
        "card→time {above:?}"
    );
    assert!(
        below >= px(crate::ui::tokens::chat::META_GAP_BELOW - 0.5),
        "time→next {below:?}"
    );
    // Deliberate, not huge.
    assert!(
        above <= px(12.) && below <= px(20.),
        "{above:?} / {below:?}"
    );
}

fn limit_reply_view(text: &str) -> View {
    let mut view = state("manager");
    view.sessions.roster = Arc::new(fleet_sessions());
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: 2,
        first_seq: 1,
        items: vec![
            Item {
                kind: "user_message".into(),
                text: "Keep going with the plan.".into(),
                ..Default::default()
            },
            Item {
                kind: "assistant_text".into(),
                text: text.into(),
                ..Default::default()
            },
        ],
    });
    view
}

#[gpui::test]
fn usage_limit_replies_render_as_a_card(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let view = limit_reply_view("You've hit your weekly limit · resets Oct 9, 10am");
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    let card = visual.debug_bounds("usage-limit-card").unwrap();
    let column = visual.debug_bounds("chat-content-column").unwrap();
    assert!(card.size.width >= column.size.width - px(8.));
    // A short reset rides in the header badge; nothing else to say.
    assert!(visual.debug_bounds("usage-limit-reset").is_some());
    assert!(visual.debug_bounds("usage-limit-details").is_none());
    assert!(card.size.height <= px(72.), "card {:?}", card.size);
}

/// `/login` cannot run in a chat: the reply comes with the way to sign in,
/// under the profile the session runs with.
#[gpui::test]
fn a_signed_out_reply_offers_the_sign_in_window(cx: &mut TestAppContext) {
    use wks_native::sessions::terminal::Command as Term;
    let (workspace, mut visual, mut commands, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = limit_reply_view("Not logged in · Please run /login");
            let mut roster = (*view.sessions.roster).clone();
            for session in roster.iter_mut() {
                session.status.profile_id = Some("work".into());
            }
            view.sessions.roster = Arc::new(roster);
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("signed-out-card").is_some());
    while commands.try_effect().is_ok() {}
    let button = visual.debug_bounds("signed-out-sign-in").unwrap();
    visual.simulate_click(button.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    let sent: Vec<_> = std::iter::from_fn(|| commands.try_effect().ok()).collect();
    assert!(
        sent.iter().any(|c| matches!(
            c,
            Command::Terminal(Term::Open { agent, .. }) if agent == "sign-in:work"
        )),
        "no sign-in terminal among {} commands",
        sent.len()
    );
}

#[gpui::test]
fn codex_limit_errors_keep_their_advice_under_the_card(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let view = limit_reply_view(
                "⚠️ Error: You've hit your usage limit. Upgrade to Pro (https://openai.com/chatgpt/pricing) or try again in 4 days 2 hours 3 minutes.\n",
            );
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("usage-limit-card").is_some());
    assert!(visual.debug_bounds("usage-limit-details").is_some());
}

#[gpui::test]
fn assistant_prose_about_limits_stays_prose(cx: &mut TestAppContext) {
    let (workspace, mut visual, _, _) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let view = limit_reply_view("I raised the retry limit so the batch finishes.");
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("usage-limit-card").is_none());
}
