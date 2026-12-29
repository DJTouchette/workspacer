//! Chats side by side: which are on screen and where, what is kept of a
//! split, and what a chat that leaves the screen still does.
use super::*;
use wks_native::controller::beside::Opening;
use wks_native::shell::splits::Split;

struct Fixture {
    window: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    /// Held: a connection that is gone says so in its chat.
    openings: Vec<Opening>,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

/// Sessions a, b, c and d, with `id` open.
fn four(id: &str) -> View {
    let mut view = state(id);
    let named = |id: &str| Session {
        id: id.into(),
        label: format!("Chat {id}"),
        mode: Some("input".into()),
        ..Default::default()
    };
    view.sessions.roster = Arc::new(["a", "b", "c", "d"].map(named).to_vec());
    view
}

impl Fixture {
    fn new(cx: &mut TestAppContext, width: f32, path: Option<std::path::PathBuf>) -> Self {
        let (window, mut visual, commands, updates) = fixture(cx);
        visual.simulate_resize(size(px(width), px(800.)));
        visual.update(|win, cx| {
            window.update(cx, |this, cx| {
                this.demo = false;
                let mut settings = this.settings.clone();
                settings.side_by_side = true;
                this.configure_settings(settings, path, "hub".into(), win, cx);
            })
        });
        let mut this = Self {
            window,
            visual,
            commands,
            openings: Vec::new(),
            _updates: updates,
        };
        this.show("a");
        this
    }

    /// The window's own connection has `id` open.
    fn show(&mut self, id: &str) {
        self.show_view(&self.window.clone(), four(id));
    }

    fn show_view(&mut self, chat: &Entity<Workspace>, view: View) {
        self.visual.update(|window, cx| {
            chat.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        self.settle();
    }

    /// Draw until every place is measured, and every chat has its view.
    fn settle(&mut self) {
        self.visual.run_until_parked();
        for (session, chat, _) in self.beside() {
            let fresh = chat.read_with(&self.visual, |this, _| !this.view.shell.connected);
            if fresh {
                self.visual.update(|window, cx| {
                    let view = Arc::new(four(&session));
                    chat.update(cx, |this, cx| this.update_view(view, window, cx))
                });
            }
        }
        self.visual.run_until_parked();
    }

    fn beside(&self) -> Vec<(String, Entity<Workspace>, bool)> {
        self.window
            .read_with(&self.visual, |this, _| this.chats_beside())
    }

    fn chat(&self, session: &str) -> Entity<Workspace> {
        let mut chats = self.beside().into_iter();
        chats.find(|(id, _, _)| id == session).unwrap().1
    }

    /// Sessions that have a workspace of their own, on screen.
    fn sides(&self) -> Vec<String> {
        let chats = self.beside().into_iter();
        chats.filter(|chat| !chat.2).map(|chat| chat.0).collect()
    }

    fn open(&mut self, session: &str) {
        self.visual.update(|window, cx| {
            self.window
                .update(cx, |this, cx| this.open_beside(session, window, cx))
        });
        self.settle();
    }

    fn split(&self) -> Option<Split> {
        self.window
            .read_with(&self.visual, |this, _| this.kept_splits().shown().cloned())
    }

    /// The sessions the window's connection was told to open.
    fn selects(&mut self) -> Vec<String> {
        let mut selects = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            match command {
                Command::Select(id) => selects.push(id.to_string()),
                Command::OpenBeside(opening) => self.openings.push(*opening),
                _ => {}
            }
        }
        selects
    }

    fn place(&mut self, session: &str) -> gpui::Bounds<gpui::Pixels> {
        self.draw_whole();
        bounds_of(&mut self.visual, &format!("split-chat-{session}"))
    }

    /// What finished meanwhile may have drawn once more, reusing views, and
    /// those do not say where their parts are.
    fn draw_whole(&mut self) {
        self.visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
    }

    fn drawn(&mut self, selector: &'static str) -> bool {
        // Places outlive the frame they were drawn in.
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        self.visual.run_until_parked();
        self.draw_whole();
        self.visual.debug_bounds(selector).is_some()
    }

    fn write(&mut self, chat: &Entity<Workspace>, text: &'static str) {
        self.visual.update(|window, cx| {
            chat.update(cx, |this, cx| {
                this.composer
                    .update(cx, |input, cx| input.set_value(text, window, cx))
            })
        });
        self.visual.run_until_parked();
    }

    fn text(&self, chat: &Entity<Workspace>) -> String {
        chat.read_with(&self.visual, |this, cx| {
            this.composer.read(cx).value().to_string()
        })
    }

    /// Close the chat of `session` by the button in its corner.
    fn close(&mut self, session: &str) {
        let place = self.place(session);
        let at = gpui::point(place.right() - px(22.), place.top() + px(26.));
        self.visual.simulate_click(at, gpui::Modifiers::default());
        self.settle();
    }
}

#[gpui::test]
fn nothing_opens_beside_until_it_is_switched_on(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1400., None);
    f.window
        .update(&mut f.visual, |this, _| this.settings.side_by_side = false);
    f.open("b");
    assert!(f.beside().is_empty() && f.split().is_none());
    // Nor in a window that is pinned to one session.
    f.window.update(&mut f.visual, |this, _| {
        this.settings.side_by_side = true;
        this.requested_session = Some("a".into());
    });
    f.open("b");
    assert!(f.beside().is_empty() && f.split().is_none());
    assert!(!f.drawn("split") && !f.drawn("leave-split"));
}

#[gpui::test]
fn chats_open_side_by_side(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    assert_eq!(f.sides(), ["b"]);
    let (a, b) = (f.place("a"), f.place("b"));
    assert_eq!(a.right(), b.left());
    assert!((a.size.width - b.size.width).abs() < px(2.), "{a:?} {b:?}");
    let window = f.window.clone();
    let side = f.chat("b");
    window.read_with(&f.visual, |this, _| assert_eq!(this.chat_room, Some(a)));
    side.read_with(&f.visual, |this, _| assert_eq!(this.chat_room, Some(b)));
    // Each lays itself out in its own place.
    let drawn = bounds_of(&mut f.visual, "side-chat");
    assert_eq!(drawn, b);
    // The new one is in use, and has the line and the keyboard.
    let line = bounds_of(&mut f.visual, "split-active");
    assert_eq!((line.origin, line.size.width), (b.origin, b.size.width));
    f.visual.update(|window, cx| {
        let composer = side.read(cx).composer.read(cx);
        assert!(composer.focus_handle(cx).is_focused(window));
    });
    // A click in the other one puts that in use.
    f.visual
        .simulate_click(a.center(), gpui::Modifiers::default());
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("a"));
    assert_eq!(bounds_of(&mut f.visual, "split-active").origin, a.origin);
    // The next opens after it; a fourth does not.
    f.open("c");
    assert_eq!(f.split().unwrap().chats, ["a", "c", "b"]);
    assert_eq!(f.place("c").left(), f.place("a").right());
    assert_eq!(f.place("b").left(), f.place("c").right());
    // Each fits its parts to its own column, not to the window.
    let c = f.chat("c");
    f.visual.update(|win, cx| {
        for chat in [&window, &side, &c] {
            assert!(chat.read(cx).chat_fit(win).0);
        }
    });
    f.open("d");
    assert_eq!(f.split().unwrap().chats.len(), 3);
    window.read_with(&f.visual, |this, _| {
        assert!(this.extras.notice.contains("three chats"));
    });
    // One that is there already is only put in use.
    f.open("b");
    assert_eq!(f.split().unwrap().active(), Some("b"));
    assert_eq!(f.sides().len(), 2);
}

/// Where the app draws the window's buttons, only the chat under them makes
/// way: every other one is closed in its own corner.
#[gpui::test]
fn chats_close_in_their_corners_beside_the_windows_buttons(cx: &mut TestAppContext) {
    let _caption = CaptionPreview::new();
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    f.open("c");
    f.close("b");
    assert_eq!(f.split().unwrap().chats, ["a", "c"]);
    f.close("a");
    assert!(f.split().is_none());
    // The last one, under the buttons.
    f.show("c");
    f.open("b");
    let place = f.place("b");
    let at = gpui::point(
        place.right() - px(chrome::CAPTION_WIDTH + 22.),
        place.top() + px(26.),
    );
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.settle();
    assert!(f.split().is_none());
}

#[gpui::test]
fn a_closed_chat_leaves_the_others_where_they_are(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    f.open("c");
    let (b, c) = (f.chat("b"), f.chat("c"));
    // The window's own chat goes: the others keep their workspaces.
    f.close("a");
    assert_eq!(f.split().unwrap().chats, ["b", "c"]);
    assert_eq!((f.chat("b"), f.chat("c")), (b, c));
    assert!(f.selects().is_empty());
    f.window.read_with(&f.visual, |this, _| {
        assert!(this.resting && !this.on_screen);
    });
    // The last one left is a chat by itself, in the window's own place.
    f.close("b");
    assert!(f.split().is_none() && f.beside().is_empty());
    assert_eq!(f.selects(), ["c"]);
    f.show("c");
    f.window.read_with(&f.visual, |this, _| {
        assert!(!this.resting && this.on_screen);
        assert_eq!(this.chat_room, None);
        assert!(this.kept_splits().is_empty());
    });
    assert!(!f.drawn("split"));
}

#[gpui::test]
fn a_chat_opened_by_itself_leaves_the_split_in_the_list(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let id = f.split().unwrap().id;
    let window = f.window.clone();
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("b".into()), cx)
    });
    f.show("b");
    assert!(f.split().is_none() && f.beside().is_empty());
    window.read_with(&f.visual, |this, _| {
        assert_eq!(this.kept_splits().all.len(), 1);
    });
    // Opened again, the window keeps the chat it has: "b" now.
    f.selects();
    f.visual
        .update(|win, cx| window.update(cx, |this, cx| this.open_split_on(id, None, win, cx)));
    f.settle();
    assert_eq!(f.sides(), ["a"]);
    assert!(f.selects().is_empty());
    assert!(f.place("a").left() < f.place("b").left());
    // From elsewhere, it goes to one of the two first, and stays in it.
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("d".into()), cx)
    });
    f.show("d");
    f.selects();
    f.visual
        .update(|win, cx| window.update(cx, |this, cx| this.open_split_on(id, None, win, cx)));
    f.settle();
    assert_eq!(f.selects(), ["b"]);
    f.show("d");
    assert!(f.split().is_some(), "not there yet");
    f.show("b");
    assert_eq!(f.sides(), ["a"]);
    // The window's connection moves on (a new session): so does the window.
    f.show("c");
    assert!(f.split().is_none() && f.beside().is_empty());
}

#[gpui::test]
fn splits_come_back_after_a_restart(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("wks-split-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("native-settings.json");
    {
        let mut f = Fixture::new(cx, 1700., Some(path.clone()));
        f.open("b");
        let window = f.window.clone();
        window.update(&mut f.visual, |this, cx| {
            this.command(Command::Select("c".into()), cx)
        });
        f.show("c");
        f.open("d");
        // This is a crash: nothing is closed.
    }
    let mut f = Fixture::new(cx, 1700., Some(path));
    f.window.read_with(&f.visual, |this, _| {
        assert_eq!(this.kept_splits().all.len(), 2);
    });
    assert_eq!(f.split().unwrap().chats, ["c", "d"]);
    assert_eq!(f.selects(), ["d"], "the chat that was in use");
    f.show("d");
    assert_eq!(f.sides(), ["c"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn chats_that_do_not_fit_take_turns(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1000., None);
    let collapsed = |f: &Fixture| {
        f.window
            .read_with(&f.visual, |this, _| this.sidebar_collapsed)
    };
    // The sidebar gives way first.
    f.open("b");
    assert!(collapsed(&f));
    assert!(f.place("a").size.width >= px(400.) && f.place("b").size.width >= px(400.));
    assert!(!f.drawn("split-strip"));
    // Opened again by the user, it stays: then one chat shows, with the
    // names of both above it.
    let window = f.window.clone();
    window.update(&mut f.visual, |this, cx| {
        this.sidebar_collapsed = false;
        cx.notify();
    });
    f.settle();
    assert!(!collapsed(&f) && f.drawn("split-strip"));
    assert!(f.drawn("split-chat-b") && !f.drawn("split-chat-a"));
    let side = f.chat("b");
    window.read_with(&f.visual, |this, _| assert!(!this.on_screen));
    assert!(side.read_with(&f.visual, |this, _| this.on_screen));
    click(&mut f.visual, "split-tab-0");
    f.settle();
    assert!(f.drawn("split-chat-a") && !f.drawn("split-chat-b"));
    window.read_with(&f.visual, |this, _| assert!(this.on_screen));
    assert!(!side.read_with(&f.visual, |this, _| this.on_screen));
    // Room again: both, and the sidebar as it was.
    f.visual.simulate_resize(size(px(1700.), px(800.)));
    f.settle();
    assert!(f.drawn("split-chat-a") && f.drawn("split-chat-b"));
    assert!(!collapsed(&f));
}

#[gpui::test]
fn a_page_over_the_split_hides_it_and_gives_it_back(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    for (screen, shown) in [(Screen::Settings, false), (Screen::Conversation, true)] {
        window.update(&mut f.visual, |this, cx| {
            this.screen = screen;
            cx.notify();
        });
        f.settle();
        assert_eq!(f.drawn("side-chat"), shown);
        assert_eq!(side.read_with(&f.visual, |this, _| this.on_screen), shown);
    }
    assert_eq!(f.sides(), ["b"]);
}

#[gpui::test]
fn the_divider_shares_the_room(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (a, grip) = (f.place("a"), bounds_of(&mut f.visual, "split-divider-0"));
    let none = gpui::Modifiers::default();
    let left = gpui::MouseButton::Left;
    f.visual.simulate_mouse_down(grip.center(), left, none);
    f.visual.run_until_parked();
    let to = grip.center() + gpui::point(px(100.), px(0.));
    f.visual.simulate_mouse_move(to, left, none);
    f.visual.run_until_parked();
    f.visual.simulate_mouse_up(to, left, none);
    f.settle();
    let wider = f.place("a").size.width - a.size.width;
    assert!((wider - px(100.)).abs() < px(3.), "{wider:?}");
    assert_eq!(f.place("a").right(), f.place("b").left());
    // Twice in a row: even again.
    let grip = bounds_of(&mut f.visual, "split-divider-0");
    f.visual.simulate_event(gpui::MouseDownEvent {
        button: left,
        position: grip.center(),
        modifiers: none,
        click_count: 2,
        first_mouse: false,
    });
    f.settle();
    assert_eq!(f.split().unwrap().shares, [0.5, 0.5]);
}

#[gpui::test]
fn a_chat_that_goes_finishes_what_it_sent(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    f.selects();
    f.write(&side, "on its way");
    f.visual
        .update(|win, cx| side.update(cx, |this, cx| this.send(&SendMessage, win, cx)));
    // Closed before its connection has even said that it is sending.
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("b".into()), cx)
    });
    f.show("b");
    // It rests until the hub answers; the window shows the same words.
    assert!(f.sides().is_empty());
    assert_eq!(f.beside().len(), 1);
    assert_eq!(f.text(&window), "on its way");
    f.selects();
    let sends = |f: &mut Fixture| {
        f.visual
            .update(|win, cx| window.update(cx, |this, cx| this.send(&SendMessage, win, cx)));
        let mut sends = 0;
        while let Ok(command) = f.commands.try_recv() {
            sends += matches!(command, Command::Act { .. }) as usize;
        }
        sends
    };
    assert_eq!(sends(&mut f), 0, "it is on its way already");
    // What is typed after it meanwhile is the next message.
    f.visual.update(|win, cx| {
        window.update(cx, |this, cx| {
            this.composer.update(cx, |input, cx| input.focus(win, cx))
        })
    });
    press(&mut f.visual, "end");
    f.settle();
    f.visual.simulate_input(", and more");
    f.settle();
    assert_eq!(f.text(&window), "on its way, and more");
    let mut sent = four("b");
    sent.sessions.receipt = Some(wks_native::sessions::state::ActionReceipt {
        number: 1,
        session: "b".into(),
        action: Action::Send("on its way".into()),
        error: None,
        refusal: None,
        delivered: Default::default(),
    });
    f.show_view(&side, sent);
    assert_eq!(f.text(&window), ", and more", "sent: never twice");
    assert_eq!(sends(&mut f), 1);
    assert!(f.beside().is_empty(), "and then it goes");
}

#[gpui::test]
fn what_is_typed_stays_with_the_chat(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    f.write(&window, "for a");
    f.open("b");
    let side = f.chat("b");
    f.write(&side, "for b");
    f.close("a");
    assert!(f.split().is_none());
    assert_eq!(f.selects(), ["b"]);
    f.show("b");
    assert_eq!(f.text(&window), "for b");
    f.open("a");
    let side = f.chat("a");
    assert_eq!(f.text(&side), "for a");
}

/// A chat on screen counts as seen while the app is in front, typed in or
/// not; one that is not drawn does not.
#[gpui::test]
fn chats_on_screen_are_seen(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    let seen = |f: &Fixture, chat: &Entity<Workspace>| {
        chat.read_with(&f.visual, |this, _| this.seen_sent.clone())
    };
    f.visual.update(|window, _| window.activate_window());
    f.visual.run_until_parked();
    let finished = |id: &str| {
        let mut view = four(id);
        let marks = super::finished_turns::unseen(1, &[id]);
        view.sessions.set_unseen(marks);
        view
    };
    window.update(&mut f.visual, |this, cx| {
        this.screen = Screen::Settings;
        cx.notify();
    });
    f.settle();
    f.show_view(&side, finished("b"));
    assert_eq!(seen(&f, &side), None, "under a page");
    window.update(&mut f.visual, |this, cx| {
        this.screen = Screen::Conversation;
        cx.notify();
    });
    f.settle();
    assert_eq!(seen(&f, &side).map(|(id, _)| id).as_deref(), Some("b"));
}

/// Closing the window asks about unsaved edits in every chat's editor, one
/// off the screen too, and closes once all are answered.
#[gpui::test]
fn closing_asks_every_chats_editor(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    preview_state(
        &side,
        &mut f.visual,
        "b",
        file_target("/repo/src/lib.rs"),
        1,
        false,
        None,
        serde_json::json!({"contents": "one\n", "size": 4}),
    );
    super::settle(&mut f.visual);
    f.visual.simulate_input("X");
    f.settle();
    assert!(side.read_with(&f.visual, |this, cx| this.has_unsaved_edits(cx)));
    // Off the screen, it stays for its edits.
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("a".into()), cx)
    });
    f.settle();
    assert!(f.sides().is_empty() && f.beside().len() == 1);
    let closes = |f: &mut Fixture| {
        f.visual
            .update(|win, cx| window.update(cx, |this, cx| this.confirm_unsaved_close(win, cx)))
    };
    assert!(!closes(&mut f));
    super::settle(&mut f.visual);
    assert!(f.drawn("file-viewer-unsaved"), "shown, to be answered");
    click(&mut f.visual, "file-viewer-prompt-cancel");
    f.settle();
    assert!(!f.drawn("side-chat"), "and away again");
    assert!(!closes(&mut f));
    super::settle(&mut f.visual);
    let open = f.visual.cx.windows().len();
    click(&mut f.visual, "file-viewer-prompt-discard");
    assert_eq!(f.visual.cx.windows().len(), open - 1);
}

/// Open `/repo/src/lib.rs` in `chat`, and type an X in it.
fn edit_file(f: &mut Fixture, chat: &Entity<Workspace>, session: &str) {
    preview_state(
        chat,
        &mut f.visual,
        session,
        file_target("/repo/src/lib.rs"),
        1,
        false,
        None,
        serde_json::json!({"contents": "one\n", "size": 4}),
    );
    super::settle(&mut f.visual);
    f.visual.simulate_input("X");
    f.settle();
}

/// The side panel docks beside a chat alone exactly where it always has.
#[gpui::test]
fn a_chat_alone_docks_as_before(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1400., None);
    for available in [759., 780., 799., 801., 1000., 1700.] {
        // The sidebar's 304 and the gap beside it.
        f.visual
            .simulate_resize(size(px(available + 312.), px(700.)));
        f.settle();
        let window = f.window.clone();
        let side = f.visual.update(|win, cx| {
            window.read_with(cx, |this, _| match this.dock(win) {
                Some(shell::portrait::Dock::Side(width)) => Some(width),
                _ => None,
            })
        });
        let panel = (available * 0.5_f32).clamp(360., 760.);
        let was = (available - panel >= 400.).then_some(panel);
        assert_eq!(side.is_some(), was.is_some(), "{available}");
        if let (Some(now), Some(was)) = (side, was) {
            assert!((now - was).abs() < 1., "{available}: {now} {was}");
        }
    }
}

/// A file open in one chat leaves the keyboard with the other.
#[gpui::test]
fn an_open_file_does_not_take_the_keyboard_from_another_chat(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    edit_file(&mut f, &side, "b");
    assert!(side.read_with(&f.visual, |this, cx| this.has_unsaved_edits(cx)));
    // A click in the first chat, and its next words are typed there while
    // the other's connection goes on.
    let place = f.place("a");
    let at = gpui::point(place.center().x, place.bottom() - px(80.));
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("a"));
    f.visual.simulate_input("for ");
    let now = side.read_with(&f.visual, |this, _| (*this.view).clone());
    f.show_view(&side, now);
    f.visual.simulate_input("a");
    f.settle();
    assert_eq!(f.text(&window), "for a");
    // Nor once it is off the screen.
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("a".into()), cx)
    });
    f.settle();
    let now = side.read_with(&f.visual, |this, _| (*this.view).clone());
    f.show_view(&side, now);
    f.visual.simulate_input("!");
    f.settle();
    assert_eq!(f.text(&window), "for a!");
}

/// What a chat asks to open, opens in the window: its own session stays.
#[gpui::test]
fn a_chat_beside_never_changes_its_session(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let side = f.chat("b");
    f.selects();
    side.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("d".into()), cx)
    });
    f.settle();
    assert_eq!(f.selects(), ["d"]);
    assert!(f.split().is_none());
}

/// The split from last time waits for the hub, and the window says so.
#[gpui::test]
fn nothing_is_laid_out_before_the_hub_answers(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("wks-split-wait-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("native-settings.json");
    {
        let mut f = Fixture::new(cx, 1700., Some(path.clone()));
        f.open("b");
    }
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    f.visual.update(|win, cx| {
        window.update(cx, |this, cx| {
            let settings = this.settings.clone();
            this.configure_settings(settings, Some(path), "hub".into(), win, cx);
        })
    });
    let mut away = four("a");
    away.shell.connected = false;
    f.show_view(&window, away);
    assert!(f.split().is_some() && !f.drawn("split"));
    let mut empty = four("a");
    empty.sessions.selected = None;
    empty.sessions.roster = Default::default();
    f.show_view(&window, empty);
    assert!(!f.drawn("split"));
    f.show("a");
    assert!(f.drawn("split"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Keep editing" gives the split back at once.
#[gpui::test]
fn keeping_the_edits_shows_every_chat_again(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    edit_file(&mut f, &side, "b");
    let closes = f
        .visual
        .update(|win, cx| window.update(cx, |this, cx| this.confirm_unsaved_close(win, cx)));
    assert!(!closes);
    super::settle(&mut f.visual);
    click(&mut f.visual, "file-viewer-prompt-cancel");
    // No redraw is forced here: that is what this is about.
    f.visual.run_until_parked();
    assert!(window.read_with(&f.visual, |this, _| this.on_screen));
    let (a, b) = (f.place("a"), f.place("b"));
    assert!(a.right() <= b.left() && a.size.width > px(400.));
}

/// A chat's answer about its edits lets the window go on with its update.
#[gpui::test]
fn an_update_goes_on_from_the_chat_that_was_asked(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    // Nothing to go back to: the window's own workspace says so by this.
    window.update(&mut f.visual, |this, _| {
        this.extras.update_rolling_back = true
    });
    f.visual
        .update(|win, cx| side.update(cx, |this, cx| this.install_update(win, cx)));
    f.settle();
    assert!(!window.read_with(&f.visual, |this, _| this.extras.update_rolling_back));
}

/// An answer that was typed goes with the question, from a resting chat too.
#[gpui::test]
fn an_answered_question_leaves_no_draft_behind(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    f.write(&side, "yes");
    let mut busy = four("b");
    busy.shell.busy = true;
    f.show_view(&side, busy);
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("b".into()), cx)
    });
    f.show("b");
    assert_eq!((f.text(&window).as_str(), f.beside().len()), ("yes", 1));
    let mut answered = four("b");
    answered.sessions.receipt = Some(wks_native::sessions::state::ActionReceipt {
        number: 1,
        session: "b".into(),
        action: Action::Answer("yes".into(), None),
        error: None,
        refusal: None,
        delivered: Default::default(),
    });
    f.show_view(&side, answered);
    assert_eq!(f.text(&window), "");
}

/// What covers the chats keeps the keyboard when it is clicked.
#[gpui::test]
fn a_click_on_the_palette_is_not_a_click_on_the_chat_behind_it(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let window = f.window.clone();
    f.visual
        .update(|win, cx| window.update(cx, |this, cx| this.open_omni(win, cx)));
    f.settle();
    // Beside its list, over the composer of the first chat.
    let place = f.place("a");
    let at = gpui::point(place.left() + px(60.), place.bottom() - px(80.));
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.settle();
    assert!(!window.read_with(&f.visual, |this, _| this.omni.open));
    assert_eq!(f.split().unwrap().active(), Some("b"));
    let at = gpui::point(place.center().x, at.y);
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("a"));
}

/// A branch or a handoff made in a chat opens in its place.
#[gpui::test]
fn a_chat_that_goes_on_in_another_session_keeps_its_place(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    f.show_view(&side, four("d"));
    assert_eq!(f.split().unwrap().chats, ["a", "d"]);
    assert_eq!(f.chat("d"), side);
    assert_eq!(bounds_of(&mut f.visual, "side-chat"), f.place("d"));
    // Into the one beside it: that is on screen already.
    f.show_view(&side, four("a"));
    assert!(f.split().is_none() && f.sides().is_empty());
    assert!(window.read_with(&f.visual, |this, _| this.view.is_selected("a")));
}

/// What never left holds nothing: the chat can go, and another can send.
#[gpui::test]
fn a_message_the_connection_did_not_take_is_not_on_its_way(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let (window, side) = (f.window.clone(), f.chat("b"));
    f.selects();
    // Its connection is gone.
    f.openings.clear();
    f.write(&side, "not sent");
    f.visual
        .update(|win, cx| side.update(cx, |this, cx| this.send(&SendMessage, win, cx)));
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("b".into()), cx)
    });
    f.show("b");
    assert!(f.beside().is_empty());
    assert_eq!(f.text(&window), "not sent");
    assert!(!window.read_with(&f.visual, |this, _| this.composer_held()));
}

/// Two chats that come to one session: the one that was there stays, and
/// the other finishes off the screen.
#[gpui::test]
fn a_chat_that_comes_to_anothers_session_does_not_take_its_place(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    f.open("c");
    let (b, c) = (f.chat("b"), f.chat("c"));
    b.update(&mut f.visual, |this, _| this.extras.upload_out = true);
    f.show_view(&b, four("c"));
    assert_eq!(f.split().unwrap().chats, ["a", "c"]);
    assert_eq!(f.sides(), ["c"]);
    assert!(!c.read_with(&f.visual, |this, _| this.resting));
    assert!(b.read_with(&f.visual, |this, _| this.resting));
}

use crate::ui::sessions::split_rows::OnScreen;

/// How the list marks sessions a, c and d.
fn marks(f: &Fixture) -> [OnScreen; 3] {
    f.window.read_with(&f.visual, |this, cx| {
        ["a", "c", "d"].map(|id| this.on_screen_as(id, None, cx))
    })
}

/// The keyboard is in the composer of `session`'s side chat.
fn composing(f: &mut Fixture, session: &str) -> bool {
    let chat = f.chat(session);
    f.visual.update(|win, cx| {
        let composer = chat.read(cx).composer.read(cx);
        composer.focus_handle(cx).is_focused(win)
    })
}

/// Every split has a row, and its segments open it on their chat.
#[gpui::test]
fn splits_have_their_rows_in_the_sidebar(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1900., None);
    let window = f.window.clone();
    assert!(!f.drawn("sidebar-splits"));
    f.open("b");
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("c".into()), cx)
    });
    f.show("c");
    f.open("d");
    assert!(f.drawn("split-row-1") && f.drawn("split-row-2"));
    // The sessions stay in the list, those on screen marked.
    assert_eq!(marks(&f), [OnScreen::No, OnScreen::Beside, OnScreen::InUse]);
    assert!(f.drawn("sidebar-session-3"));
    // From one to the other, on its first chat.
    f.selects();
    click(&mut f.visual, "split-segment-1-0");
    f.settle();
    assert_eq!(f.split().unwrap().chats, ["a", "b"]);
    assert_eq!(f.split().unwrap().active(), Some("a"));
    assert_eq!(f.selects(), ["a"]);
    f.show("a");
    assert_eq!(f.sides(), ["b"]);
    // The other one takes the keyboard with it.
    click(&mut f.visual, "split-segment-1-1");
    f.settle();
    assert!(composing(&mut f, "b"));
    // A session's own row opens it alone, and both splits stay.
    click(&mut f.visual, "sidebar-session-0");
    f.settle();
    assert!(f.split().is_none() && f.beside().is_empty());
    assert!(f.drawn("split-row-1") && f.drawn("split-row-2"));
}

fn right_click(f: &mut Fixture, selector: &'static str) {
    let at = bounds_of(&mut f.visual, selector).center();
    let none = gpui::Modifiers::default();
    let right = gpui::MouseButton::Right;
    f.visual.simulate_mouse_down(at, right, none);
    f.visual.simulate_mouse_up(at, right, none);
    f.settle();
}

#[gpui::test]
fn a_split_is_renamed_in_its_row(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let window = f.window.clone();
    let titled = |f: &Fixture| {
        window.read_with(&f.visual, |this, _| {
            this.split_title(this.kept_splits().shown().unwrap())
        })
    };
    assert_eq!(titled(&f), "Chat a | Chat b");
    for (typed, key, now) in [
        ("Login", "enter", "Login"),
        ("Other", "escape", "Login"),
        ("", "enter", "Chat a | Chat b"),
    ] {
        right_click(&mut f, "split-segment-1-0");
        click(&mut f.visual, "split-menu-rename");
        f.settle();
        let whole = match cfg!(target_os = "macos") {
            true => "cmd-a",
            false => "ctrl-a",
        };
        press(&mut f.visual, whole);
        match typed.is_empty() {
            true => press(&mut f.visual, "backspace"),
            false => f.visual.simulate_input(typed),
        }
        press(&mut f.visual, key);
        f.settle();
        assert_eq!(titled(&f), now, "{typed} {key}");
        assert!(!f.drawn("split-name-input"));
    }
    // A click elsewhere keeps the name too; only an active window has a
    // keyboard to move.
    f.visual.update(|win, _| win.activate_window());
    f.settle();
    right_click(&mut f, "split-row-1");
    click(&mut f.visual, "split-menu-rename");
    f.settle();
    f.visual.simulate_input("Both");
    let place = f.place("a").center();
    f.visual.simulate_click(place, gpui::Modifiers::default());
    f.settle();

    assert_eq!(titled(&f), "Both");
}

#[gpui::test]
fn separating_a_split_leaves_the_chat_in_use(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    f.selects();
    right_click(&mut f, "split-row-1");
    click(&mut f.visual, "split-menu-separate");
    f.settle();
    assert_eq!(f.selects(), ["b"]);
    f.show("b");
    let window = f.window.clone();
    window.read_with(&f.visual, |this, _| {
        assert!(this.kept_splits().is_empty() && this.on_screen);
    });
    assert!(!f.drawn("sidebar-splits") && f.beside().is_empty());
}

/// A search lists the splits that have what it lists.
#[gpui::test]
fn a_search_filters_the_splits_too(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let window = f.window.clone();
    for (query, listed) in [("chat a", true), ("chat d", false), ("", true)] {
        f.visual.update(|win, cx| {
            window.update(cx, |this, cx| {
                this.search
                    .update(cx, |input, cx| input.set_value(query, win, cx))
            })
        });
        f.settle();
        assert_eq!(f.drawn("split-row-1"), listed, "{query}");
    }
}

/// Kept splits show nowhere while the setting is off.
#[gpui::test]
fn kept_splits_have_no_rows_until_it_is_switched_on(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("c");
    f.window
        .update(&mut f.visual, |this, _| this.settings.side_by_side = false);
    f.show("a");
    for collapsed in [false, true] {
        f.window.update(&mut f.visual, |this, _| {
            assert!(!this.kept_splits().is_empty());
            this.sidebar_collapsed = collapsed;
        });
        assert!(!f.drawn("sidebar-splits") && !f.drawn("split-rail-1"));
    }
    assert_eq!(marks(&f), [OnScreen::InUse, OnScreen::No, OnScreen::No]);
}

/// In the rail a split has a mark, and its row is in the flyout, which goes
/// away for the chat that is picked there.
#[gpui::test]
fn the_flyout_makes_way_for_the_chat_picked_in_it(cx: &mut TestAppContext) {
    use shell::portrait::Peek;
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    window.update(&mut f.visual, |this, _| this.sidebar_collapsed = true);
    f.open("b");
    for (picked, segment) in [("b", "split-segment-1-1"), ("a", "split-segment-1-0")] {
        window.update(&mut f.visual, |this, cx| this.open_peek(Peek::Pinned, cx));
        f.settle();
        click(&mut f.visual, segment);
        f.settle();
        window.read_with(&f.visual, |this, _| assert!(this.layout.peek.is_none()));
        assert_eq!(f.split().unwrap().active(), Some(picked));
    }
    f.show("a");
    window.update(&mut f.visual, |this, cx| {
        this.command(Command::Select("a".into()), cx)
    });
    f.settle();
    assert!(f.split().is_none());
    click(&mut f.visual, "split-rail-1");
    f.settle();
    assert_eq!(f.split().unwrap().chats, ["a", "b"]);
    // Its name is typed in the flyout.
    right_click(&mut f, "split-rail-1");
    click(&mut f.visual, "split-menu-rename");
    f.settle();
    f.visual.simulate_input("Pair");
    press(&mut f.visual, "enter");
    f.settle();
    assert_eq!(f.split().unwrap().name.as_deref(), Some("Pair"));
}

/// Escape closes the menu, whichever chat has the keyboard.
#[gpui::test]
fn escape_closes_a_splits_menu(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    for chat in ["split-segment-1-1", "split-segment-1-0"] {
        click(&mut f.visual, chat);
        f.settle();
        right_click(&mut f, "split-row-1");
        assert!(f.drawn("split-menu"));
        press(&mut f.visual, "escape");
        f.settle();
        assert!(!f.drawn("split-menu"), "{chat}");
        assert!(f.split().is_some());
    }
}

/// A split undone from another page stays on that page.
#[gpui::test]
fn separating_from_another_page_stays_there(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    let window = f.window.clone();
    f.visual.update(|win, cx| {
        window.update(cx, |this, cx| {
            this.show_new_session(win, cx);
            this.prompt.update(cx, |input, cx| input.focus(win, cx));
        })
    });
    f.settle();
    right_click(&mut f, "split-row-1");
    click(&mut f.visual, "split-menu-separate");
    f.settle();
    // Not to a composer that is not there.
    f.visual.update(|win, cx| {
        let this = window.read(cx);
        assert!(this.new_session && this.open_split().is_none());
        assert!(!this.composer.read(cx).focus_handle(cx).is_focused(win));
    });
}

/// A subagent that is viewed has the mark, not the session it works for.
#[gpui::test]
fn a_viewed_subagent_has_the_mark(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let viewing = |id: &str| {
        let mut view = four(id);
        view.sessions.child = Some(wks_native::controller::ChildTarget {
            parent: id.into(),
            agent: "helper".into(),
        });
        view
    };
    f.open("c");
    let (window, side) = (f.window.clone(), f.chat("c"));
    let drawn = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = drawn.clone();
    let _redraws = f
        .visual
        .update(|_, cx| cx.observe(&window, move |_, _| count.set(count.get() + 1)));
    // The sidebar is drawn again for the subagent, not for each view.
    f.show_view(&side, four("c"));
    assert_eq!(drawn.get(), 0);
    f.show_view(&side, viewing("c"));
    assert!(drawn.get() > 0);
    let agent = |f: &Fixture, id: &'static str| {
        window.read_with(&f.visual, |this, cx| {
            this.on_screen_as(id, Some("helper"), cx)
        })
    };
    assert_eq!(marks(&f), [OnScreen::Beside, OnScreen::No, OnScreen::No]);
    assert_eq!(agent(&f, "c"), OnScreen::InUse);
    f.show_view(&window, viewing("a"));
    assert_eq!(marks(&f), [OnScreen::No; 3]);
    assert_eq!(agent(&f, "a"), OnScreen::Beside);
}
