//! What a linked machine's chat does in the sidebar and its own page, with
//! the machine there and with it away.
use super::*;
use wks_native::topology::federation::Link;

const REMOTE: &str = "hub:studio/s1";

/// This machine's `s1` and the studio's, the studio linked or not.
fn linked(selected: &str, reachable: bool, there: serde_json::Value) -> View {
    let mut view = View::default();
    view.shell.connected = true;
    view.sessions.selected = Some(selected.into());
    let mut remote = Session {
        id: REMOTE.into(),
        label: "There".into(),
        cwd: "/studio/repo".into(),
        mode: Some("input".into()),
        ..Default::default()
    };
    remote.merge(&there);
    view.sessions.roster = Arc::new(vec![
        Session {
            id: "s1".into(),
            label: "Here".into(),
            cwd: "/home/u/repo".into(),
            mode: Some("input".into()),
            ..Default::default()
        },
        remote,
    ]);
    view.topology.peers.read = true;
    view.topology.peers.links.insert(
        "studio".into(),
        Link {
            connected: reachable,
            ..Default::default()
        },
    );
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    repaint(visual);
}

/// Bounds outlive what they named: forget them, so an absence is one.
fn repaint(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
}

fn asks() -> serde_json::Value {
    serde_json::json!({
        "sessionId": REMOTE, "provider": "claude", "mode": "approval",
        "pendingRequestId": "r1",
        "pendingApproval": {"toolName": "Bash", "toolInput": {"command": "ls"}},
    })
}

/// A chat that cannot be answered until its machine is back is no stop on
/// the way to those that can.
#[gpui::test]
fn ctrl_j_passes_over_a_machine_that_is_away(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    for (reachable, goes) in [(false, false), (true, true)] {
        show(&workspace, &mut visual, linked("s1", reachable, asks()));
        effects(&mut commands);
        visual.simulate_keystrokes("ctrl-j");
        repaint(&mut visual);
        let went = effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == REMOTE));
        assert_eq!(went, goes, "reachable: {reachable}");
    }
}

/// That machine's hub takes a message from here as a linked hub's, which
/// brings back no session it paused: Continue resumes it by name.
#[gpui::test]
fn a_cut_off_turn_on_another_machine_goes_on_there(cx: &mut TestAppContext) {
    use wks_native::topology::federation as fed;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    let cut_off = |mode: &str, paused: bool| {
        serde_json::json!({
            "sessionId": REMOTE, "provider": "claude", "mode": mode, "paused": paused,
            "lastTurn": {"outcome": "interrupted", "at": 5},
        })
    };
    let press = |visual: &mut VisualTestContext,
                 commands: &mut tokio::sync::mpsc::Receiver<Command>| {
        effects(commands);
        let selector = ["sidebar-continue-0", "sidebar-continue-1"]
            .into_iter()
            .find_map(|s| visual.debug_bounds(s))
            .expect("its row offers Continue");
        visual.simulate_click(selector.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        effects(commands)
    };
    // Still up: the message goes on with it.
    show(
        &workspace,
        &mut visual,
        linked("s1", true, cut_off("input", false)),
    );
    assert!(press(&mut visual, &mut commands).iter().any(
        |c| matches!(c, Command::Act { session, action: Action::Continue } if session == REMOTE)
    ));
    show(
        &workspace,
        &mut visual,
        linked("s1", true, cut_off("stopped", true)),
    );
    let request = press(&mut visual, &mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .expect("it is resumed");
    let routed = fed::route(
        wks_native::kernel::methods::LAUNCH_SPAWN,
        request.params().unwrap(),
    )
    .unwrap();
    assert_eq!(routed.method, "hub:studio/launch.spawn");
    assert_eq!(routed.params["resumeSessionId"], "s1");
    assert_eq!(routed.params["message"], "continue");
}
