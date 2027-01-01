//! The sidebar's right-click menus and Ctrl+K's "This chat" from the keyboard.
use super::*;
use wks_native::{
    requests::SessionsRequest,
    sessions::{requests::TriageChange, sets::TriageSet},
};

/// Alpha open in a window of `height`, on a hub that keeps triage.
fn open(
    cx: &mut TestAppContext,
    height: f32,
) -> (
    Entity<Workspace>,
    VisualTestContext,
    tokio::sync::mpsc::Receiver<Command>,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(height)));
    let mut view = state("a");
    view.sessions.set_triage(Some(TriageSet {
        version: 1,
        ..Default::default()
    }));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view), window, cx);
            window.focus(&this.focus);
        });
    });
    visual.run_until_parked();
    let _ = effects(&mut commands);
    (workspace, visual, commands)
}

fn right_click(visual: &mut VisualTestContext, selector: &'static str) {
    let at = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_mouse_down(at, gpui::MouseButton::Right, Default::default());
    visual.simulate_mouse_up(at, gpui::MouseButton::Right, Default::default());
    visual.run_until_parked();
}

fn triage(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<TriageChange> {
    effects(commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::Request(ContextRequest::Sessions(SessionsRequest::ChangeTriage {
                change,
            })) => Some(change),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn arrows_and_enter_work_a_right_click_menu(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = open(cx, 700.);
    let rows = |this: &Workspace, cx: &App| {
        let session = &this.view.sessions.roster[1];
        this.session_menu_items(session, "b", cx)
    };
    let items = workspace.read_with(&visual, rows);
    let pin = items.iter().position(|i| i.id() == "pin").unwrap();

    right_click(&mut visual, "sidebar-session-1");
    for _ in 0..=pin {
        press(&mut visual, "down");
    }
    press(&mut visual, "enter");
    assert_eq!(
        triage(&mut commands),
        [TriageChange::Pin {
            session: "b".into()
        }]
    );
    workspace.read_with(&visual, |this, _| assert!(this.session_menu.is_none()));

    // Tab goes round the rows, never to what is behind.
    right_click(&mut visual, "sidebar-session-1");
    for _ in 0..items.len() + pin + 1 {
        press(&mut visual, "tab");
    }
    press(&mut visual, "enter");
    assert_eq!(triage(&mut commands).len(), 1);

    // Up from the top is the last row.
    right_click(&mut visual, "sidebar-session-1");
    press(&mut visual, "up");
    press(&mut visual, "enter");
    workspace.read_with(&visual, |this, _| assert!(this.archived("b")));

    right_click(&mut visual, "sidebar-session-0");
    press(&mut visual, "escape");
    workspace.read_with(&visual, |this, _| assert!(this.session_menu.is_none()));
    // And the window's keys work again.
    press(&mut visual, "ctrl-k");
    workspace.read_with(&visual, |this, _| assert!(this.omni.open));
}

/// A row that comes while the menu is open takes no other's place under
/// Enter, and one that goes leaves the keyboard in the menu.
#[gpui::test]
fn a_menu_that_changes_keeps_the_key_on_its_row(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = open(cx, 700.);
    let mode = |visual: &mut VisualTestContext, mode: &str| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                Arc::make_mut(&mut view.sessions.roster)[1].mode = Some(mode.into());
                this.update_view(Arc::new(view), window, cx);
            })
        });
        visual.run_until_parked();
    };
    let to = |visual: &mut VisualTestContext, id: &str| {
        let items = workspace.read_with(visual, |this, cx| {
            this.session_menu_items(&this.view.sessions.roster[1], "b", cx)
        });
        for _ in 0..=items.iter().position(|i| i.id() == id).unwrap() {
            press(visual, "down");
        }
    };
    mode(&mut visual, "input");
    right_click(&mut visual, "sidebar-session-1");
    to(&mut visual, "pin");
    mode(&mut visual, "responding");
    assert!(visual.debug_bounds("session-menu-stop").is_some());
    press(&mut visual, "enter");
    assert_eq!(triage(&mut commands).len(), 1, "still Pin");

    right_click(&mut visual, "sidebar-session-1");
    to(&mut visual, "stop");
    mode(&mut visual, "input");
    let _ = effects(&mut commands);
    press(&mut visual, "enter");
    workspace.read_with(&visual, |this, _| assert!(this.session_menu.is_some()));
    assert!(effects(&mut commands).is_empty());
    press(&mut visual, "escape");
    workspace.read_with(&visual, |this, _| assert!(this.session_menu.is_none()));
}

/// The row the arrows go to is brought into a menu that scrolls.
#[gpui::test]
fn arrows_scroll_a_menu_too_tall_for_the_window(cx: &mut TestAppContext) {
    let (_workspace, mut visual, _commands) = open(cx, 700.);
    right_click(&mut visual, "sidebar-session-1");
    visual.simulate_resize(size(px(1000.), px(240.)));
    visual.run_until_parked();
    let menu = visual.debug_bounds("session-menu").unwrap();
    let archive = |visual: &mut VisualTestContext| {
        visual
            .debug_bounds("session-menu-archive")
            .unwrap()
            .bottom()
    };
    assert!(archive(&mut visual) > menu.bottom());
    press(&mut visual, "up");
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    assert!(archive(&mut visual) <= menu.bottom());
}

#[gpui::test]
fn ctrl_k_offers_what_the_open_chats_menu_does(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = open(cx, 900.);
    let mut pick = |query: &str, item: &'static str| {
        press(&mut visual, "ctrl-k");
        visual.simulate_input(query);
        visual.run_until_parked();
        click(&mut visual, item);
        triage(&mut commands)
    };
    let a = || "a".to_owned();
    assert_eq!(
        pick("pin", "omni-item-chat-pin"),
        [TriageChange::Pin { session: a() }]
    );
    assert_eq!(
        pick("mark done", "omni-item-chat-done"),
        [TriageChange::Done { session: a() }]
    );
    assert_eq!(
        pick("do later", "omni-item-chat-later-open"),
        [TriageChange::Later {
            session: a(),
            until: None,
        }]
    );
    pick("rename", "omni-item-chat-rename");
    workspace.read_with(&visual, |this, _| assert_eq!(this.screen, Screen::Session));

    // A word that they are about, but not called, offers none of them.
    for word in ["end", "hide", "session"] {
        press(&mut visual, "ctrl-k");
        visual.simulate_input(word);
        visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("omni-palette").is_some());
        for item in ["omni-item-chat-archive", "omni-item-chat-done"] {
            assert!(visual.debug_bounds(item).is_none(), "{word}: {item}");
        }
        press(&mut visual, "escape");
    }

    // A chat whose title was typed still comes before them.
    press(&mut visual, "ctrl-k");
    visual.simulate_input("a");
    visual.run_until_parked();
    let top = |visual: &mut VisualTestContext, id| visual.debug_bounds(id).unwrap().top();
    assert!(top(&mut visual, "omni-item-session-a") < top(&mut visual, "omni-item-chat-archive"));
}

/// A tooltip that was about to show when the menu opened does not cover it.
#[gpui::test]
fn a_menu_keeps_the_tooltip_of_what_it_covers_away(cx: &mut TestAppContext) {
    let (_workspace, mut visual, _commands) = open(cx, 700.);
    let wait = |visual: &mut VisualTestContext| {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        visual.update(|window, _| window.rendered_fills().len())
    };
    let at = visual.debug_bounds("sidebar-session-1").unwrap().center();
    visual.simulate_mouse_move(at, None, Default::default());
    let before = visual.update(|window, _| window.rendered_fills().len());
    assert!(wait(&mut visual) > before, "the row has a tooltip");

    visual.simulate_mouse_move(gpui::point(px(900.), px(300.)), None, Default::default());
    visual.simulate_mouse_move(at, None, Default::default());
    right_click(&mut visual, "sidebar-session-1");
    let menu = visual.update(|window, _| window.rendered_fills().len());
    assert_eq!(wait(&mut visual), menu, "nothing is drawn over the menu");
}
