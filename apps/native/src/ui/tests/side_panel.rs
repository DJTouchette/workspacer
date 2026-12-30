//! The place beside the chats for a file, a page or tasks: whose it is, and
//! what happens where it does not fit.
use super::split::{Fixture, four};
use super::*;

const TEXT: &str = "one\n";

/// A window with a and b side by side, and room for a file beside them.
fn pair(cx: &mut TestAppContext, width: f32) -> (Fixture, Entity<Workspace>) {
    let mut f = Fixture::new(cx, width, None);
    f.open("b");
    let b = f.chat("b");
    (f, b)
}

/// `session`'s agent named a file, and its chat opens it.
fn open_file(f: &mut Fixture, chat: &Entity<Workspace>, session: &str) {
    open_named(f, chat, session, "/repo/src/lib.rs", 1);
}

fn open_named(f: &mut Fixture, chat: &Entity<Workspace>, session: &str, file: &str, number: u64) {
    preview_state(
        chat,
        &mut f.visual,
        session,
        file_target(file),
        number,
        false,
        None,
        serde_json::json!({"contents": TEXT, "size": TEXT.len()}),
    );
    settle(&mut f.visual);
    f.settle();
}

fn has_file(f: &Fixture, chat: &Entity<Workspace>) -> bool {
    chat.read_with(&f.visual, |this, _| this.file_viewer().is_some())
}

fn toggle_tasks(f: &mut Fixture, chat: &Entity<Workspace>) {
    f.visual
        .update(|win, cx| chat.update(cx, |this, cx| this.toggle_tasks(win, cx)));
    settle(&mut f.visual);
    f.settle();
}

fn tasks_open(f: &Fixture, chat: &Entity<Workspace>) -> bool {
    chat.read_with(&f.visual, |this, _| this.tasks_showing())
}

/// It is the chat's that last opened something there; using another chat
/// leaves it, and closing it gives the room back.
#[gpui::test]
fn the_place_is_the_chats_that_opened_last(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 2200.);
    let window = f.window.clone();
    let wide = f.place("b").size.width;
    open_file(&mut f, &b, "b");
    assert!(has_file(&f, &b) && !f.drawn("file-viewer-backdrop"));
    assert!(f.drawn("file-viewer-panel"), "docked");
    let panel = bounds_of(&mut f.visual, "file-viewer-panel");
    assert!(f.place("b").right() <= panel.left() + px(1.));
    assert!(f.place("b").size.width < wide);
    // Going to a leaves it where it is.
    press(&mut f.visual, "ctrl-alt-left");
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("a"));
    assert!(has_file(&f, &b));
    assert!(f.drawn("file-viewer-panel"), "still docked");
    assert_eq!(bounds_of(&mut f.visual, "file-viewer-panel"), panel);
    // What a opens takes its place.
    toggle_tasks(&mut f, &window);
    assert!(tasks_open(&f, &window) && !has_file(&f, &b));
    assert!(f.drawn("tasks-panel") && !f.drawn("file-viewer-panel"));
    // And b takes it back.
    toggle_tasks(&mut f, &b);
    assert!(tasks_open(&f, &b) && !tasks_open(&f, &window));
    assert!(f.drawn("tasks-panel") && !f.drawn("tasks-backdrop"));
    toggle_tasks(&mut f, &b);
    assert!(!f.drawn("tasks-panel"));
    assert_eq!(f.place("b").size.width, wide);
}

/// Unsaved edits are asked about, and keep the place meanwhile: what the
/// other chat opened is over that chat.
#[gpui::test]
fn unsaved_edits_keep_the_place(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 2200.);
    let window = f.window.clone();
    open_file(&mut f, &b, "b");
    let at = bounds_of(&mut f.visual, "file-viewer-panel").center();
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.visual.simulate_input("X");
    f.visual.run_until_parked();
    let pane = pane_of(&b, &f.visual);
    assert!(pane.read_with(&f.visual, |pane, _| pane.dirty()));
    toggle_tasks(&mut f, &window);
    assert!(has_file(&f, &b), "it asks first");
    assert!(tasks_open(&f, &window));
    assert!(f.drawn("file-viewer-panel"), "docked still");
    assert!(f.drawn("tasks-backdrop"), "over its own chat");
    let (over, a) = (bounds_of(&mut f.visual, "tasks-backdrop"), f.place("a"));
    assert!(over.left() >= a.left() - px(1.) && over.right() <= a.right() + px(1.));
    // Once the file is closed, the tasks have the place.
    click(&mut f.visual, "file-viewer-prompt-discard");
    settle(&mut f.visual);
    f.settle();
    assert!(f.drawn("tasks-panel") && !f.drawn("tasks-backdrop"));
}

/// Two chats and a file need more room than there is: the file is over the
/// chat it belongs to, and the other one can be used.
#[gpui::test]
fn without_the_room_a_panel_is_over_its_own_chat(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 1300.);
    toggle_tasks(&mut f, &b);
    assert!(f.drawn("tasks-backdrop") && !f.drawn("tasks-panel"));
    let over = bounds_of(&mut f.visual, "tasks-backdrop");
    let (a, place) = (f.place("a"), f.place("b"));
    assert!(over.left() >= a.right() - px(1.) && over.right() <= place.right() + px(1.));
    press(&mut f.visual, "ctrl-alt-left");
    f.settle();
    f.visual.simulate_input("for a");
    let window = f.window.clone();
    assert_eq!(f.text(&window), "for a");
    assert!(tasks_open(&f, &b));
}

/// Keys typed in the file of a chat beside the window's own are the file's.
#[gpui::test]
fn a_docked_file_of_a_chat_beside_has_its_keys(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 2200.);
    let window = f.window.clone();
    open_file(&mut f, &b, "b");
    let at = bounds_of(&mut f.visual, "file-viewer-panel").center();
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.visual.run_until_parked();
    f.selects();
    for keys in ["ctrl-n", "alt-down", "x"] {
        press(&mut f.visual, keys);
        f.settle();
        assert!(f.selects().is_empty(), "{keys} reached the window");
        let (a, beside) = (f.text(&window), f.text(&b));
        assert_eq!((a.as_str(), beside.as_str()), ("", ""), "{keys}");
        assert!(has_file(&f, &b), "{keys}");
    }
    assert_eq!(f.split().unwrap().active(), Some("b"));
}

/// A page about a chat's session has the whole place, as one of the
/// window's own has, and going to another chat closes it.
#[gpui::test]
fn a_page_of_a_chat_covers_the_split(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 1700.);
    let both = f.place("a").union(&f.place("b"));
    f.visual
        .update(|win, cx| b.update(cx, |this, cx| this.show_screen(Screen::Session, win, cx)));
    f.settle();
    assert_eq!(f.place("b"), both);
    assert!(!f.drawn("split-chat-a"));
    press(&mut f.visual, "ctrl-alt-left");
    f.settle();
    assert!(f.drawn("split-chat-a") && f.drawn("split-chat-b"));
    b.read_with(&f.visual, |this, _| {
        assert!(this.screen == Screen::Conversation)
    });
}

/// Each chat has its own browser, and the pane is drawn for the chat it is
/// docked for.
#[gpui::test]
fn each_chat_has_its_own_browser(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 2200.);
    let window = f.window.clone();
    press(&mut f.visual, "ctrl-shift-b");
    f.settle();
    let showing = |f: &Fixture, chat: &Entity<Workspace>| {
        chat.read_with(&f.visual, |this, _| this.browser_showing())
    };
    assert!(showing(&f, &b) && !showing(&f, &window));
    assert!(f.drawn("browser-slot"));
    let slot = bounds_of(&mut f.visual, "browser-slot");
    assert!(slot.left() >= f.place("b").right() - px(1.));
    // Off the screen it is not read.
    f.window.clone().update(&mut f.visual, |this, cx| {
        this.command(Command::Select("d".into()), cx)
    });
    f.show_view(&window, four("d"));
    assert!(!showing(&f, &b) && !f.drawn("browser-slot"));
}

/// The chat that loses the place does not pull the keyboard back to it.
#[gpui::test]
fn losing_the_place_leaves_the_keyboard(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 1300.);
    let window = f.window.clone();
    // Over its chat, b's file has the keyboard.
    open_file(&mut f, &b, "b");
    f.visual
        .update(|win, cx| assert!(b.read(cx).viewer_has_focus(win, cx)));
    press(&mut f.visual, "ctrl-alt-left");
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("a"));
    f.visual.simulate_input("for ");
    assert_eq!(f.text(&window), "for ");
    toggle_tasks(&mut f, &window);
    assert!(tasks_open(&f, &window));
    assert!(!has_file(&f, &b));
    // There is no room beside the chats: the tasks lie over a, and nothing is
    // typed behind them.
    f.settle();
    assert!(f.drawn("tasks-sheet"));
    f.visual.simulate_input("z");
    f.settle();
    assert_eq!((f.text(&window), f.text(&b)), ("for ".into(), "".into()));
    toggle_tasks(&mut f, &window);
    f.settle();
    f.visual.simulate_input("a");
    f.settle();
    assert_eq!(f.text(&window), "for a");
    assert_eq!(f.text(&b), "");
    assert_eq!(f.split().unwrap().active(), Some("a"));
}

/// A file over the window's own chat covers that chat alone: the switcher and
/// the other chat can be typed in.
#[gpui::test]
fn a_file_over_a_chat_leaves_the_switcher_its_keys(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 1300.);
    let window = f.window.clone();
    press(&mut f.visual, "ctrl-alt-left");
    f.settle();
    open_file(&mut f, &window, "a");
    assert!(f.drawn("file-viewer-backdrop"));
    f.visual
        .update(|win, cx| assert!(window.read(cx).viewer_has_focus(win, cx)));
    press(&mut f.visual, "ctrl-alt-right");
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("b"));
    press(&mut f.visual, "ctrl-k");
    window.read_with(&f.visual, |this, _| assert!(this.omni.open));
    f.visual.simulate_input("cha");
    f.settle();
    // Nor does news from the hub take them.
    let mut news = window.read_with(&f.visual, |this, _| (*this.view).clone());
    news.sessions.roster = four("a").sessions.roster;
    f.show_view(&window, news);
    f.visual.simulate_input("t");
    window.read_with(&f.visual, |this, cx| {
        assert_eq!(this.omni.query.read(cx).value().as_ref(), "chat");
    });
    let pane = pane_of(&window, &f.visual);
    assert!(!pane.read_with(&f.visual, |pane, _| pane.dirty()));
    press(&mut f.visual, "escape");
    f.settle();
    f.visual.simulate_input("for b");
    assert_eq!(f.text(&b), "for b");
}

/// A chat that comes back from behind a page does not take the place from
/// what was opened since.
#[gpui::test]
fn coming_back_does_not_take_the_place(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 2200.);
    let window = f.window.clone();
    toggle_tasks(&mut f, &window);
    let page = |f: &mut Fixture, screen: Screen| {
        f.visual
            .update(|win, cx| b.update(cx, |this, cx| this.show_screen(screen, win, cx)));
        f.settle();
    };
    page(&mut f, Screen::Session);
    open_file(&mut f, &b, "b");
    page(&mut f, Screen::Conversation);
    assert!(has_file(&f, &b) && !tasks_open(&f, &window));
    assert!(f.drawn("file-viewer-panel"));
}

/// A chat closed with its page open takes the page with it.
#[gpui::test]
fn a_page_goes_with_its_chat(cx: &mut TestAppContext) {
    let (mut f, _) = pair(cx, 1700.);
    f.open("c");
    let c = f.chat("c");
    f.visual
        .update(|win, cx| c.update(cx, |this, cx| this.show_screen(Screen::Session, win, cx)));
    f.settle();
    assert!(!f.drawn("split-chat-a"));
    f.visual.update(|win, cx| {
        f.window
            .update(cx, |this, cx| this.close_chat_in_use(win, cx))
    });
    f.settle();
    assert_eq!(f.split().unwrap().chats, ["a", "b"]);
    assert!(f.drawn("split-chat-a") && f.drawn("split-chat-b"));
}

/// The keyboard in a chat's panel puts that chat in use.
#[gpui::test]
fn a_panel_in_use_is_its_chats(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 2200.);
    open_file(&mut f, &b, "b");
    press(&mut f.visual, "ctrl-alt-left");
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("a"));
    let at = bounds_of(&mut f.visual, "file-viewer-panel").center();
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("b"));
    f.visual
        .update(|win, cx| assert!(b.read(cx).viewer_has_focus(win, cx)));
}

/// A browser in a window of its own is brought forward from any chat, and
/// docks beside its session wherever that is.
#[gpui::test]
fn a_popped_out_browser_is_every_chats(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 2200., None);
    let window = f.window.clone();
    press(&mut f.visual, "ctrl-shift-b");
    f.settle();
    let act = |f: &mut Fixture,
               chat: &Entity<Workspace>,
               act: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
        f.visual
            .update(|win, cx| chat.update(cx, |this, cx| act(this, win, cx)));
        f.settle();
    };
    act(&mut f, &window, Workspace::pop_out_browser);
    f.show("b");
    f.open("a");
    let a = f.chat("a");
    act(&mut f, &a, Workspace::show_browser);
    let showing = |f: &Fixture| a.read_with(&f.visual, |this, _| this.browser_showing());
    assert!(!showing(&f), "it is in its window");
    act(&mut f, &window, Workspace::dock_browser);
    assert!(showing(&f));
    assert!(!window.read_with(&f.visual, |this, _| this.browser_in_window()));
}

/// Another file in the panel a chat has open already is news as well.
#[gpui::test]
fn another_file_takes_the_place(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 1300.);
    let window = f.window.clone();
    open_file(&mut f, &window, "a");
    toggle_tasks(&mut f, &b);
    open_named(&mut f, &window, "a", "/repo/src/other.rs", 2);
    f.visual.simulate_resize(size(px(2200.), px(900.)));
    f.settle();
    assert!(has_file(&f, &window) && !tasks_open(&f, &b));
}

/// A file whose edits are gone gives its place to what is opened next.
#[gpui::test]
fn a_file_without_edits_keeps_nothing(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 2200.);
    let window = f.window.clone();
    open_file(&mut f, &b, "b");
    let at = bounds_of(&mut f.visual, "file-viewer-panel").center();
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.visual.simulate_input("X");
    f.visual.run_until_parked();
    toggle_tasks(&mut f, &window);
    assert!(has_file(&f, &b) && f.drawn("tasks-backdrop"));
    click(&mut f.visual, "file-viewer-prompt-cancel");
    let pane = pane_of(&b, &f.visual);
    f.visual.update(|win, cx| {
        let editor = pane.read(cx).editor().unwrap().clone();
        editor.update(cx, |input, cx| input.set_value(TEXT, win, cx))
    });
    f.settle();
    assert!(!pane.read_with(&f.visual, |pane, _| pane.dirty()));
    assert!(has_file(&f, &b), "nothing new was opened");
    open_file(&mut f, &window, "a");
    assert!(has_file(&f, &window) && !has_file(&f, &b));
}

/// A page that asks something takes the tasks' place, like one opened by
/// hand.
#[gpui::test]
fn the_browser_of_an_alert_takes_the_tasks_place(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    toggle_tasks(&mut f, &window);
    assert!(tasks_open(&f, &window));
    f.visual.update(|win, cx| {
        window.update(cx, |this, cx| {
            this.open_alerted_browser("a".into(), win, cx)
        })
    });
    f.settle();
    assert!(!tasks_open(&f, &window));
    assert!(window.read_with(&f.visual, |this, _| this.browser_showing()));
}

/// A page meant for a chat of a split opens for that chat, whichever is in
/// use; one for a session outside it leaves the split's chats alone.
#[gpui::test]
fn a_page_opens_beside_its_own_chat_of_a_split(cx: &mut TestAppContext) {
    let (mut f, b) = pair(cx, 2200.);
    let window = f.window.clone();
    press(&mut f.visual, "ctrl-alt-left");
    f.settle();
    assert_eq!(f.split().unwrap().active(), Some("a"));
    let open = |f: &mut Fixture, session: &str| {
        f.visual.update(|win, cx| {
            window.update(cx, |this, cx| {
                this.open_in_session_browser(session.into(), "http://localhost:4000/", win, cx)
            })
        });
        f.settle();
    };
    let showing = |f: &Fixture, chat: &Entity<Workspace>| {
        chat.read_with(&f.visual, |this, _| this.browser_showing())
    };
    // From a page over the split, as Running servers is: b's own connection
    // is told, though b is not on screen yet.
    let (controller, mut told_b, _views) = wks_native::controller::Controller::test_channels();
    b.update(&mut f.visual, |this, _| this.controller = controller);
    f.visual
        .update(|win, cx| window.update(cx, |this, cx| this.show_screen(Screen::Servers, win, cx)));
    f.settle();
    open(&mut f, "b");
    assert_eq!(f.split().unwrap().active(), Some("b"));
    assert!(showing(&f, &b) && !showing(&f, &window));
    use wks_native::browser::Command as B;
    let sent = effects(&mut told_b);
    assert!(
        { sent.iter() }
            .any(|c| matches!(c, Command::Browser(B::Navigate { session, .. }) if session == "b"))
    );
    open(&mut f, "d");
    f.show_view(&window, four("d"));
    assert!(showing(&f, &window) && !showing(&f, &b));
    window.read_with(&f.visual, |this, _| {
        assert_eq!(this.browser_session(), "d");
    });
}

/// Unsaved edits keep the place from a page of their own chat, and then the
/// agent's browser is not sent anywhere unseen.
#[gpui::test]
fn a_page_behind_unsaved_edits_is_not_opened(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    open_file(&mut f, &window, "a");
    let at = bounds_of(&mut f.visual, "file-viewer-panel").center();
    f.visual.simulate_click(at, gpui::Modifiers::default());
    f.visual.simulate_input("X");
    f.visual.run_until_parked();
    let opened = |f: &mut Fixture| {
        f.visual.update(|win, cx| {
            window.update(cx, |this, cx| {
                this.open_in_session_browser("a".into(), "http://localhost:4000/", win, cx)
            })
        });
        f.settle();
        window.read_with(&f.visual, |this, _| this.browser_showing())
    };
    let sent = |f: &mut Fixture| {
        let sent = effects(&mut f.commands).into_iter();
        sent.filter(|c| {
            matches!(
                c,
                Command::Browser(wks_native::browser::Command::Navigate { .. })
            )
        })
        .count()
    };
    assert!(!opened(&mut f) && has_file(&f, &window));
    assert_eq!(sent(&mut f), 0);
    click(&mut f.visual, "file-viewer-prompt-discard");
    settle(&mut f.visual);
    f.settle();
    assert!(opened(&mut f));
    assert_eq!(sent(&mut f), 1);
}
