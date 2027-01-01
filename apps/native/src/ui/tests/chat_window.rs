//! A chat in a window of its own: how it gets there and back, and what
//! closing it waits for.
use super::split::{Fixture, four};
use super::*;
use wks_native::controller::ActionReceipt;

/// Move `session` to its own window, and give it its view there.
pub(super) fn move_out(f: &mut Fixture, session: &str) -> (Entity<Workspace>, VisualTestContext) {
    let window = f.window.clone();
    f.visual
        .update(|win, cx| window.update(cx, |this, cx| this.open_in_window(session, win, cx)));
    f.visual.run_until_parked();
    let chat = window
        .read_with(&f.visual, |this, _| this.chat_in_window(session).cloned())
        .expect("it has a window");
    let handle = chat
        .read_with(&f.visual, |this, _| this.main_window)
        .unwrap();
    let mut own = VisualTestContext::from_window(handle, &f.visual.cx);
    show(&mut own, &chat, four(session));
    (chat, own)
}

fn show(own: &mut VisualTestContext, chat: &Entity<Workspace>, view: View) {
    own.update(|window, cx| {
        chat.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    own.run_until_parked();
}

fn has_window(f: &Fixture, session: &str) -> bool {
    f.window
        .read_with(&f.visual, |this, _| this.chat_in_window(session).is_some())
}

fn windows(f: &Fixture) -> usize {
    f.visual.cx.windows().len()
}

#[gpui::test]
fn a_chat_moves_to_its_own_window_and_back(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    f.write(&window, "for a");
    f.selects();
    let before = windows(&f);
    let (chat, mut own) = move_out(&mut f, "a");
    assert_eq!(windows(&f), before + 1);
    assert_eq!(f.text(&chat), "for a", "what was typed goes along");
    let next = f.selects();
    assert_eq!(next.len(), 1);
    assert_ne!(next[0], "a", "the main window goes on with another");
    f.show(&next[0]);
    assert!(has_window(&f, "a"), "and that does not end it");
    assert!(f.split().is_none(), "it is no split");
    // Going to it brings its window forward; nothing is opened twice.
    f.visual
        .update(|win, cx| window.update(cx, |this, cx| this.go_to_session("a".into(), win, cx)));
    f.visual.run_until_parked();
    assert!(f.selects().is_empty());
    assert!(own.update(|window, _| window.is_window_active()));
    // The button in its corner brings it back, with its text.
    f.write(&window, "for the other");
    own.update(|win, cx| {
        chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("for a, more", win, cx))
        })
    });
    own.run_until_parked();
    click(&mut own, "leave-own-window");
    f.visual.run_until_parked();
    assert!(!has_window(&f, "a"));
    assert_eq!(windows(&f), before);
    assert_eq!(f.selects(), ["a"]);
    f.show("a");
    assert_eq!(f.text(&window), "for a, more");
}

/// Raised from a list narrowed to a count, it stays in that list as one
/// opened here does.
#[gpui::test]
fn a_raised_chat_stays_in_a_narrowed_list(cx: &mut TestAppContext) {
    use wks_native::kernel::sidebar::mark::Mark;
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    let _ = move_out(&mut f, "b");
    f.visual.update(|win, cx| {
        window.update(cx, |this, cx| {
            this.pick_mark(Some(Mark::Working), cx);
            assert!(!this.opened_since_pick(&"b".into()));
            this.go_to_session("b".into(), win, cx);
            assert!(this.opened_since_pick(&"b".into()));
        })
    });
}

/// Opened beside another chat, it leaves its window; moved to a window, it
/// leaves its split.
#[gpui::test]
fn a_chat_is_in_a_split_or_in_its_own_window(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    f.open("b");
    f.open("c");
    let before = windows(&f);
    move_out(&mut f, "b");
    f.settle();
    assert_eq!(f.split().unwrap().chats, ["a", "c"]);
    assert_eq!(f.sides().len(), 2, "one beside, one in its window");
    f.open("b");
    assert!(!has_window(&f, "b"));
    assert_eq!(windows(&f), before);
    assert_eq!(f.split().unwrap().chats.len(), 3);
}

#[gpui::test]
fn its_window_closes_once_what_it_sent_is_answered(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let before = windows(&f);
    let (chat, mut own) = move_out(&mut f, "b");
    own.update(|win, cx| {
        chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("on its way", win, cx));
            this.send(&SendMessage, win, cx);
        })
    });
    own.run_until_parked();
    own.simulate_close();
    f.visual.run_until_parked();
    assert!(has_window(&f, "b"), "it is still sending");
    let mut sent = four("b");
    sent.sessions.receipt = Some(ActionReceipt {
        number: 1,
        session: "b".into(),
        action: Action::Send("on its way".into()),
        error: None,
        refusal: None,
        delivered: Default::default(),
    });
    show(&mut own, &chat, sent);
    f.visual.run_until_parked();
    assert!(!has_window(&f, "b"));
    assert_eq!(windows(&f), before);
    assert_eq!(
        f.window
            .read_with(&f.visual, |this, _| this.chats_beside().len()),
        0
    );
}

/// Unsaved edits are asked about in the chat's own window, whichever window
/// closes; answering for the chat's closes that one alone.
#[gpui::test]
fn its_editor_is_asked_in_its_own_window(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let before = windows(&f);
    let (chat, mut own) = move_out(&mut f, "b");
    super::split::edit_in(&mut own, &chat, "b");
    own.simulate_close();
    own.run_until_parked();
    assert!(has_window(&f, "b"));
    click(&mut own, "file-viewer-prompt-cancel");
    // The main window asks there too, and closes with the answer.
    let window = f.window.clone();
    let closes = f
        .visual
        .update(|win, cx| window.update(cx, |this, cx| this.confirm_unsaved_close(win, cx)));
    assert!(!closes);
    own.run_until_parked();
    click(&mut own, "file-viewer-prompt-cancel");
    // It cannot be taken into the main window over its edits.
    f.open("b");
    assert!(has_window(&f, "b") && f.split().is_none());
    own.simulate_close();
    own.run_until_parked();
    click(&mut own, "file-viewer-prompt-discard");
    f.visual.run_until_parked();
    assert!(!has_window(&f, "b"));
    assert_eq!(windows(&f), before, "the app stays open");
}

#[gpui::test]
fn an_archived_chat_loses_its_window(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    move_out(&mut f, "b");
    f.show_view(&window, super::split::with_archive("a", 1, &["b"]));
    assert!(!has_window(&f, "b"));
}

/// A file opens beside the chat in its own window when that is wide enough,
/// over it when it is not; never in the main window.
#[gpui::test]
fn its_panels_are_in_its_own_window(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let (chat, mut own) = move_out(&mut f, "b");
    own.simulate_resize(size(px(1400.), px(800.)));
    super::split::edit_in(&mut own, &chat, "b");
    assert!(own.debug_bounds("file-viewer-panel").is_some());
    let place = bounds_of(&mut own, "side-chat");
    let panel = bounds_of(&mut own, "file-viewer-panel");
    assert!(place.right() <= panel.left() + px(1.) && place.left() < px(1.));
    assert!(!f.drawn("file-viewer-panel") && !f.drawn("file-viewer-backdrop"));
    own.simulate_resize(size(px(700.), px(800.)));
    own.run_until_parked();
    assert!(own.debug_bounds("file-viewer-backdrop").is_some());
}

/// Typing there is not for the main window, which stays where it is.
#[gpui::test]
fn a_click_on_its_composer_keeps_it_in_front(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let (_, mut own) = move_out(&mut f, "b");
    own.update(|window, _| window.activate_window());
    click(&mut own, "chat-composer");
    f.visual.run_until_parked();
    assert!(own.update(|window, _| window.is_window_active()));
}

/// Every way of going to a session brings its window forward; stepping
/// through the list passes it over.
#[gpui::test]
fn going_to_it_never_takes_it_out_of_its_window(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    move_out(&mut f, "b");
    f.selects();
    f.visual.update(|_, cx| {
        window.update(cx, |this, cx| this.command(Command::Select("b".into()), cx))
    });
    f.visual.run_until_parked();
    assert!(f.selects().is_empty());
    let waiting = |this: &Workspace| this.split.last_raised.clone();
    assert_eq!(
        window
            .read_with(&f.visual, |this, _| waiting(this))
            .as_deref(),
        Some("b")
    );
    let mut seen = Vec::new();
    for _ in 0..3 {
        f.visual
            .update(|_, cx| window.update(cx, |this, cx| this.move_selection(1, cx)));
        f.visual.run_until_parked();
        let to = f.selects();
        assert_eq!(to.len(), 1);
        f.show(&to[0]);
        seen.extend(to);
    }
    assert!(!seen.contains(&"b".to_owned()), "{seen:?}");
    seen.dedup();
    assert_eq!(seen.len(), 3, "it does not get stuck: {seen:?}");
    assert!(has_window(&f, "b"));
}

/// With no other session listed the main window stays on it: what is typed
/// in its own window is what is kept, and a note stands in for the chat.
#[gpui::test]
fn the_only_chat_leaves_a_note_behind(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    let mut only = four("a");
    Arc::make_mut(&mut only.sessions.roster).retain(|s| s.id.as_str() == "a");
    f.show_view(&window, only.clone());
    f.write(&window, "x");
    let (chat, mut own) = move_out(&mut f, "a");
    show(&mut own, &chat, only.clone());
    assert!(f.selects().is_empty(), "there is no other");
    own.update(|win, cx| {
        chat.update(cx, |this, cx| {
            this.composer
                .update(cx, |input, cx| input.set_value("a long draft", win, cx))
        })
    });
    own.run_until_parked();
    window.update(&mut f.visual, |this, cx| {
        assert_eq!(this.draft_of("a", cx), "a long draft");
        this.new_session = false;
        this.screen = Screen::Conversation;
        cx.notify();
    });
    f.show_view(&window, only);
    assert!(f.drawn("chat-elsewhere") && !f.drawn("chat-composer"));
    assert!(has_window(&f, "a"));
    click(&mut f.visual, "take-from-window");
    f.visual.run_until_parked();
    assert!(!has_window(&f, "a") && f.drawn("chat-composer"));
    assert_eq!(f.text(&window), "a long draft");
}

/// The answer is for the window that asked, and closes it only when nothing
/// else there is unfinished.
#[gpui::test]
fn an_answer_closes_the_window_that_asked(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let (b, mut own_b) = move_out(&mut f, "b");
    let (c, mut own_c) = move_out(&mut f, "c");
    super::split::edit_in(&mut own_b, &b, "b");
    super::split::edit_in(&mut own_c, &c, "c");
    own_b.simulate_close();
    own_b.run_until_parked();
    click(&mut own_b, "file-viewer-prompt-cancel");
    // Its edits are gone otherwise; it was not closed.
    let pane = b.read_with(&own_b, |this, _| this.showing_pane()).unwrap();
    own_b.update(|_, cx| pane.update(cx, |pane, _| pane.forget_edits_for_tests()));
    own_c.simulate_close();
    own_c.run_until_parked();
    c.update(&mut own_c, |this, _| this.spawn_pending = true);
    click(&mut own_c, "file-viewer-prompt-discard");
    f.visual.run_until_parked();
    assert!(
        has_window(&f, "b") && has_window(&f, "c"),
        "c is still sending"
    );
    // Its window goes with this.
    f.visual.update(|_, cx| {
        c.update(cx, |this, cx| {
            this.spawn_pending = false;
            cx.notify();
        })
    });
    f.visual.run_until_parked();
    assert!(has_window(&f, "b") && !has_window(&f, "c"));
}

/// Another chat cannot be opened beside one that is not there, and the main
/// window coming to its session by itself does not end its window.
#[gpui::test]
fn it_is_in_one_place_however_the_main_window_gets_there(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    move_out(&mut f, "a");
    let next = f.selects();
    f.show(&next[0]);
    // A launch was refused, or the session shown is gone: back to a.
    window.update(&mut f.visual, |this, _| this.navigation_selected = None);
    f.show("a");
    f.settle();
    assert!(has_window(&f, "a") && f.drawn("chat-elsewhere"));
    f.open("c");
    f.visual.run_until_parked();
    assert!(f.split().is_none() && has_window(&f, "a"));
    assert_eq!(f.selects(), ["c"], "by itself");
    f.show("c");
    f.settle();
    assert!(!f.drawn("chat-elsewhere") && f.drawn("chat-composer"));
}

/// With no other session to show, unsaved edits would be out of sight in the
/// main window: they come first.
#[gpui::test]
fn the_only_chat_stays_while_its_file_has_edits(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    let mut only = four("a");
    Arc::make_mut(&mut only.sessions.roster).retain(|s| s.id.as_str() == "a");
    f.show_view(&window, only);
    super::split::edit_in(&mut f.visual, &window, "a");
    f.visual
        .update(|win, cx| window.update(cx, |this, cx| this.open_in_window("a", win, cx)));
    f.visual.run_until_parked();
    assert!(!has_window(&f, "a"));
    window.read_with(&f.visual, |this, _| {
        assert!(
            this.extras.notice.contains("Save or discard"),
            "{}",
            this.extras.notice
        )
    });
}

/// Going to another session from the note is not for the chat in the window
/// it is about: the keyboard stays here.
#[gpui::test]
fn picking_another_leaves_its_window_alone(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 1700., None);
    let window = f.window.clone();
    move_out(&mut f, "a");
    let next = f.selects();
    f.show(&next[0]);
    window.update(&mut f.visual, |this, _| this.navigation_selected = None);
    f.show("a");
    f.settle();
    assert!(f.drawn("chat-elsewhere"));
    f.visual.update(|win, _| win.activate_window());
    f.visual.run_until_parked();
    f.visual.update(|win, cx| {
        window.update(cx, |this, cx| {
            this.split.last_raised = None;
            this.go_to_session("b".into(), win, cx);
            this.with_chat_in_use(win, cx, |chat, win, cx| chat.focus_editor(win, cx));
        })
    });
    f.visual.run_until_parked();
    assert_eq!(f.selects(), ["b"]);
    assert!(f.visual.update(|win, _| win.is_window_active()));
    let raised = window.read_with(&f.visual, |this, _| this.split.last_raised.clone());
    assert_eq!(raised, None);
}

/// The window's own chat of a split went to a window: the split goes on, and
/// takes another chat.
#[gpui::test]
fn a_split_whose_first_chat_left_takes_another(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, 2200., None);
    f.open("b");
    f.open("c");
    move_out(&mut f, "a");
    f.settle();
    f.open("d");
    let mut chats = f.split().expect("the split stays").chats;
    chats.sort();
    assert_eq!(chats, ["b", "c", "d"]);
    assert!(has_window(&f, "a"));
}
