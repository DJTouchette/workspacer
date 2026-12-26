//! The browser pane: opening it, what the user does on the page, site
//! questions, the frames' memory, and playing a recording back.
use super::*;
use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent, point};
use wks_native::browser::{
    self, Browser, BrowserState, Command as B, Driver, Go, OWN, Recording, RecordingPage,
    Recordings, SiteAsk, Step, Tab,
    frame::RawFrame,
    input::{Button, Input, MouseKind},
};
use wks_native::conversation::transcript::Row;

const CSS: (f32, f32) = (400., 250.);

/// A small JPEG of one colour, as the hub sends one of the page.
fn frame(seq: u64) -> RawFrame {
    use base64::Engine as _;
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(80, 50, image::Rgb([(seq % 250) as u8, 90, 160]))
        .write_to(&mut jpeg, image::ImageFormat::Jpeg)
        .unwrap();
    RawFrame {
        seq,
        tab: "t1".into(),
        width: CSS.0,
        height: CSS.1,
        data: base64::engine::general_purpose::STANDARD.encode(jpeg.into_inner()),
    }
}

fn open(session: &str) -> Browser {
    Browser {
        session: session.into(),
        open: true,
        tabs: vec![Tab {
            id: "t1".into(),
            url: "http://localhost:3000/".into(),
            title: "Shop".into(),
            active: true,
            loading: false,
        }],
        viewport: Some(CSS),
        ..Default::default()
    }
}

struct Pane {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    updates: tokio::sync::watch::Sender<Arc<View>>,
    view: View,
}

impl Pane {
    /// Session `a` selected in a window with room for the pane beside it.
    fn new(cx: &mut TestAppContext) -> Self {
        Self::with(cx, state("a"))
    }

    fn with(cx: &mut TestAppContext, view: View) -> Self {
        let (workspace, visual, commands, updates) = fixture(cx);
        visual.simulate_resize(size(px(1500.), px(900.)));
        updates.send(Arc::new(view.clone())).unwrap();
        visual.run_until_parked();
        Self {
            workspace,
            visual,
            commands,
            updates,
            view,
        }
    }

    fn say(&mut self, change: impl FnOnce(&mut BrowserState)) {
        change(&mut self.view.browser);
        self.updates.send(Arc::new(self.view.clone())).unwrap();
        self.visual.run_until_parked();
    }

    fn browser(&mut self, state: Browser) {
        self.say(|b| {
            b.available = Some(true);
            b.browsers.insert(state.session.clone(), Arc::new(state));
        });
    }

    fn toggle(&mut self) {
        let (workspace, visual) = (self.workspace.clone(), &mut self.visual);
        visual.update(|window, cx| workspace.update(cx, |ws, cx| ws.toggle_browser(window, cx)));
        // The room is measured in one frame and the pane drawn in the next.
        visual.run_until_parked();
        visual.run_until_parked();
    }

    fn show_frame(&mut self, session: &str, seq: u64) {
        self.view.browser.feed.push_frame(session, frame(seq));
        self.visual.run_until_parked();
    }

    fn address(&mut self) -> String {
        let pane = self
            .workspace
            .read_with(&self.visual, |ws, _| ws.browser_pane())
            .unwrap();
        pane.read_with(&self.visual, |pane, cx| pane.address_text(cx))
    }

    fn sent(&mut self) -> Vec<B> {
        effects(&mut self.commands)
            .into_iter()
            .filter_map(|command| match command {
                Command::Browser(command) => Some(command),
                _ => None,
            })
            .collect()
    }

    fn input(&self, session: &str) -> Vec<Input> {
        self.view.browser.feed.take_input(session)
    }

    fn on_screen(&mut self, selector: &'static str) -> bool {
        self.redraw();
        self.visual.debug_bounds(selector).is_some()
    }

    /// Everything drawn anew: a view reused from the frame before does not
    /// say where its parts are.
    fn redraw(&mut self) {
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        self.visual.run_until_parked();
    }

    fn click(&mut self, selector: &'static str) {
        self.redraw();
        click(&mut self.visual, selector);
    }

    /// Where a CSS pixel of the page is in the window.
    fn at(&mut self, x: f32, y: f32) -> gpui::Point<gpui::Pixels> {
        self.redraw();
        let room = bounds_of(&mut self.visual, "browser-page");
        let placed = browser::placement::Placement::fit(
            (room.size.width.into(), room.size.height.into()),
            CSS,
        )
        .unwrap();
        let (x, y) = placed.from_page(x, y);
        room.origin + point(gpui::px(x), gpui::px(y))
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.6
}

#[gpui::test]
fn opens_beside_the_chat_and_closes(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    assert!(!pane.on_screen("browser-pane"), "it never opens by itself");
    pane.toggle();
    assert!(pane.on_screen("browser-pane"));
    // An agent's page is watched as it is: no size.
    let watch = pane.sent();
    assert!(
        matches!(&watch[..], [B::Watch { session, size: None, .. }] if session == "a"),
        "{watch:?}"
    );
    let (chat, own) = (
        bounds_of(&mut pane.visual, "title-bar"),
        bounds_of(&mut pane.visual, "browser-pane"),
    );
    assert!(own.left() >= chat.center().x, "beside the conversation");
    pane.click("browser-close");
    assert!(!pane.on_screen("browser-slot"));
    assert!(matches!(&pane.sent()[..], [B::Hide { session }] if session == "a"));
}

#[gpui::test]
fn a_narrow_window_shows_it_in_the_chats_place(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.visual.simulate_resize(size(px(760.), px(700.)));
    pane.browser(open("a"));
    pane.toggle();
    assert!(pane.on_screen("browser-pane"));
    let own = bounds_of(&mut pane.visual, "browser-pane");
    assert!(own.size.width > px(400.), "{own:?}");
    pane.click("browser-close");
    assert!(!pane.on_screen("browser-pane") && pane.on_screen("title-bar"));
}

#[gpui::test]
fn it_follows_the_selected_session_and_is_the_users_own_without_one(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.toggle();
    pane.sent();
    pane.view.sessions.selected = Some("b".into());
    pane.say(|_| {});
    let sent = pane.sent();
    assert!(
        matches!(&sent[..], [B::Hide { session: a }, B::Watch { session: b, .. }] if a == "a" && b == "b"),
        "{sent:?}"
    );
    pane.view.sessions.selected = None;
    pane.say(|_| {});
    let sent = pane.sent();
    // Its own page is laid out to the room it has.
    assert!(
        sent.iter().any(
            |c| matches!(c, B::Watch { session, size: Some(size), .. } if session == OWN && size.0 > 200)
        ),
        "{sent:?}"
    );
}

#[gpui::test]
fn another_browsers_address_does_not_stay(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    assert!(!pane.address().is_empty());
    let workspace = pane.workspace.clone();
    pane.visual
        .update(|window, cx| workspace.update(cx, |ws, cx| ws.show_own_browser(window, cx)));
    pane.redraw();
    assert_eq!(pane.address(), "");
}

#[gpui::test]
fn the_first_pages_address_shows_unless_one_is_being_typed(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.toggle();
    pane.browser(open("a"));
    pane.redraw();
    assert_eq!(pane.address(), "http://localhost:3000/");

    let mut pane = Pane::new(cx);
    pane.toggle();
    pane.visual.simulate_input("exa");
    pane.browser(open("a"));
    pane.redraw();
    assert_eq!(pane.address(), "exa");
}

/// The hub's address for a board says nothing: the field has its title, and
/// the address once the reader goes there to copy or change it.
#[gpui::test]
fn a_board_goes_by_its_title(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    let url = "http://127.0.0.1:4000/0123456789abcdef0123456789abcdef/";
    let mut board = open("a");
    board.tabs[0].url = url.to_owned();
    board.tabs[0].title = "Why the cart total is wrong".to_owned();
    pane.browser(board);
    pane.toggle();
    pane.redraw();
    // Like a board, but nothing the hub gave out.
    assert_eq!(pane.address(), url);
    let workspace = pane.workspace.clone();
    pane.visual.update(|_, cx| {
        workspace.update(cx, |ws, _| {
            ws.boards.shown = Some("http://127.0.0.1:4000/another/".into())
        })
    });
    pane.redraw();
    pane.redraw();
    assert_eq!(pane.address(), "Board: Why the cart total is wrong");
    pane.click("browser-address");
    pane.redraw();
    pane.redraw();
    assert_eq!(pane.address(), url);
    pane.sent();
    press(&mut pane.visual, "enter");
    let sent = pane.sent();
    assert!(
        matches!(&sent[..], [B::Navigate { go: Go::Url(to), .. }] if to == url),
        "{sent:?}"
    );
    pane.redraw();
    pane.redraw();
    assert_eq!(pane.address(), "Board: Why the cart total is wrong");
}

#[gpui::test]
fn shortcuts_outlive_the_button_that_was_pressed(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.visual.simulate_resize(size(px(1800.), px(1000.)));
    pane.browser(open("a"));
    pane.toggle();
    pane.click("browser-recordings");
    pane.click("recordings-back");
    pane.redraw();
    pane.visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(200));
    pane.visual.run_until_parked();
    press(&mut pane.visual, "ctrl-shift-b");
    assert!(!pane.on_screen("browser-slot"));
}

#[gpui::test]
fn an_address_opens_and_a_page_says_where_it_is(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.toggle();
    pane.sent();
    assert!(pane.on_screen("browser-empty"));
    // Nothing is open, so the address field has the keys.
    pane.visual.simulate_input(":3000");
    press(&mut pane.visual, "enter");
    let sent = pane.sent();
    assert!(
        matches!(&sent[..], [B::Navigate { session, go: Go::Url(url) }]
            if session == "a" && url == "http://localhost:3000"),
        "{sent:?}"
    );
    pane.browser(open("a"));
    assert!(pane.on_screen("browser-loading"));
    pane.show_frame("a", 1);
    assert!(!pane.on_screen("browser-loading"));
}

#[gpui::test]
fn pointer_positions_are_the_pages_own(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.show_frame("a", 1);
    // Crossing an agent's page is not using it.
    let over = pane.at(100., 50.);
    pane.visual
        .simulate_mouse_move(over, None, Modifiers::default());
    assert_eq!(pane.input("a"), []);
    // A drag from (100, 50) that leaves the page and ends outside.
    pane.visual
        .simulate_mouse_down(over, MouseButton::Left, Modifiers::shift());
    let mid = pane.at(200., 125.);
    pane.visual
        .simulate_mouse_move(mid, MouseButton::Left, Modifiers::default());
    let outside = pane.at(-300., 125.);
    pane.visual
        .simulate_mouse_move(outside, MouseButton::Left, Modifiers::default());
    pane.visual
        .simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
    let sent = pane.input("a");
    let [
        Input::Mouse {
            kind: MouseKind::Down,
            x,
            y,
            button: Some(Button::Left),
            clicks: 1,
            modifiers: 8,
        },
        Input::Mouse {
            kind: MouseKind::Move,
            x: to,
            button: Some(Button::Left),
            ..
        },
        Input::Mouse {
            kind: MouseKind::Up,
            x: end,
            ..
        },
    ] = &sent[..]
    else {
        panic!("{sent:?}");
    };
    assert!(near(*x, 100.) && near(*y, 50.), "{x} {y}");
    assert_eq!((*to, *end), (0., 0.), "kept on the page's edge");
    // Now it is the user's: moves are passed on, and the wheel scrolls.
    pane.visual
        .simulate_mouse_move(mid, None, Modifiers::default());
    pane.visual.simulate_event(ScrollWheelEvent {
        position: mid,
        delta: ScrollDelta::Lines(point(0., -3.)),
        ..Default::default()
    });
    let sent = pane.input("a");
    let [
        Input::Mouse {
            kind: MouseKind::Move,
            x,
            y,
            button: None,
            ..
        },
        Input::Wheel { dy, .. },
    ] = &sent[..]
    else {
        panic!("{sent:?}");
    };
    assert!(near(*x, 200.) && near(*y, 125.), "{x} {y}");
    assert!(*dy > 90., "down the page: {dy}");
    // The right button too.
    pane.visual
        .simulate_mouse_down(mid, MouseButton::Right, Modifiers::default());
    assert!(matches!(
        &pane.input("a")[..],
        [Input::Mouse {
            button: Some(Button::Right),
            ..
        }]
    ));
}

#[gpui::test]
fn a_focused_page_takes_the_keys_but_not_the_apps(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.show_frame("a", 1);
    // Shown, not clicked: the chat still has the keys.
    pane.visual.simulate_keystrokes("x");
    assert_eq!(pane.input("a"), []);
    let at = pane.at(10., 10.);
    pane.visual.simulate_click(at, Modifiers::default());
    pane.input("a");
    pane.visual.run_until_parked();
    assert!(pane.on_screen("browser-page-focused"));
    pane.visual.simulate_keystrokes("a enter ctrl-a down");
    let sent = pane.input("a");
    let keys: Vec<_> = sent
        .iter()
        .map(|event| match event {
            Input::Key {
                key,
                text,
                modifiers,
            } => (key.as_str(), text.as_deref(), *modifiers),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(keys[0].0, "a");
    assert_eq!(keys[1], ("Enter", Some("\r"), 0));
    assert_eq!(keys[2], ("a", None, 2));
    assert_eq!(keys[3], ("ArrowDown", None, 0));
    // What this machine has copied is sent as text.
    pane.visual
        .write_to_clipboard(ClipboardItem::new_string("héllo".into()));
    pane.visual.simulate_keystrokes("ctrl-v");
    assert_eq!(
        pane.input("a"),
        [Input::Text {
            text: "héllo".into()
        }]
    );
    pane.sent();
    pane.visual.simulate_keystrokes("ctrl-r");
    assert!(matches!(
        &pane.sent()[..],
        [B::Navigate { go: Go::Reload, .. }]
    ));
    // The pane's own shortcut still closes it.
    pane.visual.simulate_keystrokes("ctrl-shift-b");
    pane.visual.run_until_parked();
    assert_eq!(pane.input("a"), []);
    assert!(!pane.on_screen("browser-slot"));
}

/// Text an input method composed arrives whole.
#[gpui::test]
fn composed_text_reaches_the_page(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.show_frame("a", 1);
    let view = pane
        .workspace
        .read_with(&pane.visual, |ws, _| ws.browser_pane())
        .unwrap();
    use gpui::EntityInputHandler;
    pane.visual.update(|window, cx| {
        view.update(cx, |pane, cx| {
            pane.replace_and_mark_text_in_range(None, "に", None, window, cx);
            assert_eq!(pane.marked_text_range(window, cx), Some(0..1));
        })
    });
    pane.visual.run_until_parked();
    assert!(pane.on_screen("browser-composing"));
    assert_eq!(pane.input("a"), []);
    pane.visual.update(|window, cx| {
        view.update(cx, |pane, cx| {
            pane.replace_text_in_range(None, "日本", window, cx)
        })
    });
    assert_eq!(
        pane.input("a"),
        [Input::Text {
            text: "日本".into()
        }]
    );
}

/// The one measure that keeps memory flat: every replaced frame's texture
/// goes, and a closed pane holds none.
#[gpui::test]
fn replaced_frames_leave_one_tile(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.visual.run_until_parked();
    let tiles = |pane: &mut Pane| pane.visual.update(|window, _| window.image_tiles());
    let before = tiles(&mut pane);
    for seq in 1..=600 {
        pane.show_frame("a", seq);
        assert!(tiles(&mut pane) <= before + 2, "after frame {seq}");
    }
    pane.visual.update(|window, _| window.refresh());
    pane.visual.run_until_parked();
    assert_eq!(tiles(&mut pane), before + 1);
    pane.toggle();
    pane.visual.update(|window, _| window.refresh());
    pane.visual.run_until_parked();
    assert_eq!(tiles(&mut pane), before);
}

fn asking(session: &str) -> Browser {
    Browser {
        driver: Driver::Agent,
        asks: vec![SiteAsk {
            id: "q1".into(),
            site: "https://example.com".into(),
            url: "https://example.com/reviews".into(),
            at: 5,
        }],
        ..open(session)
    }
}

#[gpui::test]
fn a_site_question_is_seen_with_the_pane_closed_and_answered_in_it(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    features::POSTED_ALERTS.take();
    pane.workspace
        .update(&mut pane.visual, |ws, _| ws.settings.notifications = true);
    let mut working = open("a");
    working.driver = Driver::Agent;
    pane.browser(working);
    assert!(pane.on_screen("title-browser"), "the quiet entry");
    assert!(pane.on_screen("sidebar-browser-0"));
    assert!(features::POSTED_ALERTS.take().is_empty());
    pane.browser(asking("a"));
    let alerts = features::POSTED_ALERTS.take();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0].0, "The agent wants to open example.com");
    pane.say(|_| {});
    assert!(features::POSTED_ALERTS.take().is_empty(), "said once");
    pane.click("title-browser");
    pane.visual.run_until_parked();
    assert!(pane.on_screen("browser-ask"));
    assert!(!pane.on_screen("title-browser"), "it is open now");
    pane.sent();
    pane.click("browser-ask-always");
    let sent = pane.sent();
    assert!(
        matches!(&sent[..], [B::DecideSite { session, id, allow: true, remember: true }]
            if session == "a" && id == "q1"),
        "{sent:?}"
    );
    pane.browser(open("a"));
    assert!(!pane.on_screen("browser-ask"));
}

#[gpui::test]
fn the_strip_says_who_drives_and_the_pointer_where(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.show_frame("a", 1);
    assert!(!pane.on_screen("browser-agent-pointer"));
    let mut driven = open("a");
    driven.driver = Driver::Agent;
    driven.recording = Some("r1".into());
    driven.step = Some(Step {
        kind: "click".into(),
        label: "Click “Pay”".into(),
        at: 10,
        point: Some((200., 125.)),
    });
    pane.browser(driven.clone());
    assert!(!pane.on_screen("browser-recording-paused"));
    assert!(pane.on_screen("browser-strip") && pane.on_screen("browser-step"));
    // Its tip is where the step was.
    let at = pane.at(200., 125.);
    let arrow = bounds_of(&mut pane.visual, "browser-agent-pointer");
    let off = arrow.origin - at;
    assert!(
        f32::from(off.x).abs() < 5. && f32::from(off.y).abs() < 5.,
        "{off:?}"
    );
    // Once the user drives, the agent's last step is not what happens now.
    driven.driver = Driver::User;
    driven.recording_paused = true;
    pane.browser(driven);
    assert!(pane.on_screen("browser-recording-paused"));
    assert!(!pane.on_screen("browser-step"));
}

#[gpui::test]
fn what_is_missing_is_said(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.toggle();
    assert!(pane.on_screen("browser-empty"));
    pane.say(|b| {
        b.available = Some(false);
        b.reason = "No Chromium was found.".into();
    });
    assert!(pane.on_screen("browser-unavailable"));
    pane.click("browser-to-settings");
    pane.visual.run_until_parked();
    assert_eq!(
        pane.workspace.read_with(&pane.visual, |ws, _| ws.screen),
        Screen::Settings
    );
    // Off screen, its lease goes.
    assert!(
        pane.sent()
            .iter()
            .any(|c| matches!(c, B::Hide { session } if session == "a"))
    );
    let mut pane = {
        let mut view = state("a");
        view.shell.methods = Some(Arc::new(vec!["sessions.*".into()]));
        Pane::with(cx, view)
    };
    pane.toggle();
    assert!(pane.on_screen("browser-not-owner"));
    pane.view.shell.connected = false;
    pane.say(|_| {});
    assert!(pane.on_screen("browser-disconnected"));
}

#[gpui::test]
fn it_pops_out_and_comes_back(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.show_frame("a", 1);
    pane.sent();
    pane.click("browser-popout");
    pane.visual.run_until_parked();
    assert!(!pane.on_screen("browser-slot"));
    let (window, view) = pane
        .workspace
        .read_with(&pane.visual, |ws, _| ws.browser_popout())
        .expect("a window of its own");
    assert!(view.read_with(&pane.visual, |p, _| p.showing()));
    // The page did not change size on its way.
    assert!(
        !pane.sent().iter().any(|c| matches!(c, B::Hide { .. })),
        "the lease is kept"
    );
    let mut popped = VisualTestContext::from_window(window.into(), &pane.visual.cx);
    popped.run_until_parked();
    pane.view.browser.feed.push_frame("a", frame(2));
    popped.run_until_parked();
    let page = popped.debug_bounds("browser-page").unwrap();
    popped.simulate_click(page.center(), Modifiers::default());
    popped.simulate_keystrokes("z");
    let sent = pane.input("a");
    assert!(
        matches!(sent.last(), Some(Input::Key { key, .. }) if key == "z"),
        "{sent:?}"
    );
    let dock = popped.debug_bounds("browser-dock").unwrap();
    popped.simulate_click(dock.center(), Modifiers::default());
    pane.visual.run_until_parked();
    pane.visual.run_until_parked();
    assert!(pane.on_screen("browser-pane"));
    assert!(
        pane.workspace
            .read_with(&pane.visual, |ws, _| ws.browser_popout())
            .is_none()
    );
}

#[gpui::test]
fn page_sizes_are_the_users_to_choose(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.sent();
    pane.click("browser-menu");
    pane.click("browser-size-phone");
    let sent = pane.sent();
    assert!(
        matches!(
            &sent[..],
            [B::Watch {
                size: Some((390, 844)),
                ..
            }]
        ),
        "{sent:?}"
    );
    assert!(!pane.on_screen("browser-menu-list"));
    pane.click("browser-menu");
    pane.click("browser-end");
    assert!(matches!(&pane.sent()[..], [B::End { session }] if session == "a"));
}

#[gpui::test]
fn tabs_show_once_there_are_two(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    assert!(!pane.on_screen("browser-tabs"));
    let mut two = open("a");
    two.tabs.push(Tab {
        id: "t2".into(),
        url: "about:blank".into(),
        ..Default::default()
    });
    pane.sent();
    pane.click("browser-new-tab");
    assert!(matches!(
        &pane.sent()[..],
        [B::Navigate {
            go: Go::NewTab(None),
            ..
        }]
    ));
    for tab in &mut two.tabs {
        tab.active = tab.id == "t2";
    }
    pane.browser(two);
    // A new tab's address is typed straight away.
    pane.redraw();
    pane.visual.simulate_input("example.com");
    press(&mut pane.visual, "enter");
    let sent = pane.sent();
    assert!(
        matches!(&sent[..], [B::Navigate { go: Go::Url(url), .. }] if url == "https://example.com/"),
        "{sent:?}"
    );
    pane.click("browser-tab-1");
    assert!(matches!(
        &pane.sent()[..],
        [B::Navigate { go: Go::Tab(id), .. }] if id == "t2"
    ));
    pane.click("browser-tab-close-1");
    assert!(matches!(
        &pane.sent()[..],
        [B::Navigate { go: Go::CloseTab(id), .. }] if id == "t2"
    ));
}

fn recorded(id: &str) -> Recording {
    Recording {
        id: id.into(),
        session: "a".into(),
        title: "Checkout".into(),
        started_at: 1_000,
        ended_at: Some(5_000),
        frames: 40,
        steps: 2,
        bytes: 4096,
        ..Default::default()
    }
}

#[gpui::test]
fn a_recording_plays_seeks_and_is_deleted(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.visual.simulate_resize(size(px(1800.), px(1000.)));
    pane.browser(open("a"));
    pane.toggle();
    pane.sent();
    pane.click("browser-recordings");
    assert!(matches!(&pane.sent()[..], [B::Recordings]));
    pane.say(|b| {
        b.recordings = Some(Arc::new(Recordings {
            list: vec![recorded("r1"), recorded("r2")],
            bytes: 8192,
            keep_days: 7,
            on: true,
        }))
    });
    assert!(pane.on_screen("recordings-kept"));
    pane.click("recording-0");
    let sent = pane.sent();
    let [B::Recording { id, from: 0, reply }] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(id, "r1");
    let steps = vec![
        Step {
            kind: "click".into(),
            label: "“Add”".into(),
            at: 500,
            point: Some((40., 25.)),
        },
        Step {
            kind: "click".into(),
            label: "“Pay”".into(),
            at: 3_000,
            point: None,
        },
    ];
    reply
        .try_send(Ok(RecordingPage {
            recording: recorded("r1"),
            from: 0,
            frames: (0..40).map(|n| (n * 100, frame(n))).collect(),
            steps,
            next: None,
        }))
        .unwrap();
    pane.visual.run_until_parked();
    let view = pane
        .workspace
        .read_with(&pane.visual, |ws, _| ws.browser_pane())
        .unwrap();
    let place = |pane: &mut Pane| {
        view.update(&mut pane.visual, |view, _| {
            let player = view.player().unwrap();
            (player.position(), player.playing, player.speed)
        })
    };
    // Paused, so that this machine's speed decides nothing.
    pane.click("player-play");
    assert!(!place(&mut pane).1);
    pane.click("player-step-1");
    assert_eq!(place(&mut pane).0, 3_000);
    let track = bounds_of(&mut pane.visual, "player-scrubber");
    pane.visual
        .simulate_click(track.center(), Modifiers::default());
    assert!(place(&mut pane).0.abs_diff(2_000) < 60);
    // The agent's pointer, where the step under way was.
    pane.visual.run_until_parked();
    assert!(pane.on_screen("browser-agent-pointer"));
    pane.click("player-speed-2");
    assert_eq!(place(&mut pane).2, 4.);
    // The keyboard, once the player has it.
    pane.visual.simulate_keystrokes("space");
    assert!(place(&mut pane).1);

    pane.click("player-delete");
    pane.sent();
    pane.click("recordings-confirm-delete");
    assert!(matches!(
        &pane.sent()[..],
        [B::DeleteRecordings { ids: Some(ids) }] if ids == &["r1"]
    ));
    pane.click("recordings-delete-all");
    assert!(pane.on_screen("recordings-confirm"));
    assert!(pane.sent().is_empty(), "asked first");
    pane.click("recordings-confirm-delete");
    assert!(matches!(
        &pane.sent()[..],
        [B::DeleteRecordings { ids: None }]
    ));
}

/// A browser call of session `a`'s agent, `at` ms, done after `took`.
fn call(key: u64, tool: &str, at: i64, took: Option<i64>) -> Arc<Row> {
    Arc::new(Row {
        key,
        role: "Tool".into(),
        timestamp_ms: Some(at),
        tool: Some(wks_native::conversation::presentation::Tool {
            id: format!("call-{key}"),
            name: format!("mcp__workspacer__{tool}"),
            input: r#"{"url":"http://localhost:3000/cart"}"#.into(),
            complete: took.is_some(),
            completed_at_ms: took.map(|took| at + took),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn words(key: u64, role: &str, text: &str) -> Arc<Row> {
    Arc::new(Row {
        key,
        role: role.into(),
        text: text.into(),
        ..Default::default()
    })
}

impl Pane {
    /// Session `a` asked something, and these calls came of it.
    fn with_calls(cx: &mut TestAppContext, calls: Vec<Arc<Row>>) -> Self {
        let mut view = state("a");
        let rows = &mut view.conversation.transcript.rows;
        rows.push_back(words(1, "You", "Test the checkout"));
        rows.extend(calls);
        rows.push_back(words(99, "Assistant", "The checkout works."));
        Self::with(cx, view)
    }
}

#[gpui::test]
fn a_runs_card_shows_it_live_and_leaves_the_frames_to_the_pane(cx: &mut TestAppContext) {
    let mut pane = Pane::with_calls(cx, vec![call(2, "browser_open", 1_000, None)]);
    pane.browser(Browser {
        driver: Driver::Agent,
        step: Some(Step {
            kind: "click".into(),
            label: "Click “Pay”".into(),
            at: 1,
            point: None,
        }),
        ..open("a")
    });
    assert!(pane.on_screen("browser-card-step"));
    assert!(pane.on_screen("browser-card-picture"));
    let sent = pane.sent();
    let watches = |sent: &[B]| {
        sent.iter()
            .filter(|c| matches!(c, B::Watch { session, size: None, .. } if session == "a"))
            .count()
    };
    assert_eq!(watches(&sent), 1, "{sent:?}");
    pane.show_frame("a", 1);
    let card = bounds_of(&mut pane.visual, "browser-card-picture");
    assert!(card.size.width < px(300.), "small: {card:?}");

    // Watching it in the pane takes the frames over: no lease ends.
    pane.click("browser-card-watch");
    pane.visual.run_until_parked();
    assert!(pane.on_screen("browser-pane"));
    assert!(pane.on_screen("browser-card-beside"));
    assert!(!pane.on_screen("browser-card-picture"));
    let sent = pane.sent();
    assert_eq!(watches(&sent), 1, "{sent:?}");
    assert!(
        !sent.iter().any(|c| matches!(c, B::Hide { .. })),
        "{sent:?}"
    );

    // The pane closed, the card shows it again: its lease comes last.
    pane.toggle();
    assert!(pane.on_screen("browser-card-picture"));
    let sent = pane.sent();
    assert!(
        matches!(&sent[..], [B::Hide { .. }, B::Watch { .. }]),
        "{sent:?}"
    );

    // Another session's chat has no use for it.
    pane.view.sessions.selected = Some("b".into());
    pane.view.conversation = Default::default();
    pane.say(|_| {});
    assert!(matches!(&pane.sent()[..], [B::Hide { session }] if session == "a"));
}

#[gpui::test]
fn taking_over_from_the_card_gives_the_page_the_keys(cx: &mut TestAppContext) {
    let mut pane = Pane::with_calls(cx, vec![call(2, "browser_open", 1_000, None)]);
    pane.browser(Browser {
        driver: Driver::Agent,
        ..open("a")
    });
    pane.click("browser-card-drive");
    pane.visual.run_until_parked();
    pane.show_frame("a", 1);
    assert_eq!(pane.input("a"), [], "nothing until the user acts");
    pane.visual.simulate_keystrokes("x");
    assert!(!pane.input("a").is_empty());
}

#[gpui::test]
fn a_site_question_is_answered_on_the_card(cx: &mut TestAppContext) {
    let mut pane = Pane::with_calls(cx, vec![call(2, "browser_open", 1_000, None)]);
    pane.browser(asking("a"));
    assert!(pane.on_screen("browser-card-title"));
    assert!(
        !pane.on_screen("browser-card-watch"),
        "the answer comes first"
    );
    pane.sent();
    pane.click("browser-card-once");
    let sent = pane.sent();
    assert!(
        matches!(&sent[..], [B::DecideSite { session, allow: true, remember: false, .. }] if session == "a"),
        "{sent:?}"
    );
}

#[gpui::test]
fn a_finished_run_opens_its_recording(cx: &mut TestAppContext) {
    let mut pane = Pane::with_calls(
        cx,
        vec![
            call(2, "browser_open", 1_000, Some(500)),
            call(3, "browser_act", 3_000, Some(500)),
        ],
    );
    assert!(pane.on_screen("browser-card-finished"));
    assert!(!pane.on_screen("browser-card-play"), "none is known yet");
    let sent = pane.sent();
    assert!(matches!(&sent[..], [B::Recordings]), "{sent:?}");
    // Simplified chat folds the steps, and leaves the card.
    pane.workspace.update(&mut pane.visual, |ws, cx| {
        ws.settings.simplified_chat = true;
        cx.notify();
    });
    pane.say(|b| {
        b.available = Some(true);
        b.recordings = Some(Arc::new(Recordings {
            list: vec![recorded("r1")],
            bytes: 4096,
            keep_days: 7,
            on: true,
        }))
    });
    assert!(!pane.on_screen("tool-activity-group"));
    pane.click("browser-card-play");
    pane.visual.run_until_parked();
    let sent = pane.sent();
    assert!(
        sent.iter()
            .any(|c| matches!(c, B::Recording { id, from: 0, .. } if id == "r1")),
        "{sent:?}"
    );
    assert!(pane.on_screen("browser-pane"));
}

#[gpui::test]
fn a_chat_without_browser_calls_has_no_card(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    assert!(!pane.on_screen("browser-card"));
    assert_eq!(pane.sent().len(), 0);
}
