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
