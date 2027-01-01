//! A sidebar session's right-click menu: opens on the row pressed and runs
//! the same paths as the buttons elsewhere.
use super::*;

fn right_click(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not on screen"));
    visual.simulate_mouse_down(
        bounds.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.simulate_mouse_up(
        bounds.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
}

#[gpui::test]
fn right_clicking_a_session_offers_its_actions_without_selecting_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(state("a")), window, cx);
        });
    });
    visual.run_until_parked();
    let _ = effects(&mut commands);

    right_click(&mut visual, "sidebar-session-1");
    assert!(visual.debug_bounds("session-menu").is_some());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.session_menu.as_ref().map(|m| m.session.as_str()),
            Some("b")
        );
        assert_eq!(this.view.selected_id(), Some("a"));
    });
    assert!(
        effects(&mut commands)
            .iter()
            .all(|c| !matches!(c, Command::Select(_))),
        "a right-click never selects"
    );

    click(&mut visual, "session-menu-copy-id");
    assert_eq!(
        visual
            .read_from_clipboard()
            .and_then(|c| c.text())
            .as_deref(),
        Some("b")
    );
    workspace.read_with(&visual, |this, _| {
        assert!(this.session_menu.is_none(), "a row closes it")
    });

    // Rename on a session not yet shown: select it, then open its details
    // once the selection lands.
    right_click(&mut visual, "sidebar-session-1");
    click(&mut visual, "session-menu-rename");
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == "b"))
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(state("b")), window, cx)
        });
    });
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Session);
        assert!(this.details_pending.is_none());
    });
}

#[gpui::test]
fn escape_closes_the_session_menu(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(state("a")), window, cx);
        });
    });
    visual.run_until_parked();
    right_click(&mut visual, "sidebar-session-0");
    assert!(visual.debug_bounds("session-menu").is_some());
    press(&mut visual, "escape");
    workspace.read_with(&visual, |this, _| assert!(this.session_menu.is_none()));
}

/// Stopping a chat that is not open leaves the open one alone, and a refusal
/// names the chat it was about.
#[gpui::test]
fn a_refused_stop_of_an_unopened_chat_is_said_by_its_name(cx: &mut TestAppContext) {
    use wks_native::controller::{Action, ActionReceipt};
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[1].mode = Some("working".into());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.settings_path = None;
            this.update_view(Arc::new(view.clone()), window, cx);
        });
    });
    visual.run_until_parked();
    let _ = effects(&mut commands);
    right_click(&mut visual, "sidebar-session-1");
    click(&mut visual, "session-menu-stop");
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Act { session, action: Action::Stop } if session == "b"))
    );

    view.sessions.push_receipt(ActionReceipt {
        number: 1,
        session: "b".into(),
        action: Action::Stop,
        error: Some("no such session".into()),
        refusal: None,
        delivered: Default::default(),
    });
    let title = view.sessions.roster[1].title().to_owned();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx));
    });
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.ui_bus.notice,
            format!("{title} was not stopped: no such session")
        );
    });
}
