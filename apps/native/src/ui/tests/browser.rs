//! The browser pane: opening it, what the user does on the page, site
//! questions, the frames' memory, and playing a recording back.
use super::*;
use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent, point};
use wks_native::browser::{
    self, Browser, BrowserState, Command as B, Driver, Go, OWN, Recording, RecordingPage,
    Recordings, SiteAsk, Step, Tab,
    frame::RawFrame,
    input::{Button, Input, MouseKind},
    pick::{Area, Picked, Shot},
};
use wks_native::conversation::transcript::Row;
use wks_native::sessions::attachments::AttachmentSource;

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
    /// say where its parts are. So nothing runs after it that could draw
    /// again, as a spinner's next frame would.
    fn redraw(&mut self) {
        self.visual.run_until_parked();
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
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

/// The agent hears which board it is, by the id its tools take: only on the
/// machine that has the board.
#[gpui::test]
fn an_element_of_a_board_names_the_board(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    let board = Some(("0123abcd".to_owned(), "The total".to_owned()));
    let workspace = pane.workspace.clone();
    for (session, id) in [("a", true), ("hub:peer/a", false)] {
        let picked = Picked {
            board: board.clone(),
            ..element()
        };
        let quote = pane.visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.hold_picked(session.into(), picked, "Shorter", false, window, cx);
                ws.unsent().quotes[session][0].clone()
            })
        });
        assert!(quote.starts_with("About an element on a board: Shorter"));
        assert!(quote.contains("Board: `The total`") && !quote.contains("Page: "));
        assert_eq!(quote.contains("read_board: `0123abcd`"), id, "{session}");
    }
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
fn element() -> Picked {
    Picked {
        label: "button#save".into(),
        area: Area {
            x: 20.,
            y: 40.,
            width: 80.,
            height: 30.,
        },
        selector: "#save".into(),
        html: "<button id=\"save\">Save</button>".into(),
        url: "http://localhost:3000/".into(),
        shot: Some(Shot {
            name: "Element.png".into(),
            bytes: Arc::new(vec![1, 2, 3]),
        }),
        ..Default::default()
    }
}

type Reply = async_channel::Sender<Result<Picked, String>>;

impl Pane {
    /// The points asked about, whether in full, and where the answers go.
    fn asked(&mut self) -> Vec<(f32, f32, bool, Reply)> {
        self.sent()
            .into_iter()
            .filter_map(|command| match command {
                B::Pick {
                    at, full, reply, ..
                } => Some((at.0, at.1, full, reply)),
                _ => None,
            })
            .collect()
    }

    fn hover(&mut self, x: f32, y: f32) {
        let at = self.at(x, y);
        self.visual.simulate_mouse_move(at, None, Modifiers::none());
    }

    /// Click the page at `x`, `y` and answer with `picked`.
    fn pick(&mut self, x: f32, y: f32, picked: Picked) {
        let at = self.at(x, y);
        self.asked();
        self.visual.simulate_click(at, Modifiers::none());
        let asked = self.asked();
        let full = asked
            .iter()
            .find(|ask| ask.2)
            .expect("a click asks for all");
        full.3.try_send(Ok(picked)).unwrap();
        self.visual.run_until_parked();
    }

    fn uploads(&mut self) -> Vec<(String, String)> {
        effects(&mut self.commands)
            .into_iter()
            .filter_map(|command| match command {
                Command::Request(ContextRequest::Sessions(SessionsRequest::Upload {
                    session,
                    source: AttachmentSource::Image { name, .. },
                })) => Some((session, name)),
                _ => None,
            })
            .collect()
    }
}

/// The user points at an element, says what about it, and the composer has
/// it: nothing reached the page and nothing was sent.
#[gpui::test]
fn an_element_is_picked_for_the_message(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.show_frame("a", 1);
    pane.click("browser-pick");
    assert!(pane.on_screen("browser-pick-hint"));
    pane.sent();

    // One question at a time, and then only about the newest place.
    pane.hover(30., 50.);
    pane.hover(31., 50.);
    pane.hover(60., 60.);
    let asked = pane.asked();
    assert_eq!(asked.len(), 1);
    assert!(near(asked[0].0, 30.) && !asked[0].2);
    asked[0].3.try_send(Ok(element())).unwrap();
    pane.visual.run_until_parked();
    let next = pane.asked();
    assert!(next.len() == 1 && near(next[0].0, 60.), "{}", next.len());
    let corner = pane.at(20., 40.);
    let outline = bounds_of(&mut pane.visual, "browser-pick-outline");
    assert!(
        near(outline.left().into(), corner.x.into()) && near(outline.top().into(), corner.y.into())
    );

    pane.pick(60., 60., element());
    // A late answer about pointing changes nothing.
    let _ = next[0].3.try_send(Err("gone".into()));
    pane.visual.run_until_parked();
    assert!(pane.on_screen("browser-pick-card"));
    assert!(pane.input("a").is_empty(), "the page heard none of it");
    pane.visual.simulate_input("make it bigger");
    press(&mut pane.visual, "enter");
    assert!(!pane.on_screen("browser-pick-card"));
    pane.workspace.read_with(&pane.visual, |ws, cx| {
        let quotes = ws.draft_quotes();
        assert_eq!(quotes.len(), 1);
        assert_eq!(
            browser::pick::read(&quotes[0]),
            Some(("button#save", "make it bigger"))
        );
        assert!(quotes[0].contains("Picture: the image attached for it, if there is one"));
        assert!(ws.uploading());
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
    });
    assert_eq!(pane.uploads(), [("a".to_owned(), "Element.png".to_owned())]);
    assert!(pane.on_screen("draft-quote-0"));
    pane.visual.simulate_input("typed next");
    pane.workspace.read_with(&pane.visual, |ws, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "typed next");
    });
}

#[gpui::test]
fn picking_stops_with_escape_and_says_what_failed(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open("a"));
    pane.toggle();
    pane.show_frame("a", 1);
    pane.click("browser-page");
    pane.input("a");
    press(&mut pane.visual, "ctrl-shift-c");
    assert!(pane.on_screen("browser-pick-hint"));
    let at = pane.at(60., 60.);
    pane.asked();
    pane.visual.simulate_click(at, Modifiers::none());
    let asked = pane.asked();
    let full = asked.iter().find(|ask| ask.2).unwrap();
    full.3
        .try_send(Err("There is nothing to pick there.".into()))
        .unwrap();
    pane.visual.run_until_parked();
    assert!(pane.on_screen("browser-pick-hint"), "it can be tried again");
    let elsewhere = pane.at(90., 90.);
    pane.visual
        .simulate_mouse_move(elsewhere, None, Modifiers::none());
    assert!(
        pane.asked().iter().any(|ask| !ask.2),
        "the outline follows the pointer again"
    );
    pane.pick(60., 60., element());
    press(&mut pane.visual, "escape");
    assert!(!pane.on_screen("browser-pick-card"));
    press(&mut pane.visual, "ctrl-shift-c");
    press(&mut pane.visual, "escape");
    assert!(!pane.on_screen("browser-pick-hint"));
    assert!(pane.input("a").is_empty(), "nor did the page get the keys");
    pane.workspace
        .read_with(&pane.visual, |ws, _| assert!(ws.draft_quotes().is_empty()));
}

/// The user's own browser is for the chat beside it; without one there is
/// nobody to tell.
#[gpui::test]
fn an_element_of_ones_own_page_goes_to_the_open_chat(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    pane.browser(open(OWN));
    let workspace = pane.workspace.clone();
    pane.visual
        .update(|window, cx| workspace.update(cx, |ws, cx| ws.show_own_browser(window, cx)));
    pane.show_frame(OWN, 1);
    pane.click("browser-pick");
    let withheld = Picked {
        shot: None,
        withheld: true,
        ..element()
    };
    pane.pick(60., 60., withheld);
    pane.click("browser-pick-add");
    pane.workspace.read_with(&pane.visual, |ws, _| {
        assert_eq!(ws.unsent().quotes["a"].len(), 1);
        assert!(ws.unsent().quotes["a"][0].ends_with("Picture: none, it could show a password"));
        assert!(!ws.uploading());
    });

    pane.view.sessions.selected = None;
    pane.say(|_| {});
    pane.show_frame(OWN, 2);
    pane.click("browser-pick");
    assert!(!pane.on_screen("browser-pick-hint"));
}

/// Two pictures one after the other: the second waits for the first.
#[gpui::test]
fn uploads_wait_for_each_other(cx: &mut TestAppContext) {
    let mut pane = Pane::new(cx);
    let image = |name: &str| AttachmentSource::Image {
        name: name.into(),
        bytes: Arc::new(vec![1]),
    };
    let workspace = pane.workspace.clone();
    pane.visual.update(|_, cx| {
        workspace.update(cx, |ws, cx| {
            ws.upload("a".into(), image("one.png"), cx);
            ws.upload("a".into(), image("two.png"), cx);
        })
    });
    assert_eq!(pane.uploads(), [("a".to_owned(), "one.png".to_owned())]);
    for (number, name, next) in [(1, "one.png", Some("two.png")), (2, "two.png", None)] {
        request_state(
            &workspace,
            &mut pane.visual,
            ContextRequest::Sessions(SessionsRequest::Upload {
                session: "a".into(),
                source: image(name),
            }),
            number,
            serde_json::json!({"name": name, "path": format!("/up/{name}"), "size": 1}),
        );
        pane.visual.run_until_parked();
        let sent: Vec<_> = pane.uploads().into_iter().map(|(_, name)| name).collect();
        assert_eq!(sent.first().map(String::as_str), next);
    }
    workspace.read_with(&pane.visual, |ws, _| {
        assert!(!ws.uploading());
        assert_eq!(ws.unsent().attachments["a"].len(), 2);
    });
}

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

/// The page of a linked machine: it stands still while that machine is gone,
/// and is taken off the screen when it may not be seen here any more.
#[gpui::test]
fn a_linked_page_does_not_look_alive_when_it_cannot_be_used(cx: &mut TestAppContext) {
    const THERE: &str = "hub:studio/a";
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].id = THERE.into();
    view.sessions.selected = Some(THERE.into());
    let mut pane = Pane::with(cx, view);
    let link = |pane: &mut Pane, connected| {
        let link = wks_native::topology::federation::Link {
            connected,
            ..Default::default()
        };
        let links = &mut pane.view.topology.peers.links;
        links.insert("studio".into(), link);
        pane.say(|_| ());
    };
    link(&mut pane, true);
    pane.browser(open(THERE));
    pane.toggle();
    pane.show_frame(THERE, 1);
    assert!(!pane.on_screen("browser-notice"));
    pane.click("browser-new-tab");
    let navigates = |sent: Vec<B>| sent.iter().any(|c| matches!(c, B::Navigate { .. }));
    assert!(navigates(pane.sent()));

    link(&mut pane, false);
    assert!(pane.on_screen("browser-notice"));
    pane.click("browser-new-tab");
    pane.click("browser-page");
    pane.visual.simulate_input("x");
    assert!(!navigates(pane.sent()) && pane.input(THERE).is_empty());

    link(&mut pane, true);
    assert!(!pane.on_screen("browser-notice"));
    pane.say(|b| {
        b.browsers.remove(THERE);
        b.refused.insert(THERE.into(), "From studio: no".into());
    });
    assert!(pane.on_screen("browser-error"));
    // One that was still on its way does not bring the page back.
    pane.show_frame(THERE, 2);
    assert!(pane.on_screen("browser-error"));
    pane.say(|b| b.refused.clear());
    pane.browser(open(THERE));
    pane.show_frame(THERE, 3);
    assert!(!pane.on_screen("browser-error") && !pane.on_screen("browser-loading"));
}

/// A session that does not run has no browser: none is offered.
#[gpui::test]
fn a_stopped_session_invites_no_address(cx: &mut TestAppContext) {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].mode = Some("stopped".into());
    let mut pane = Pane::with(cx, view);
    pane.visual.simulate_resize(size(px(1800.), px(1000.)));
    pane.toggle();
    assert!(pane.on_screen("browser-at-rest") && !pane.on_screen("browser-empty"));
    pane.sent();
    pane.click("browser-address");
    pane.visual.simulate_input(":3000");
    press(&mut pane.visual, "enter");
    let sent = pane.sent();
    assert!(
        !sent.iter().any(|c| matches!(c, B::Navigate { .. })),
        "{sent:?}"
    );
    // Its recordings are still there to see.
    pane.click("browser-recordings");
    assert!(pane.on_screen("recordings-back"));
    pane.click("recordings-back");
    // It runs again, and stops again: seen without anything else to redraw.
    for (mode, says) in [("input", "browser-empty"), ("stopped", "browser-at-rest")] {
        pane.visual.update(|window, _| window.clear_debug_bounds());
        Arc::make_mut(&mut pane.view.sessions.roster)[0].mode = Some(mode.into());
        pane.say(|_| ());
        assert!(pane.visual.debug_bounds(says).is_some(), "{mode}");
    }
    // What it left open is still shown.
    pane.browser(open("a"));
    assert!(!pane.on_screen("browser-at-rest"));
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
