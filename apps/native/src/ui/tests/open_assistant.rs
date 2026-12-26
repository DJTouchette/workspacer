//! Ctrl+K's "Open Juno": the assistant without the Triage view's row.
use super::lookout_row::status;
use super::palette::ready_workspace;
use super::*;
use wks_native::{requests::SessionsRequest, shell::navigation::SidebarView};

/// Draw a fresh frame.
fn refresh(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

#[gpui::test]
fn open_juno_works_in_every_view(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    for sidebar in [SidebarView::Status, SidebarView::Triage] {
        // Off: it starts. Running: its session opens.
        for (lookout, starts) in [
            (serde_json::json!({"state": "off"}), true),
            (
                serde_json::json!({"sessionId": "look", "state": "idle"}),
                false,
            ),
        ] {
            let mut view = state("a");
            if !starts {
                Arc::make_mut(&mut view.sessions.roster).push(Session {
                    id: "look".into(),
                    lookout: true,
                    mode: Some("input".into()),
                    ..Default::default()
                });
            }
            view.sessions.set_lookout(status(lookout));
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.demo = false;
                    this.settings_path = None;
                    this.settings.sidebar_view = sidebar;
                    this.lookout = Default::default();
                    this.update_view(Arc::new(view), window, cx);
                })
            });
            refresh(&mut visual);
            let _ = effects(&mut commands);
            visual.simulate_keystrokes("ctrl-k");
            refresh(&mut visual);
            visual.simulate_input("open juno");
            refresh(&mut visual);
            assert!(
                visual
                    .debug_bounds("omni-item-action-open-assistant")
                    .is_some()
            );
            visual.simulate_keystrokes("enter");
            refresh(&mut visual);
            let sent = effects(&mut commands);
            let started = sent.iter().any(|command| {
                matches!(
                    command,
                    Command::Request(ContextRequest::Sessions(
                        SessionsRequest::OpenLookout { .. }
                    ))
                )
            });
            let opened = sent
                .iter()
                .any(|command| matches!(command, Command::Select(id) if id == "look"));
            assert_eq!((started, opened), (starts, !starts), "{sidebar:?}");
        }
    }
}

#[gpui::test]
fn open_juno_is_not_offered_by_a_hub_without_it(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(900.)));
    ready_workspace(&workspace, &mut visual);
    visual.simulate_keystrokes("ctrl-k");
    refresh(&mut visual);
    visual.simulate_input("open juno");
    refresh(&mut visual);
    assert!(
        visual
            .debug_bounds("omni-item-action-open-assistant")
            .is_none()
    );
}
