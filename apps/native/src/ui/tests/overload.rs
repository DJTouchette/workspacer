//! The sidebar's overload warning (docs/host-work-queue.md, Overload): it
//! names the heaviest agents, and stops one only when asked twice.
use super::*;
use serde_json::{Value, json};
use wks_native::requests::SessionsRequest;
use wks_native::sessions::state::EndReceipt;
use wks_native::topology::requests::Request as TopologyRequest;

fn sample(since: Option<i64>) -> Value {
    json!({"host": "studio", "sampledAt": 1,
        "cpu": {"cores": 8, "usagePct": 99.0, "usageAvgPct": 97.0},
        "memory": {"totalMb": 32000, "availableMb": 9000},
        "overload": since.map(|since| json!({"since": since, "causes": ["cpu"]})),
        "sessions": {"live": 3, "working": 2,
            "uses": {"cpuPct": 84.0, "memoryMb": 9100},
            "heaviest": [
                {"sessionId": "b", "cpuPct": 62.0, "memoryMb": 6200, "processes": 14,
                 "programs": [{"name": "rustc", "count": 8}, {"name": "cargo", "count": 1}]},
                {"sessionId": "gone", "cpuPct": 22.0, "memoryMb": 900, "processes": 2,
                 "programs": [{"name": "node", "count": 2}]},
                {"sessionId": "a", "cpuPct": 0.2, "memoryMb": 300, "processes": 1,
                 "programs": [{"name": "claude", "count": 1}]}]}})
}

fn view(sample: &Value) -> View {
    let mut view = state("a");
    view.topology.note_overload("hosts.resources", None, sample);
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        // Earlier frames' bounds stay until cleared.
        window.clear_debug_bounds();
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
}

fn warned(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> bool {
    workspace.read_with(visual, |this, _| this.overload_warning().is_some())
}

fn stops(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<(String, bool)> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Sessions(SessionsRequest::EndSession {
                session,
                processes,
            })) => Some((session, processes)),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn an_overloaded_machine_names_its_heaviest_agents(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, view(&sample(None)));
    assert!(!warned(&workspace, &visual));
    assert!(visual.debug_bounds("overload-banner").is_none());

    show(&workspace, &mut visual, view(&sample(Some(5))));
    for selector in ["overload-banner", "overload-agent-0", "overload-agent-1"] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    // The idle one is not what weighs on the machine.
    assert!(visual.debug_bounds("overload-agent-2").is_none());
    assert!(
        stops(&mut commands).is_empty(),
        "nothing is stopped by itself"
    );

    // Closed, it stays closed for this overload and returns for the next.
    click(&mut visual, "overload-dismiss");
    assert!(!warned(&workspace, &visual));
    show(&workspace, &mut visual, view(&sample(Some(5))));
    assert!(!warned(&workspace, &visual));
    show(&workspace, &mut visual, view(&sample(Some(9))));
    assert!(warned(&workspace, &visual));
    let mut offline = view(&sample(Some(9)));
    offline.shell.connected = false;
    show(&workspace, &mut visual, offline);
    assert!(!warned(&workspace, &visual));
}

/// After a stop the card says so, and points at no agent that is left.
#[gpui::test]
fn a_stopped_agent_leaves_no_other_to_blame(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut stopped = sample(Some(5));
    stopped["sessions"]["uses"] =
        json!({"cpuPct": 0.2, "memoryMb": 300, "endedCpuPct": 84.0, "endedMemoryMb": 7100});
    let idle = stopped["sessions"]["heaviest"][2].clone();
    stopped["sessions"]["heaviest"] = json!([idle]);
    show(&workspace, &mut visual, view(&stopped));
    assert!(visual.debug_bounds("overload-banner").is_some());
    assert!(visual.debug_bounds("overload-note-ended").is_some());
    assert!(visual.debug_bounds("overload-agent-0").is_none());
}

#[gpui::test]
fn stop_asks_first_and_takes_the_builds_along(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, view(&sample(Some(5))));
    click(&mut visual, "overload-stop-0");
    assert!(stops(&mut commands).is_empty(), "the first click only asks");
    click(&mut visual, "overload-stop-cancel-0");
    click(&mut visual, "overload-stop-0");
    click(&mut visual, "overload-stop-confirm-0");
    assert_eq!(stops(&mut commands), [("b".to_owned(), true)]);

    // A second one meanwhile. Each says how it went, in whatever order.
    click(&mut visual, "overload-stop-1");
    click(&mut visual, "overload-stop-confirm-1");
    assert_eq!(stops(&mut commands), [("gone".to_owned(), true)]);
    let receipt = |number, session: &str, error: Option<&str>| EndReceipt {
        number,
        session: session.into(),
        error: error.map(str::to_owned),
    };
    let mut refused = view(&sample(Some(5)));
    refused.sessions.end_receipts = [
        receipt(2, "gone", None),
        receipt(1, "b", Some("no wrapper attached")),
    ]
    .into();
    show(&workspace, &mut visual, refused.clone());
    let notice = workspace.read_with(&visual, |this, _| this.extras.notice.clone());
    assert!(notice.starts_with("Could not stop "), "{notice}");
    assert!(notice.ends_with(": no wrapper attached"), "{notice}");
    // And can be tried again.
    click(&mut visual, "overload-stop-0");
    click(&mut visual, "overload-stop-confirm-0");
    assert_eq!(stops(&mut commands), [("b".to_owned(), true)]);
    // The old refusal is not taken for the new stop's.
    show(&workspace, &mut visual, refused);
    assert!(visual.debug_bounds("overload-stop-0").is_none());
}

#[gpui::test]
fn a_confirmation_stays_with_its_agent(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, view(&sample(Some(5))));
    click(&mut visual, "overload-stop-0");
    let mut reordered = sample(Some(5));
    let agents = reordered["sessions"]["heaviest"].as_array_mut().unwrap();
    agents.swap(0, 1);
    show(&workspace, &mut visual, view(&reordered));
    // Alone in the card, so its buttons are in view in a low window too.
    assert!(visual.debug_bounds("overload-agent-0").is_none());
    click(&mut visual, "overload-stop-confirm-1");
    assert_eq!(stops(&mut commands), [("b".to_owned(), true)]);

    // Its name leads to its chat, from any page.
    show(&workspace, &mut visual, view(&reordered));
    workspace.update(&mut visual, |this, _| this.screen = Screen::Hosts);
    click(&mut visual, "overload-open-1");
    workspace.read_with(&visual, |this, _| {
        assert!(this.screen == Screen::Conversation)
    });
    let opened = effects(&mut commands);
    assert!(
        opened
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id.as_str() == "b"))
    );
}

#[gpui::test]
fn a_connection_that_may_not_signal_is_offered_no_stop(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut watching = view(&sample(Some(5)));
    watching.shell.methods = Some(Arc::new(vec!["hosts.resources".to_owned()]));
    show(&workspace, &mut visual, watching);
    assert!(visual.debug_bounds("overload-agent-0").is_some());
    assert!(visual.debug_bounds("overload-stop-0").is_none());
}

#[gpui::test]
fn a_peers_agent_is_stopped_on_its_own_machine(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, view(&sample(None)));
    click(&mut visual, "nav-menu");
    click(&mut visual, "nav-hosts");
    visual.simulate_resize(size(px(1000.), px(1800.)));
    let peer = sample(Some(5));
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::Hosts),
        1,
        json!({"resources": sample(None),
            "list": {"host": "studio", "items": [], "peers": []},
            "targets": {"targets": [
                {"host": "gpu-box", "connected": true, "dispatch": true, "resources": peer,
                 "cwds": [], "eligible": true, "reasons": []}]},
            "config": {}}),
    );
    // Listed on both cards; only the overloaded one says so.
    for selector in ["host-heaviest-0", "host-heaviest-1", "host-overloaded-1"] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    assert!(visual.debug_bounds("host-overloaded-0").is_none());
    let _ = effects(&mut commands);
    click(&mut visual, "host-1-stop-0");
    click(&mut visual, "host-1-stop-confirm-0");
    let key = wks_native::topology::federation::qualify("gpu-box", "b").to_string();
    assert_eq!(stops(&mut commands), [(key, true)]);
}
