//! Integration tests for [`super::App`]. These drive the real struct through
//! whole flows — open an agent, dock a pane, send and retire an echo — so they
//! deliberately cut across the per-concern modules rather than sitting inside
//! one of them.

use super::*;

/// Redirect the config dir away from the real ~/.config/workspacer (pins /
/// names / notes) so tests neither read nor write it. It used to be a pid-named
/// directory under /tmp that nothing ever removed — see crate::testenv.
fn isolate_config() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| crate::testenv::isolate_config_home("app"));
}

/// A docked pane takes the keys when it opens and hands them back on Ctrl-w,
/// so the conversation stays readable beside it either way.
#[tokio::test]
async fn a_docked_pane_takes_focus_and_gives_it_back() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();

    app.toggle_side(SideKind::Changes);
    assert!(app.side_focused(), "opening it focuses it");
    assert!(app.side_of(SideKind::Changes).is_some());

    assert!(app.focus_side(false));
    assert!(!app.side_focused(), "keys go back to the chat");
    assert!(
        app.side_of(SideKind::Changes).is_some(),
        "…but the pane stays docked"
    );

    // From the chat, stepping through the panes lands on it again.
    app.focus_pane(1);
    assert!(app.side_focused());
}

/// The engine is asked for the files when the pane opens, and again when the
/// chat went on and its agent rests; one that has no answer changes nothing.
#[tokio::test]
async fn the_engine_is_asked_for_changed_files() {
    let (claudemon, mut rx) = recording_claudemon().await;
    let mut app = test_app();
    app.claudemon = claudemon;
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    let asked = |lines: Vec<String>| {
        let of_files = lines.iter().filter(|line| line.contains("/changed-files"));
        of_files.cloned().collect::<Vec<_>>()
    };
    app.toggle_side(SideKind::Changes);
    assert!(app.changed_files.is_empty(), "its chat is not read yet");
    let chat = |seq: u64| serde_json::json!({ "items": [], "seq": seq });
    app.seed_fold("s1", &chat(1));
    app.ask_changed_files(false);
    app.ask_changed_files(false);
    let once = asked(requests(&mut rx).await);
    assert_eq!(
        once,
        ["GET /sessions/s1/changed-files?limit=1000 HTTP/1.1"],
        "the tick asks once the chat is there, and once"
    );
    let answer = |reason: Option<&str>| {
        let commands = serde_json::json!({ "checked": reason.is_none(), "reason": reason });
        let reply = serde_json::json!({ "files": [], "more": 0, "commands": commands });
        crate::changes::Answer::of(&reply).map(Box::new)
    };
    let told = |answer| AppMsg::ChangedFiles {
        session_id: "s1".into(),
        answer,
    };
    app.apply_msg(told(answer(Some("the turn is not over"))));
    app.apply_msg(told(None));
    let kept = app.changed_files["s1"].answer.as_ref().unwrap();
    assert!(
        kept.unchecked.is_some(),
        "a failure leaves what is known: {kept:?}"
    );

    let long_ago = |app: &mut App, seconds: u64| {
        let asked = app.changed_files.get_mut("s1").unwrap();
        asked.at = Instant::now() - Duration::from_secs(seconds);
        asked.waits = false;
    };
    // Nothing new, and an answer that may get better in a moment: it is asked
    // twice more, and then no longer.
    for (seconds, asks) in [(4, false), (6, true), (6, false), (21, true), (999, false)] {
        long_ago(&mut app, seconds);
        app.ask_changed_files(false);
        assert_eq!(app.changed_files["s1"].waits, asks, "{seconds}");
    }
    app.apply_msg(told(answer(None)));
    long_ago(&mut app, 31);
    app.ask_changed_files(false);
    assert!(!app.changed_files["s1"].waits, "that was all there is");
    app.seed_fold("s1", &chat(2));
    app.set_agents(vec![agent_cwd("s1", "/repo", "responding")]);
    app.ask_changed_files(false);
    assert!(!app.changed_files["s1"].waits, "its agent is at work");
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.ask_changed_files(false);
    assert!(app.changed_files["s1"].waits);

    // Opened again, it is asked again.
    app.apply_msg(told(answer(None)));
    app.toggle_side(SideKind::Changes);
    app.ask_changed_files(false);
    assert!(!app.changed_files["s1"].waits, "nobody looks");
    app.toggle_side(SideKind::Changes);
    assert!(app.changed_files["s1"].waits);
}

/// Through a hub the chat's own machine is asked, a linked one too.
#[tokio::test]
async fn a_hub_is_asked_for_the_changed_files_of_its_and_linked_chats() {
    let (bus, mut calls) = recording_bus().await;
    let mut claudemon = Claudemon::new("http://127.0.0.1:9".into());
    claudemon.set_hub(Some(bus));
    for (linked, method) in [
        (None, "sessions.changedFiles"),
        (Some("den"), "hub:den/sessions.changedFiles"),
    ] {
        let linked = linked.map(workspacer_kernel::HostName::from);
        let answer = claudemon.changed_files("s1", linked.as_ref()).await;
        assert!(answer.is_err(), "this hub answers something else");
        assert_eq!(calls.recv().await.as_deref(), Some(method));
    }
}

#[tokio::test]
async fn toggling_the_same_pane_closes_it() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();

    app.toggle_side(SideKind::Changes);
    app.toggle_side(SideKind::Changes);
    assert!(app.side.is_none());
}

/// Resuming keeps the row's own transport; only a fresh spawn takes the
/// configured one. Flipping a live session's transport would take away the
/// terminal a PTY session has (or promise one a stream session never had).
#[test]
fn respawn_inherits_the_existing_rows_transport() {
    let mut app = test_app();
    app.transport = crate::config::Transport::Stream;
    // Built through serde like the rest of these tests, so the wire shape
    // (and `transport`'s pty default) is what's under test.
    app.all_agents = vec![
        serde_json::from_value(serde_json::json!({
            "session_id": "pty-row", "mode": "input", "transport": "pty"
        }))
        .unwrap(),
        serde_json::from_value(serde_json::json!({
            "session_id": "stream-row", "mode": "input", "transport": "stream"
        }))
        .unwrap(),
    ];

    assert_eq!(
        app.respawn_transport("pty-row"),
        crate::config::Transport::Pty
    );
    assert_eq!(
        app.respawn_transport("stream-row"),
        crate::config::Transport::Stream
    );
    // One nothing recorded only reads as pty: the config's choice again.
    app.all_agents[0] = serde_json::from_value(serde_json::json!({
        "session_id": "pty-row", "mode": "stopped", "transport": "pty",
        "transport_assumed": true
    }))
    .unwrap();
    assert_eq!(
        app.respawn_transport("pty-row"),
        crate::config::Transport::Stream
    );
    // A row we've never seen has no transport to inherit — the config's
    // choice is the best guess there is.
    assert_eq!(
        app.respawn_transport("unknown"),
        crate::config::Transport::Stream
    );
    app.transport = crate::config::Transport::Pty;
    assert_eq!(
        app.respawn_transport("unknown"),
        crate::config::Transport::Pty
    );
}

fn test_app() -> App {
    isolate_config();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (ptx, _prx) = tokio::sync::mpsc::unbounded_channel();
    // Points at an unused port; the background stream tasks just fail and
    // retry harmlessly, which is fine for exercising app state.
    let cm = Claudemon::new("http://127.0.0.1:59999".into());
    App::new(cm, Vec::new(), Vec::new(), Config::default(), tx, ptx)
}

/// A conversation snapshot in claudemon's wire shape, for the fold to adopt.
fn snapshot(user_texts: &[&str]) -> Box<serde_json::Value> {
    let items: Vec<serde_json::Value> = user_texts
        .iter()
        .map(|t| serde_json::json!({ "kind": "user_message", "text": t }))
        .collect();
    Box::new(serde_json::json!({ "items": items }))
}

fn agent(id: &str) -> Agent {
    serde_json::from_value(serde_json::json!({ "session_id": id, "mode": "responding" })).unwrap()
}

fn agent_cwd(id: &str, cwd: &str, mode: &str) -> Agent {
    serde_json::from_value(serde_json::json!({ "session_id": id, "cwd": cwd, "mode": mode }))
        .unwrap()
}

/// A remote (peer-hub) agent, in the hub's camelCase snapshot shape.
fn remote_agent(hub: &str, id: &str, ambient: &str) -> Agent {
    crate::federation::agent_from_snapshot(
        hub,
        &serde_json::json!({
            "sessionId": id, "cwd": format!("/peer/{id}"), "ambientState": ambient
        }),
    )
    .unwrap()
}

// ── remote nodes: the wake that must never happen by accident ───────────────

/// A fake hub that greets as `operator` and records the METHOD of every call
/// the app makes, answering each with a `waking` node.
///
/// The tests below assert on what reached the wire, not on local flags,
/// because "a keypress spent money" is a claim about a bus call — a state
/// machine that looks right while still firing `nodes.wake` would pass any
/// assertion made on the app alone.
async fn recording_bus() -> (
    crate::bus::BusClient,
    tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();
        while let Some(Ok(Message::Text(txt))) = read.next().await {
            let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
            if v.get("op").and_then(|o| o.as_str()) != Some("call") {
                continue;
            }
            let method = v
                .get("method")
                .and_then(|m| m.as_str())
                .unwrap_or_default()
                .to_string();
            let _ = tx.send(method);
            let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("");
            let reply = serde_json::json!({
                "op": "result", "id": id,
                "result": { "id": "den", "label": "den", "state": "waking", "wakeable": true }
            });
            let _ = write.send(Message::Text(reply.to_string())).await;
        }
    });
    let (client, _events) = crate::bus::BusClient::connect(format!("ws://{addr}/bus"), None);
    (client, rx)
}

/// An app holding one sleeping, wakeable node with the overlay open. The
/// overlay state is set directly rather than through `open_nodes` so the only
/// call that can ever reach the recording hub is a wake.
async fn app_at_the_node_overlay(
    scope: &str,
) -> (App, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let mut app = test_app();
    let (bus, calls) = recording_bus().await;
    app.set_bus(Some(bus));
    app.bus_scope = Some(scope.to_string());
    app.set_nodes(Some(crate::nodes::nodes_from_rows(&serde_json::json!([
        { "id": "den", "label": "Fly node (den)", "state": "stopped", "wakeable": true }
    ]))));
    app.nodes_view = Some(NodesState {
        selected: 0,
        confirm: None,
        pending: std::collections::HashSet::new(),
        errors: HashMap::new(),
    });
    (app, calls)
}

fn press(app: &mut App, c: char) {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
}

/// Give any spawned wake task a chance to reach the hub, then report every
/// method that did. Used to prove a call happened AND that one did not.
async fn methods_called(calls: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Vec<String> {
    let mut out = Vec::new();
    // One generous poll: a wake that is going to happen has already been
    // spawned by the time the key handler returned.
    while let Ok(Some(m)) =
        tokio::time::timeout(std::time::Duration::from_millis(400), calls.recv()).await
    {
        out.push(m);
    }
    out
}

/// **The safety property.** A wake starts a billable machine and this client
/// has no verb to stop one, so `w` may only ARM the action. One keypress must
/// never reach `nodes.wake`.
#[tokio::test]
async fn one_keypress_arms_a_wake_and_spends_nothing() {
    let (mut app, mut calls) = app_at_the_node_overlay("operator").await;
    press(&mut app, 'w');
    assert_eq!(
        app.nodes_view
            .as_ref()
            .unwrap()
            .confirm
            .as_ref()
            .map(|h| h.as_str()),
        Some("den"),
        "`w` arms the confirmation"
    );
    assert!(
        app.nodes_view.as_ref().unwrap().pending.is_empty(),
        "…and nothing is in flight"
    );
    assert!(
        methods_called(&mut calls).await.is_empty(),
        "`w` alone must not reach the bus"
    );
}

/// The confirm key is the only path to the wire, and it takes exactly one
/// cloud API start (Fly allows one action per second per machine; a 429 reads
/// to a person as "the button does nothing").
#[tokio::test]
async fn confirming_is_what_actually_spends_the_money() {
    let (mut app, mut calls) = app_at_the_node_overlay("operator").await;
    press(&mut app, 'w');
    press(&mut app, 'y');
    assert_eq!(
        methods_called(&mut calls).await,
        vec!["nodes.wake".to_string()],
        "exactly one wake, and only after the confirm key"
    );
    let view = app.nodes_view.as_ref().unwrap();
    assert!(view.confirm.is_none(), "the confirmation is spent");
    assert!(view.pending.contains("den"), "…and the wake is in flight");
}

/// Deliberately stricter than "esc cancels": the failure this guards against
/// is a keystroke aimed at something else landing in the overlay, so EVERY key
/// that is not the confirm key stands the confirmation down — navigation and
/// `enter` included, and `w` itself.
#[tokio::test]
async fn any_other_key_stands_the_confirmation_down() {
    for k in ['j', 'k', 'w', 'n', 'r', 'q'] {
        let (mut app, mut calls) = app_at_the_node_overlay("operator").await;
        press(&mut app, 'w');
        press(&mut app, k);
        assert!(
            app.nodes_view.as_ref().is_none_or(|v| v.confirm.is_none()),
            "{k} left the confirmation armed"
        );
        assert!(
            methods_called(&mut calls).await.is_empty(),
            "{k} must not have woken anything"
        );
    }
    // Enter is not a confirm key either — the most likely accidental commit in
    // a modal is the one key every other modal treats as "yes".
    let (mut app, mut calls) = app_at_the_node_overlay("operator").await;
    press(&mut app, 'w');
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert!(app.nodes_view.as_ref().unwrap().confirm.is_none());
    assert!(methods_called(&mut calls).await.is_empty());
}

/// Never arm an action the hub would refuse. `nodes.wake` is host-authority
/// only, so a scoped token gets the state, a reason, and no confirmation to
/// walk into.
#[tokio::test]
async fn a_scoped_token_is_told_why_rather_than_offered_a_dead_confirmation() {
    let (mut app, mut calls) = app_at_the_node_overlay("triage").await;
    assert!(!app.can_wake_nodes());
    press(&mut app, 'w');
    assert!(
        app.nodes_view.as_ref().unwrap().confirm.is_none(),
        "nothing to confirm"
    );
    assert!(
        app.toast().is_some_and(|t| t.contains("operator token")),
        "the reason is said out loud: {:?}",
        app.toast()
    );
    assert!(methods_called(&mut calls).await.is_empty());
}

/// A machine already shutting down is the one refusal the HUB would not make:
/// `nodes.wake` there is accepted and CANCELS the stop. So the whole guard is
/// this client's, and it has to hold at both steps — the arm, and the confirm a
/// re-seed can land underneath.
#[tokio::test]
async fn a_machine_shutting_down_is_never_armed_and_never_confirmed() {
    let draining = serde_json::json!([
        { "id": "den", "label": "Fly node (den)", "state": "stopping", "wakeable": true }
    ]);

    // The arm: `w` refuses and says why, rather than offering a confirmation
    // that would spend money undoing somebody's own shutdown.
    let (mut app, mut calls) = app_at_the_node_overlay("operator").await;
    app.set_nodes(Some(crate::nodes::nodes_from_rows(&draining)));
    press(&mut app, 'w');
    assert!(
        app.nodes_view.as_ref().unwrap().confirm.is_none(),
        "nothing to confirm"
    );
    assert!(
        app.toast()
            .is_some_and(|t| t.contains("already shutting down")),
        "the reason is said out loud: {:?}",
        app.toast()
    );
    assert!(methods_called(&mut calls).await.is_empty());

    // The confirm: armed while the node was asleep, then a re-seed moves it to
    // `stopping` underneath. `set_nodes` is the refresh path and deliberately
    // does NOT clear the confirmation — the re-check in `confirm_wake` is what
    // has to catch this, and it is why that re-check exists.
    let (mut app, mut calls) = app_at_the_node_overlay("operator").await;
    press(&mut app, 'w');
    assert_eq!(
        app.nodes_view
            .as_ref()
            .unwrap()
            .confirm
            .as_ref()
            .map(|h| h.as_str()),
        Some("den"),
        "armed while it was still asleep"
    );
    app.set_nodes(Some(crate::nodes::nodes_from_rows(&draining)));
    press(&mut app, 'y');
    assert!(
        methods_called(&mut calls).await.is_empty(),
        "the confirm must not reach the bus once the node started shutting down"
    );
    assert!(
        app.toast().is_some_and(|t| t.contains("can no longer be")),
        "and it says so: {:?}",
        app.toast()
    );
}

/// A hub that never greeted, or greeted without a tier, is NOT an operator.
/// For a control that spends money the safe default has to be the honest one.
#[tokio::test]
async fn an_ungreeted_connection_may_not_wake_anything() {
    let (mut app, mut calls) = app_at_the_node_overlay("operator").await;
    app.bus_scope = None;
    assert!(!app.can_wake_nodes());
    press(&mut app, 'w');
    assert!(app.nodes_view.as_ref().unwrap().confirm.is_none());
    assert!(methods_called(&mut calls).await.is_empty());
}

/// `node.state_changed` patches the row and supersedes what we believed: the
/// hub has spoken, so a stale confirmation, a pending flag and an old error
/// for that node all go with it.
#[tokio::test]
async fn a_state_change_supersedes_a_stale_confirmation() {
    let (mut app, _calls) = app_at_the_node_overlay("operator").await;
    press(&mut app, 'w');
    if let Some(v) = app.nodes_view.as_mut() {
        v.pending.insert("den".into());
        v.errors.insert("den".into(), "old failure".into());
    }
    app.apply_bus_event(crate::bus::BusEvent {
        topic: "node.state_changed".into(),
        data: serde_json::json!({
            "node": { "id": "den", "label": "Fly node (den)", "state": "available",
                      "wakeable": true },
            "previous": "waking"
        }),
        hub: None,
    });
    assert_eq!(
        app.node_rows()[0].state,
        crate::nodes::NodeState::Available,
        "the row is patched"
    );
    let view = app.nodes_view.as_ref().unwrap();
    assert!(
        view.confirm.is_none(),
        "a stale confirmation cannot survive"
    );
    assert!(view.pending.is_empty());
    assert!(view.errors.is_empty());
}

/// The feature-absent answer is not an error: `no provider for nodes.list` is
/// the normal state of every ordinary install, and it must leave no surface
/// behind at all.
#[tokio::test]
async fn the_feature_absent_answer_clears_the_surface() {
    let (mut app, _calls) = app_at_the_node_overlay("operator").await;
    assert_eq!(app.node_rows().len(), 1);
    app.apply_msg(AppMsg::Nodes(None));
    assert!(app.nodes.is_none(), "no registry, no surface");
    assert!(app.node_rows().is_empty());
    // …and the overlay someone opened still answers, rather than going blank.
    assert!(app.nodes_view.is_some());
}

/// A refused wake is the only notice anyone gets about whether money was
/// spent, so it lands on the row AND in a toast rather than being swallowed.
#[tokio::test]
async fn a_refused_wake_is_surfaced_not_swallowed() {
    let (mut app, _calls) = app_at_the_node_overlay("operator").await;
    if let Some(v) = app.nodes_view.as_mut() {
        v.pending.insert("den".into());
    }
    app.apply_msg(AppMsg::NodeWake {
        id: "den".into(),
        node: None,
        error: Some("the cloud API is rate-limiting this machine".into()),
    });
    let view = app.nodes_view.as_ref().unwrap();
    assert!(!view.pending.contains("den"), "no longer in flight");
    assert_eq!(
        view.errors.get("den").map(String::as_str),
        Some("the cloud API is rate-limiting this machine")
    );
    assert!(app.toast().is_some_and(|t| t.contains("rate-limiting")));
}

/// Without a hub bus there is no node registry to speak of — claudemon has no
/// idea what a node is — so the overlay refuses to open and says why.
#[tokio::test]
async fn the_surface_refuses_to_open_without_a_bus() {
    let mut app = test_app();
    app.open_nodes();
    assert!(app.nodes_view.is_none());
    assert!(
        app.toast().is_some_and(|t| t.contains("hub bus")),
        "{:?}",
        app.toast()
    );
}

// ── federation: remote rows beside the local fleet ──────────────────────────

#[tokio::test]
async fn a_hub_stamped_snapshot_becomes_a_remote_row_beside_the_local_fleet() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1")]);
    app.apply_bus_event(crate::bus::BusEvent {
        topic: "sessions.snapshot".into(),
        data: serde_json::json!({ "sessionId": "r1", "cwd": "/peer/x", "ambientState": "streaming" }),
        hub: Some("work".into()),
    });

    let r1 = app
        .all_agents
        .iter()
        .find(|a| a.session_id == "r1")
        .expect("remote row merged into the fleet");
    assert_eq!(r1.hub.as_ref().map(|h| h.as_str()), Some("work"));
    assert!(r1.is_busy());
    // The local row is untouched — and NOT double-sourced from the bus.
    let s1 = app
        .all_agents
        .iter()
        .find(|a| a.session_id == "s1")
        .unwrap();
    assert_eq!(s1.hub, None);
    // The sidebar view includes the remote row too.
    assert!(app.agents.iter().any(|a| a.session_id == "r1"));
}

#[tokio::test]
async fn a_held_site_marks_its_local_row_until_it_is_answered() {
    let mut app = test_app();
    let mut told = |ask: serde_json::Value| {
        app.apply_bus_event(crate::bus::BusEvent {
            topic: "sessions.snapshot".into(),
            data: serde_json::json!({"sessionId":"s1","ambientState":"streaming","browserAsk":ask}),
            hub: None,
        });
        app.all_agents[0].needs_you()
    };
    assert!(told(serde_json::json!({"id":"1","site":"https://a.test"})));
    assert!(!told(serde_json::Value::Null));
}

#[tokio::test]
async fn the_session_on_screen_rings_only_while_the_user_is_away() {
    let mut app = test_app();
    let turn_ends = |app: &mut App| {
        for mode in ["responding", "input"] {
            app.set_agents(vec![
                agent_cwd("s1", "/repo", mode),
                agent_cwd("s2", "/api", "input"),
            ]);
        }
        std::mem::take(&mut app.rings).len()
    };
    assert_eq!(turn_ends(&mut app), 1);
    app.focus_agent("s1".into());
    app.presence.focus(true);
    assert_eq!(turn_ends(&mut app), 0, "the user watched it end");
    app.presence.focus(false);
    assert_eq!(turn_ends(&mut app), 1);
    app.presence.focus(true);
    app.focus_agent("s2".into());
    assert_eq!(turn_ends(&mut app), 1, "another chat is open");
    app.tiles = vec!["s2".into(), "s1".into()];
    assert_eq!(turn_ends(&mut app), 0, "beside it, its terminal is live");
    app.terms.clear();
    assert_eq!(turn_ends(&mut app), 1, "a chat beside it shows nothing");
    app.set_toast("something said once");
    turn_ends(&mut app);
    assert_eq!(app.toast(), Some("something said once"));
    app.toast = None;
    assert_eq!(app.toast(), Some("Work completed: /repo"));
    for (mode, shown) in [
        ("approval", Some("Approval needed: /repo")),
        ("responding", None),
    ] {
        app.set_agents(vec![
            agent_cwd("s1", "/repo", mode),
            agent_cwd("s2", "/api", "input"),
        ]);
        assert_eq!(app.toast(), shown, "answered, it is over");
    }
    app.rings.clear();
    app.alerts = Alerts::Off;
    assert_eq!(turn_ends(&mut app), 0);
    assert_eq!(app.toast(), None);
}

/// A linked machine's turn is over although a task it started still runs, and
/// a list its row leaves out is an empty one.
#[tokio::test]
async fn a_remote_turn_ends_whatever_it_left_running() {
    let mut app = test_app();
    let mut tell = |mode: &str, ambient: &str, agents: bool| {
        let mut row = serde_json::json!({"sessionId": "r1", "cwd": "/repo", "mode": mode,
            "ambientState": ambient, "sparse": true, "status": "active"});
        if agents {
            row["subagents"] = serde_json::json!([{"id": "a", "status": "running"}]);
        }
        app.apply_bus_event(crate::bus::BusEvent {
            topic: "sessions.snapshot".into(),
            data: row,
            hub: Some("work".into()),
        });
        std::mem::take(&mut app.rings).len()
    };
    tell("responding", "streaming", false);
    assert_eq!(tell("input", "background", false), 1);
    assert_eq!(tell("input", "idle", false), 0);
    tell("responding", "streaming", true);
    assert_eq!(tell("input", "background", true), 0);
    tell("responding", "streaming", false);
    assert_eq!(tell("input", "idle", false), 1);
}

/// The hub's own row, whose keys are read by hand.
#[tokio::test]
async fn a_hub_row_says_its_work_went_on_with_its_subagents() {
    let mut app = test_app();
    let mut tell = |ambient: &str, status: &str| {
        app.apply_bus_event(crate::bus::BusEvent {
            topic: "sessions.snapshot".into(),
            data: serde_json::json!({"sessionId": "s1", "cwd": "/repo", "mode": ambient,
                "subagents": [{"id": "a", "status": status}]}),
            hub: None,
        });
        std::mem::take(&mut app.rings).len()
    };
    tell("responding", "running");
    assert_eq!(tell("input", "running"), 0);
    tell("responding", "completed");
    assert_eq!(tell("input", "completed"), 1);
}

#[tokio::test]
async fn stamped_sparse_rows_join_the_fleet_and_unstamped_ones_are_local() {
    let mut app = test_app();
    // A sparse row from a headless-brain peer IS a live session — it must join
    // the fleet (skipping these made a `workspacer serve` peer invisible while
    // /m showed its agents fine)…
    app.apply_bus_event(crate::bus::BusEvent {
        topic: "sessions.snapshot".into(),
        data: serde_json::json!({
            "sessionId": "b1", "cwd": "/peer/api", "provider": "claude",
            "status": "active", "ambientState": "streaming", "sparse": true
        }),
        hub: Some("work".into()),
    });
    // …but a peer's stopped layout-ghost, never seen alive here, is history,
    // not fleet — the same seen-live orphan rule local stopped rows go through.
    app.apply_bus_event(crate::bus::BusEvent {
        topic: "sessions.snapshot".into(),
        data: serde_json::json!({
            "sessionId": "ghost", "status": "ended", "ambientState": "idle", "sparse": true
        }),
        hub: Some("work".into()),
    });
    // …and an UNSTAMPED snapshot is a session of this TUI's own hub.
    app.apply_bus_event(crate::bus::BusEvent {
        topic: "sessions.snapshot".into(),
        data: serde_json::json!({ "sessionId": "x1", "ambientState": "streaming" }),
        hub: None,
    });

    let b1 = app
        .all_agents
        .iter()
        .find(|a| a.session_id == "b1")
        .expect("sparse remote row merged into the fleet");
    assert_eq!(b1.hub.as_ref().map(|h| h.as_str()), Some("work"));
    assert!(b1.is_busy());
    assert!(b1.sparse);
    assert!(
        !app.all_agents.iter().any(|a| a.session_id == "ghost"),
        "a never-seen-alive stopped ghost stays hidden by default"
    );
    assert_eq!(
        app.hidden_count, 1,
        "…but is counted as hidden, not dropped"
    );
    let x1 = app.all_agents.iter().find(|a| a.session_id == "x1");
    assert!(x1.is_some_and(|a| !a.is_remote() && !a.sparse && a.is_busy()));
}

#[tokio::test]
async fn peer_disconnect_tombstones_its_sessions_and_reconnect_revives_them() {
    let mut app = test_app();
    app.apply_msg(AppMsg::RemoteSeed {
        hub: "work".into(),
        agents: vec![
            remote_agent("work", "r1", "waiting_approval"),
            remote_agent("work", "r2", "waiting_input"),
        ],
    });
    let waiting: Vec<&str> = (app.all_agents.iter())
        .filter(|a| a.needs_you())
        .map(|a| a.session_id.as_str())
        .collect();
    assert_eq!(waiting, ["r1"], "one at its prompt needs nothing");

    app.apply_bus_event(crate::bus::BusEvent {
        topic: "hub.peer.disconnected".into(),
        data: serde_json::json!({ "peer": "work", "lastSeen": "2026-08-16T00:00:00Z" }),
        hub: None,
    });
    let r1 = app
        .all_agents
        .iter()
        .find(|a| a.session_id == "r1")
        .unwrap();
    assert!(r1.hub_offline, "the session is kept, flagged, not vanished");
    assert!(!r1.needs_you(), "a tombstone can't be acted on");

    // The `m` jump skips it (nothing else waits) and actions are gated.
    app.selected = 0;
    app.jump_to_attention();
    assert_eq!(app.selected, 0, "the jump found nothing actionable");
    assert_eq!(app.toast(), Some("Nothing waiting"));
    assert!(app.blocked_by_offline_hub("r1"));

    app.apply_bus_event(crate::bus::BusEvent {
        topic: "hub.peer.connected".into(),
        data: serde_json::json!({ "peer": "work" }),
        hub: None,
    });
    let r1 = app
        .all_agents
        .iter()
        .find(|a| a.session_id == "r1")
        .unwrap();
    assert!(
        !r1.hub_offline,
        "reconnect revives the row (reseed refines it)"
    );
    assert!(!app.blocked_by_offline_hub("r1"));
}

/// A linked machine's Lookout is read-only here: its hub refuses controls
/// from another hub, so every action is gated with a notice, and insert
/// mode is not entered. The same hub's other sessions, and a local row
/// marked Lookout, keep their controls.
#[tokio::test]
async fn a_linked_machines_lookout_is_read_only() {
    let mut app = test_app();
    let lookout = crate::federation::agent_from_snapshot(
        "work",
        &serde_json::json!({
            "sessionId": "look", "cwd": "/peer/look", "ambientState": "waiting_input",
            "label": "Juno", "lookout": true
        }),
    )
    .unwrap();
    assert!(lookout.read_only_here());
    app.apply_msg(AppMsg::RemoteSeed {
        hub: "work".into(),
        agents: vec![lookout, remote_agent("work", "r1", "waiting_input")],
    });
    let notice = "Juno on work is read-only here. Talk to it on that machine, or ask your assistant to tell it.";
    assert!(app.blocked_by_offline_hub("look"));
    assert_eq!(app.toast(), Some(notice));
    assert!(!app.blocked_by_offline_hub("r1"));

    // A sparse (state-only) row keeps the mark.
    app.apply_bus_event(crate::bus::BusEvent {
        topic: "sessions.snapshot".into(),
        data: serde_json::json!({ "sessionId": "look", "ambientState": "streaming", "sparse": true }),
        hub: Some("work".into()),
    });
    assert!(app.blocked_by_offline_hub("look"));

    // Insert mode is refused on it.
    app.selected = app
        .agents
        .iter()
        .position(|a| a.session_id == "look")
        .expect("the Lookout is listed")
        + 1;
    app.toast = None;
    app.dispatch_action(crate::keys::Action::InsertMode);
    assert!(!app.insert_mode);
    assert_eq!(app.toast(), Some(notice));

    // So is the model picker: no picker opens, the notice says why.
    app.toast = None;
    app.open_model_picker();
    assert!(app.picker.is_none());
    assert_eq!(app.toast(), Some(notice));

    // A local row carrying the mark is this machine's own Lookout.
    let mut local = agent("mine");
    local.lookout = true;
    assert!(!local.read_only_here());
    assert_eq!(local.read_only_notice(), None);
}

#[tokio::test]
async fn a_reseed_is_authoritative_for_its_hub() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1")]);
    app.apply_msg(AppMsg::RemoteSeed {
        hub: "work".into(),
        agents: vec![
            remote_agent("work", "r1", "streaming"),
            remote_agent("work", "r2", "streaming"),
        ],
    });
    assert_eq!(app.all_agents.len(), 3);

    // r2 ended while we weren't looking; the fresh roster drops it.
    app.apply_msg(AppMsg::RemoteSeed {
        hub: "work".into(),
        agents: vec![remote_agent("work", "r1", "streaming")],
    });
    let ids: Vec<&str> = app
        .all_agents
        .iter()
        .map(|a| a.session_id.as_str())
        .collect();
    assert_eq!(ids, vec!["s1", "r1"], "local rows untouched, r2 gone");
}

#[tokio::test]
async fn opening_a_remote_agent_is_transcript_only_and_gates_local_ops() {
    let mut app = test_app();
    app.apply_msg(AppMsg::RemoteSeed {
        hub: "work".into(),
        agents: vec![remote_agent("work", "r1", "streaming")],
    });
    app.selected = 1;
    app.open_agent();

    assert_eq!(
        app.chat_mode,
        ChatMode::Transcript,
        "no local PTY exists — the chat opens on the transcript"
    );
    assert!(app.terms.is_empty(), "no terminal was warmed");

    // Local-only operations decline with a hint instead of failing on use.
    app.new_terminal_tab();
    assert_eq!(app.workspace().map(|ws| ws.tabs.len()), Some(1));
    app.open_runs();
    assert!(app.runs_open.is_none());
    app.open_model_picker();
    assert!(
        app.picker.is_some(),
        "remote model switches are hub-qualified"
    );
    app.picker = None;
    app.open_handoff_picker();
    assert!(app.picker.is_some(), "a handoff goes on over there");
    app.picker = None;
    app.open_rename();
    assert!(app.rename.is_none());
    app.respawn();
    assert_eq!(
        app.toast(),
        Some("remote session — respawn it on its own machine")
    );
}

#[tokio::test]
async fn the_remote_drivers_calls_are_hub_qualified() {
    let mut app = test_app();
    app.apply_msg(AppMsg::RemoteSeed {
        hub: "work".into(),
        agents: vec![remote_agent("work", "r1", "waiting_input")],
    });
    assert_eq!(
        app.driver_for("r1").hub.as_ref().map(|h| h.as_str()),
        Some("work")
    );
    assert_eq!(app.driver_for("nope").hub, None, "unknown ids stay local");
    assert_eq!(app.driver().hub, None, "the plain driver is always local");
}

#[test]
fn bus_statusline_event_applies_status_line() {
    let mut app = test_app();
    app.apply_bus_event(crate::bus::BusEvent {
        topic: "sessions.statusline".into(),
        data: serde_json::json!({
            "sessionId": "s1",
            "statusLine": { "text": "building…" },
        }),
        hub: None,
    });
    assert!(app.status_lines.contains_key("s1"));
}

#[test]
fn pty_bytes_event_feeds_the_terminal() {
    let mut app = test_app();
    app.terms.insert("s1".into(), crate::terminal::Term::new());
    app.apply_bus_event(crate::bus::BusEvent {
        topic: "pty.bytes.s1".into(),
        data: serde_json::json!(base64::engine::general_purpose::STANDARD.encode("hello")),
        hub: None,
    });
    let screen = app.terms.get("s1").unwrap().screen();
    assert!(
        screen.contents().contains("hello"),
        "got {:?}",
        screen.contents()
    );
}

#[tokio::test]
async fn respawn_refuses_a_running_agent() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "responding")]);
    app.selected = 1;
    app.respawn();
    assert_eq!(app.toast(), Some("agent is still running"));
}

#[test]
fn status_line_applied_and_pruned_with_session() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1")]);
    app.apply_status_line(
        "s1".into(),
        StatusLine {
            context_used_pct: Some(50.0),
            ..Default::default()
        },
    );
    assert!(app.status_lines.contains_key("s1"));
    app.set_agents(vec![]); // session gone → statusline pruned
    assert!(!app.status_lines.contains_key("s1"));
}

#[tokio::test]
async fn notes_open_loads_existing_text() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "responding")]);
    app.selected = 1;
    app.notes.insert("/repo".into(), "remember this".into());
    app.open_notes();
    assert_eq!(
        app.notes_view.as_ref().map(|n| n.text.as_str()),
        Some("remember this")
    );
}

#[tokio::test]
async fn terminal_stays_warm_across_close_and_prunes_when_gone() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1")]);
    app.selected = 1; // row 0 is the Dashboard; the agent is row 1

    app.open_agent();
    assert!(
        app.terms.contains_key("s1"),
        "opening creates a warm terminal"
    );
    assert!(
        app.workspaces.contains_key("s1"),
        "opening creates a workspace"
    );

    app.close_chat();
    assert!(
        app.terms.contains_key("s1"),
        "terminal stays warm after leaving the pane (so re-open is instant)"
    );

    // Agent disappears from the list → its terminal is pruned.
    app.set_agents(vec![]);
    assert!(
        !app.terms.contains_key("s1"),
        "terminal pruned once the session is gone"
    );
}

#[tokio::test]
async fn shell_tabs_add_switch_and_close() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1")]);
    app.selected = 1;
    app.open_agent();
    assert_eq!(
        app.workspace().unwrap().tabs.len(),
        1,
        "starts with the claude tab"
    );

    app.add_shell_tab("s1".into(), "sh-1".into());
    let ws = app.workspace().unwrap();
    assert_eq!(ws.tabs.len(), 2);
    assert_eq!(ws.active, 1, "switches to the new shell tab");
    assert_eq!(app.chat_session_id().as_deref(), Some("sh-1"));

    app.tab_prev();
    assert_eq!(
        app.chat_session_id().as_deref(),
        Some("s1"),
        "back to claude tab"
    );
    app.tab_next();
    assert_eq!(app.chat_session_id().as_deref(), Some("sh-1"));

    app.close_tab(); // closes the active shell tab
    assert_eq!(app.workspace().unwrap().tabs.len(), 1);
    assert_eq!(app.chat_session_id().as_deref(), Some("s1"));
}

#[tokio::test]
async fn splits_tile_focus_and_collapse() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1"), agent("s2"), agent("s3")]);
    app.selected = 1; // first agent (s1)
    app.open_agent();
    assert_eq!(app.tiles, vec!["s1".to_string()]);
    assert_eq!(app.tile_focus, 0);

    // Split brings the next untiled agent into a new pane and focuses it.
    app.split_pane(SplitDir::Columns);
    assert_eq!(app.tiles, vec!["s1".to_string(), "s2".to_string()]);
    assert_eq!(app.tile_focus, 1);
    assert_eq!(app.open_agent_id(), Some("s2"));

    // Focus wraps around the tiles.
    app.focus_pane(1);
    assert_eq!(app.tile_focus, 0);
    assert_eq!(app.open_agent_id(), Some("s1"));

    // A third split, then close the focused pane.
    app.focus_pane(-1); // back to s2
    app.split_pane(SplitDir::Rows);
    assert_eq!(
        app.tiles,
        vec!["s1".to_string(), "s2".to_string(), "s3".to_string()]
    );
    assert_eq!(app.tile_focus, 2);
    app.close_pane();
    assert_eq!(app.tiles, vec!["s1".to_string(), "s2".to_string()]);

    // only_pane keeps just the focused tile; the last close leaves the view.
    app.only_pane();
    assert_eq!(app.tiles.len(), 1);
    app.close_pane();
    assert_eq!(app.view, View::List);
    assert!(app.tiles.is_empty());
}

#[tokio::test]
async fn split_with_no_other_agent_toasts() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1")]);
    app.selected = 1;
    app.open_agent();
    app.split_pane(SplitDir::Columns);
    assert_eq!(app.tiles.len(), 1);
    assert_eq!(app.toast(), Some("no other agent to split"));
}

#[tokio::test]
async fn tiles_prune_when_a_session_vanishes() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1"), agent("s2")]);
    app.selected = 1;
    app.open_agent();
    app.split_pane(SplitDir::Columns); // tiles = [s1, s2], focus s2
    assert_eq!(app.tiles.len(), 2);
    // s2 goes away — its tile drops and focus stays in range.
    app.set_agents(vec![agent("s1")]);
    assert_eq!(app.tiles, vec!["s1".to_string()]);
    assert!(app.tile_focus < app.tiles.len());
}

#[tokio::test]
async fn harpoon_pin_jump_and_alternate() {
    let mut app = test_app();
    // Pins are keyed by cwd, so the agents need distinct working dirs.
    app.set_agents(vec![
        agent_cwd("s1", "/a", "responding"),
        agent_cwd("s2", "/b", "responding"),
        agent_cwd("s3", "/c", "responding"),
    ]);
    app.selected = 1;
    app.open_agent(); // s1
    app.harpoon_toggle();
    app.selected = 2;
    app.open_agent(); // s2
    app.harpoon_toggle();
    assert_eq!(app.harpoon, vec!["s1".to_string(), "s2".to_string()]);
    assert_eq!(app.pinned, vec!["s1".to_string(), "s2".to_string()]);

    // Teleport to slot 1, then the alternate-agent toggles back and forth.
    app.harpoon_jump(1);
    assert_eq!(app.open_agent_id(), Some("s1"));
    app.alt_agent();
    assert_eq!(app.open_agent_id(), Some("s2"));
    app.alt_agent();
    assert_eq!(app.open_agent_id(), Some("s1"));

    // Unpin the focused agent; an empty slot just toasts.
    app.harpoon_toggle();
    assert_eq!(app.harpoon, vec!["s2".to_string()]);
    app.harpoon_jump(5);
    assert_eq!(app.toast(), Some("no agent pinned at 5"));
}

#[tokio::test]
async fn legacy_cwd_pins_upgrade_to_the_sessions_living_there() {
    let mut app = test_app();
    // Simulate a legacy tui-pins.json loaded on startup (ordered cwds).
    app.pinned = vec!["/work/alpha".into(), "/work/beta".into()];

    // Nothing live yet → no resolvable pins, and no destructive rewrite.
    app.set_agents(vec![]);
    assert!(app.harpoon.is_empty());

    // Agents appear in those cwds — the legacy values upgrade IN PLACE to
    // their session ids, in pin order (not agent order). From here on the
    // slots are session-keyed: two agents in one cwd can never be ambiguous.
    app.set_agents(vec![
        agent_cwd("new-beta", "/work/beta", "responding"),
        agent_cwd("new-alpha", "/work/alpha", "responding"),
    ]);
    assert_eq!(
        app.harpoon,
        vec!["new-alpha".to_string(), "new-beta".to_string()]
    );
}

#[tokio::test]
async fn hides_hydrated_stopped_orphans() {
    let mut app = test_app();
    // A live agent plus two stopped orphans hydrated from history.
    app.set_agents(vec![
        agent_cwd("s1", "/repo", "responding"),
        agent_cwd("old1", "/a", "stopped"),
        agent_cwd("old2", "/b", "stopped"),
    ]);
    assert_eq!(app.agents.len(), 1);
    assert_eq!(app.agents[0].session_id, "s1");
    assert_eq!(app.hidden_count, 2);

    // An agent we watched live stays visible once it stops (respawnable).
    app.set_agents(vec![agent_cwd("s1", "/repo", "stopped")]);
    assert_eq!(
        app.agents.len(),
        1,
        "s1 was seen live, so it survives stopping"
    );
    assert_eq!(app.hidden_count, 0);

    // Toggling show-all reveals stopped history again.
    app.show_all_sessions = true;
    app.set_agents(vec![
        agent_cwd("s1", "/repo", "stopped"),
        agent_cwd("old1", "/a", "stopped"),
    ]);
    assert_eq!(app.agents.len(), 2);
    assert_eq!(app.hidden_count, 0);
}

#[tokio::test]
async fn stopped_sessions_in_the_hub_open_set_are_paused_and_listed() {
    use crate::open_sessions::OpenSessions;
    let mut app = test_app();
    let open = |version: i64, ids: &[&str]| {
        let ids: serde_json::Map<String, serde_json::Value> = ids
            .iter()
            .map(|id| ((*id).to_string(), serde_json::json!(1)))
            .collect();
        OpenSessions::from_document(&serde_json::json!({"version": version, "open": ids})).unwrap()
    };
    // Stopped when this run first saw them: one the hub still holds open
    // (its app closed), one it does not (history).
    app.set_agents(vec![
        agent_cwd("paused", "/a", "stopped"),
        agent_cwd("old", "/b", "stopped"),
    ]);
    assert!(app.agents.is_empty(), "no open set yet: both are history");

    app.adopt_open_sessions(open(2, &["paused"]), false);
    let ids: Vec<_> = app.agents.iter().map(|a| a.session_id.as_str()).collect();
    assert_eq!(ids, ["paused"], "the open set lists it without the toggle");
    assert_eq!(app.agents[0].display_state(), "paused");
    assert_eq!(app.agents[0].state(), "stopped", "logic still sees stopped");
    assert_eq!(app.hidden_count, 1);

    // A stale or duplicate change event is ignored; a newer one that marks it
    // ended keeps it listed but no longer Paused.
    app.adopt_open_sessions(open(1, &[]), true);
    app.adopt_open_sessions(open(2, &[]), true);
    assert_eq!(app.agents.len(), 1);
    app.adopt_open_sessions(
        OpenSessions::from_document(&serde_json::json!({
            "version": 3, "open": {"paused": 1}, "ended": {"paused": 2}
        }))
        .unwrap(),
        true,
    );
    assert_eq!(
        app.agents.len(),
        1,
        "ended on purpose: still on the sidebar"
    );
    assert_eq!(app.agents[0].display_state(), "stopped");
    // Archived (Hide): the hub drops it from the set, so it goes.
    app.adopt_open_sessions(open(4, &[]), true);
    assert!(app.agents.is_empty(), "hidden by the hub: back to history");

    // A live session is never "paused", whatever the set says.
    app.adopt_open_sessions(open(5, &["live"]), true);
    app.set_agents(vec![agent_cwd("live", "/c", "input")]);
    assert_eq!(app.agents[0].display_state(), "input");
}

#[tokio::test]
async fn the_cleanup_prompt_follows_the_hub_and_its_undo_expires() {
    use crate::open_sessions::{OpenSessions, UNDO_WINDOW};
    let mut app = test_app();
    let doc = |version: i64, suggested: bool| {
        OpenSessions::from_document(&serde_json::json!({
            "version": version, "open": {},
            "cleanup": {"ended": 24, "threshold": 20, "suggested": suggested, "snoozedAt": null}
        }))
        .unwrap()
    };
    assert!(crate::ui::cleanup_notice_for_tests(&app).is_none());

    app.adopt_open_sessions(doc(1, true), false);
    assert_eq!(
        crate::ui::cleanup_notice_for_tests(&app).as_deref(),
        Some(" 24 ended sessions on your sidebar · space C clean up ·")
    );
    // Without a bus the chooser can't act, so it says so instead of opening.
    app.open_cleanup();
    assert!(!app.cleanup_chooser);
    // Open, a stray key does nothing, esc closes without acting.
    app.cleanup_chooser = true;
    press(&mut app, 'z');
    assert!(app.cleanup_chooser);
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert!(!app.cleanup_chooser);

    // A finished cleanup offers its undo first, then lets it lapse.
    app.cleanup_done(vec!["a".into(), "b".into()]);
    assert_eq!(app.cleanup_undo().map(<[String]>::len), Some(2));
    assert_eq!(
        crate::ui::cleanup_notice_for_tests(&app).as_deref(),
        Some(" hid 2 sessions · space u undo ·")
    );
    app.cleanup_undo = Some((vec!["a".into()], Instant::now() - UNDO_WINDOW));
    assert!(app.cleanup_undo().is_none(), "undo lapses after its window");
    app.undo_cleanup();
    assert!(app
        .toast
        .as_ref()
        .is_some_and(|(t, _)| t == "nothing to undo"));

    // The hub withdrawing the suggestion clears the notice.
    app.adopt_open_sessions(doc(2, false), true);
    assert!(crate::ui::cleanup_notice_for_tests(&app).is_none());
}

#[tokio::test]
async fn chats_that_cannot_be_saved_are_told_until_read_and_again_when_it_comes_back() {
    use crate::open_sessions::OpenSessions;
    let mut app = test_app();
    let mut version = 0;
    let mut says = |app: &mut App, why: Option<&str>| {
        version += 1;
        let mut doc = serde_json::json!({"version": version, "open": {}});
        if let Some(why) = why {
            doc["chatsProblem"] = why.into();
        }
        app.adopt_open_sessions(OpenSessions::from_document(&doc).unwrap(), true);
        crate::ui::chats_notice_for_tests(app)
    };
    assert_eq!(says(&mut app, None), None);
    let told = " There is a problem with your saved chats (space k ok): disk full ·";
    assert_eq!(says(&mut app, Some("disk full")).as_deref(), Some(told));
    press(&mut app, ' ');
    press(&mut app, 'k');
    assert_eq!(says(&mut app, Some("disk full")), None, "it was read");
    assert!(says(&mut app, Some("the file is damaged")).is_some());
    assert_eq!(says(&mut app, None), None);
    assert_eq!(says(&mut app, Some("disk full")).as_deref(), Some(told));
}

#[test]
fn cleanup_hidden_ids_ignore_junk() {
    let ids = super::cleanup::hidden_ids(&serde_json::json!({"hidden": ["a", "", 3, "b"]}));
    assert_eq!(ids, ["a", "b"]);
    assert!(super::cleanup::hidden_ids(&serde_json::json!({})).is_empty());
}

#[tokio::test]
async fn the_open_set_never_marks_a_peer_row_paused() {
    use crate::open_sessions::OpenSessions;
    let mut app = test_app();
    app.adopt_open_sessions(
        OpenSessions::from_document(&serde_json::json!({"version": 1, "open": {"r": 1}})).unwrap(),
        false,
    );
    let row = serde_json::json!({"sessionId": "r", "status": "ended", "cwd": "/x"});
    let remote = crate::federation::agent_from_snapshot("peer", &row).unwrap();
    app.remote.seed("peer", vec![remote]);
    app.fold_fleet();
    assert!(app.all_agents.iter().all(|a| !a.paused));
}

#[tokio::test]
async fn sidebar_filter_narrows_and_preserves_the_full_set() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s1", "/work/alpha", "responding"),
        agent_cwd("s2", "/work/beta", "responding"),
        agent_cwd("s3", "/other/gamma", "responding"),
    ]);
    assert_eq!(app.agents.len(), 3);

    // Filter by a cwd subsequence — the view narrows, the full set is intact.
    app.open_filter();
    assert!(app.filter_editing);
    for c in "beta".chars() {
        app.handle_filter_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(app.agents.len(), 1);
    assert_eq!(app.agents[0].session_id, "s2");
    assert_eq!(
        app.all_agents.len(),
        3,
        "filter is a view; full set is untouched"
    );

    // A poll while filtered keeps the filter applied.
    app.handle_filter_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.filter_editing);
    app.set_agents(vec![
        agent_cwd("s1", "/work/alpha", "responding"),
        agent_cwd("s2", "/work/beta", "responding"),
    ]);
    assert_eq!(app.agents.len(), 1);
    assert_eq!(app.agents[0].session_id, "s2");

    // Esc clears the filter and restores the full view.
    app.open_filter();
    app.handle_filter_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.filter.is_none());
    assert_eq!(app.agents.len(), 2);
}

#[tokio::test]
async fn vim_count_repeats_and_jumps() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press = |app: &mut App, c: char| {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
    };
    let mut app = test_app();
    app.set_agents(vec![
        agent("s1"),
        agent("s2"),
        agent("s3"),
        agent("s4"),
        agent("s5"),
    ]);
    app.selected = 0; // dashboard row

    // `3j` moves the selection down three rows.
    press(&mut app, '3');
    assert_eq!(app.count, Some(3));
    press(&mut app, 'j');
    assert_eq!(app.selected, 3);
    assert_eq!(app.count, None, "count clears after the motion");

    // `2G` jumps to agent 2.
    press(&mut app, '2');
    press(&mut app, 'G');
    assert_eq!(app.selected, 2);
}

/// An answer of `sessions.search` with one match a session.
fn searched(query: &str, sessions: &[&str], last: bool) -> AppMsg {
    let hits = sessions
        .iter()
        .map(|id| serde_json::json!({"session_id": id, "snippet": query, "cwd": "/w/repo"}));
    let hits: Vec<_> = hits.collect();
    let reply = serde_json::json!({"results": hits, "machines": [{"hub": "barn", "state": "off"}]});
    AppMsg::Searched {
        query: query.into(),
        reply: Box::new(Ok(reply)),
        last,
    }
}

/// A subagent's chat is one of its own: a row that is only read.
#[tokio::test]
async fn a_match_of_a_subagent_opens_its_chat_at_the_message() {
    use crossterm::event::KeyCode;
    let mut app = test_app();
    app.open_search();
    for c in "world".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    let hit = serde_json::json!({"session_id": "s1", "agent_id": "kid", "title": "Fix",
        "snippet": "world 2", "seq": 2, "more": true, "cwd": "/w/repo"});
    app.apply_msg(AppMsg::Searched {
        query: "world".into(),
        reply: Box::new(Ok(serde_json::json!({"results": [hit]}))),
        last: true,
    });
    let chosen = app.search.as_ref().unwrap().chosen().unwrap().clone();
    assert_eq!(subagent(&chosen.session_id), Some(("s1", "kid")));
    assert_eq!(
        (chosen.name.as_str(), chosen.more),
        ("subagent of Fix", true)
    );
    key(&mut app, KeyCode::Enter);
    let id = app.chat_session_id().unwrap();
    assert_eq!(id, chosen.session_id);
    app.apply_msg(AppMsg::Transcript {
        session_id: id.as_str().into(),
        snapshot: window(&["hello", "world 2"], 1),
        limit: app.conv_limit(&id),
    });
    assert!(app.landing.as_ref().unwrap().ready);
    assert!(app.blocked(&id));
    assert!(app.toast().unwrap().contains("parent session"));
}

#[tokio::test]
async fn a_search_shows_only_answers_to_what_is_typed_and_says_what_was_left_out() {
    use crossterm::event::KeyCode;
    let mut app = test_app();
    app.open_search();
    for c in "world".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    app.apply_msg(searched("worl", &["s9"], true));
    assert!(app.search.as_ref().unwrap().hits.is_empty(), "an older one");
    app.apply_msg(searched("world", &["s1", "s2"], false));
    assert!(app.search.as_ref().unwrap().searching());
    key(&mut app, KeyCode::Down);
    // The linked machines' matches come in between: the selection stays put.
    app.apply_msg(searched("world", &["s1", "s3", "s2"], true));
    let search = app.search.as_ref().unwrap();
    assert_eq!(search.chosen().unwrap().session_id, "s2");
    assert_eq!(search.chosen().unwrap().name, "repo");
    assert!(!search.searching());
    assert_eq!(
        search.note.as_deref(),
        Some("Not searched: barn (not connected).")
    );
    // One letter is not searched for, and the user is told.
    for _ in 0..4 {
        key(&mut app, KeyCode::Backspace);
    }
    let search = app.search.as_ref().unwrap();
    assert!(search.hits.is_empty() && !search.searching());
    let told = search.note.clone().unwrap();
    assert!(told.contains("at least two characters"), "{told}");
    // One that is a word is.
    key(&mut app, KeyCode::Backspace);
    assert_eq!(app.search.as_ref().unwrap().note, None);
    key(&mut app, KeyCode::Char('搜'));
    let search = app.search.as_ref().unwrap();
    assert!(search.searching() && search.note.is_none());
}

#[tokio::test]
async fn shell_sessions_are_hidden_from_the_sidebar() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1")]);
    app.selected = 1;
    app.open_agent();
    app.add_shell_tab("s1".into(), "sh-1".into());

    // claudemon now also lists the shell session.
    app.set_agents(vec![agent("s1"), agent("sh-1")]);
    assert_eq!(app.all_agents.len(), 2, "the shell is still a live session");
    assert_eq!(app.agents.len(), 1, "but it's hidden from the sidebar");
    assert!(app.agents.iter().all(|a| a.session_id != "sh-1"));
    assert!(app.is_shell_session("sh-1"));
    // The shell tab still resolves (its terminal/title render, not "ended").
    assert_eq!(app.chat_session_id().as_deref(), Some("sh-1"));
    assert!(app.chat_agent().is_some());
}

#[tokio::test]
async fn palette_has_commands_and_finds_agents_by_cwd() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/work/alpha", "responding")]);
    app.open_palette();
    let p = app.palette.as_mut().unwrap();

    // The command source is present and fuzzy-findable.
    p.query = "vsplit".into();
    p.refilter();
    assert!(p
        .visible()
        .any(|it| matches!(&it.action, PaletteAction::Command(c) if c == "vsplit")));

    // An agent is findable by a substring of its cwd (in the hint).
    p.query = "alpha".into();
    p.refilter();
    assert!(p
        .visible()
        .any(|it| matches!(&it.action, PaletteAction::OpenAgent(_))));
}

#[tokio::test]
async fn ex_commands_dispatch() {
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s1", "/work/alpha", "responding"),
        agent_cwd("s2", "/work/beta", "responding"),
    ]);
    app.selected = 1;
    app.open_agent();

    app.run_command("vsplit");
    assert_eq!(app.tiles.len(), 2, ":vsplit tiles another agent");
    app.run_command("only");
    assert_eq!(app.tiles.len(), 1, ":only collapses to one pane");

    app.run_command("filter beta");
    assert_eq!(app.filter.as_deref(), Some("beta"));
    assert_eq!(app.agents.len(), 1);

    app.run_command("nonsense");
    assert_eq!(app.toast(), Some("unknown command: nonsense"));

    app.run_command("q");
    assert!(app.should_quit);
}

#[test]
fn managed_spawned_records_provider_and_prunes() {
    let mut app = test_app();
    app.apply_msg(AppMsg::ManagedSpawned {
        session_id: "m1".into(),
        provider: "codex".into(),
    });
    assert_eq!(
        app.managed_providers.get("m1").map(Provider::as_str),
        Some("codex")
    );
    // The record is pruned once the session leaves the live set.
    app.set_agents(vec![]);
    assert!(!app.managed_providers.contains_key("m1"));
}

#[test]
fn permission_mode_message_remembers_mode() {
    let mut app = test_app();
    app.apply_msg(AppMsg::PermissionMode {
        session_id: "s1".into(),
        mode: "plan".into(),
    });
    assert_eq!(app.perm_modes.get("s1").map(String::as_str), Some("plan"));
    assert_eq!(app.toast(), Some("Mode: plan"));
}

/// A switch shows at once on the row it was made for, in this client's words.
#[test]
fn a_codex_access_switch_is_shown_on_its_row() {
    let mut app = test_app();
    let row = serde_json::json!({"session_id":"c1","provider":"codex","permission_mode":"ask"});
    app.set_agents(vec![serde_json::from_value(row).unwrap()]);
    app.apply_msg(AppMsg::PermissionMode {
        session_id: "c1".into(),
        mode: "workspace".into(),
    });
    assert_eq!(app.toast(), Some("Mode: own folder only"));
    assert_eq!(
        app.agents[0].codex_access(),
        Some(workspacer_kernel::CodexAccess::Workspace)
    );
}

#[tokio::test]
async fn model_picker_pending_tracks_managed_provider() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "responding")]);
    app.selected = 1;

    // Unknown provider → treated as claude → free-text picker, not pending.
    app.open_model_picker();
    {
        let p = app.picker.as_ref().unwrap();
        assert!(!p.pending);
        assert!(p.allow_free_text);
        assert!(matches!(&p.kind, PickerKind::Model { provider, .. } if provider == "claude"));
    }
    app.picker = None;

    // Known managed → picker starts pending while it fetches the model list.
    app.managed_providers.insert("s1".into(), "codex".into());
    app.open_model_picker();
    assert!(app.picker.as_ref().unwrap().pending);
}

#[test]
fn provider_for_prefers_wire_field_then_falls_back_to_local_map() {
    let mut app = test_app();

    // Wire field carries the provider — resolved with no local map entry.
    let codex: Agent = serde_json::from_value(serde_json::json!({
        "session_id": "s1", "mode": "input", "provider": "codex"
    }))
    .unwrap();
    app.set_agents(vec![codex]);
    assert_eq!(app.provider_for("s1"), "codex");

    // A plain wire "claude" session with no local entry stays claude.
    app.set_agents(vec![agent_cwd("s2", "/repo", "input")]);
    assert_eq!(app.provider_for("s2"), "claude");

    // A just-spawned managed agent not yet in the refreshed list: the local
    // map bridges the gap until the wire field arrives.
    app.apply_msg(AppMsg::ManagedSpawned {
        session_id: "s3".into(),
        provider: "pi".into(),
    });
    assert_eq!(app.provider_for("s3"), "pi");

    // Unknown session (neither list nor map) → claude.
    assert_eq!(app.provider_for("nope"), "claude");
}

#[test]
fn picker_models_fold_and_preselect_default() {
    let mut app = test_app();
    app.picker = Some(Picker {
        title: "model".into(),
        kind: PickerKind::Model {
            provider: "codex".into(),
            effort: None,
        },
        session_id: "s1".into(),
        query: String::new(),
        items: Vec::new(),
        matched: Vec::new(),
        selected: 0,
        pending: true,
        allow_free_text: true,
    });
    app.apply_msg(AppMsg::PickerModels {
        session_id: "s1".into(),
        models: vec![
            crate::claudemon::ProviderModel {
                id: "a".into(),
                label: None,
                default: false,
            },
            crate::claudemon::ProviderModel {
                id: "b".into(),
                label: Some("Model B".into()),
                default: true,
            },
        ],
    });
    let p = app.picker.as_ref().unwrap();
    assert!(!p.pending);
    assert_eq!(p.items.len(), 2);
    assert_eq!(
        p.chosen().map(|i| i.id.as_str()),
        Some("b"),
        "default model preselected"
    );
}

#[tokio::test]
async fn handoff_picker_lists_target_providers() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "responding")]);
    app.selected = 1;
    app.open_handoff_picker();
    let p = app.picker.as_ref().unwrap();
    assert!(matches!(p.kind, PickerKind::Handoff { .. }));
    // Derived from ALL_PROVIDERS rather than a literal: a handoff can target
    // any harness this TUI can spawn, so adding a provider is supposed to widen
    // this list — a hardcoded count only ever means "someone added a backend".
    // Until the hub answers what it can start, every harness is offered.
    assert_eq!(p.items.len(), crate::providers::ALL_PROVIDERS.len());
    for want in crate::providers::ALL_PROVIDERS {
        assert!(
            p.items.iter().any(|i| *want == i.id.as_str()),
            "handoff picker is missing {want}"
        );
    }
}

#[tokio::test]
async fn managed_provider_spawn_flow_selects_provider() {
    // The spawn modal cycles the provider; a non-claude choice takes the
    // managed path (no profile needed).
    let mut app = test_app();
    app.open_spawn();
    app.spawn_form.as_mut().unwrap().provider_idx = 1; // "codex"
    assert_eq!(app.spawn_provider_choices()[1], "codex");
}

// ── the spawn modal offers only what is installed ───────────────────────────
//
// Five harnesses, one or two installed: cycling the other three is cycling
// spawn failures. `launch.providers` is the answer and `provider_idx` indexes
// the FILTERED list, so these pin both halves — the narrowing, and the
// fail-open that keeps a harness visible when nothing has answered.

#[tokio::test]
async fn spawn_modal_offers_only_installed_harnesses() {
    let mut app = test_app();
    app.apply_msg(AppMsg::InstalledProviders(vec![
        Provider::Claude,
        Provider::OpenCode,
    ]));
    assert_eq!(app.spawn_provider_choices(), vec!["claude", "opencode"]);

    // ← / → cycle within the narrowed list, and submit resolves through it —
    // index 1 is opencode here, not the codex it would be in the full list.
    app.open_spawn();
    app.handle_spawn_key(crossterm::event::KeyEvent::from(
        crossterm::event::KeyCode::Right,
    ));
    assert_eq!(app.spawn_form.as_ref().unwrap().provider_idx, 1);
    assert_eq!(app.spawn_provider_choices()[1], "opencode");
    // And it wraps at the end of the SHORT list rather than walking a hidden one.
    app.handle_spawn_key(crossterm::event::KeyEvent::from(
        crossterm::event::KeyCode::Right,
    ));
    assert_eq!(app.spawn_form.as_ref().unwrap().provider_idx, 0);
}

#[tokio::test]
async fn an_answer_landing_late_clamps_the_open_modal() {
    let mut app = test_app();
    app.open_spawn();
    app.spawn_form.as_mut().unwrap().provider_idx = 4; // "pi", in the full list
                                                       // The probe fired on open answers a moment later with a shorter list; the
                                                       // cursor must not be left pointing past its end.
    app.apply_msg(AppMsg::InstalledProviders(vec![Provider::Claude]));
    assert_eq!(app.spawn_form.as_ref().unwrap().provider_idx, 0);
    assert_eq!(app.spawn_provider_choices(), vec!["claude"]);
}

#[tokio::test]
async fn handoff_picker_keeps_the_source_harness_when_it_is_not_detected() {
    let mut app = test_app();
    let mut a = agent_cwd("s1", "/repo", "responding");
    a.provider = Provider::OpenCode;
    app.set_agents(vec![a]);
    app.selected = 1;
    // Detection knows only claude, but this session is demonstrably running on
    // opencode — dropping it would leave the picker unable to offer the
    // same-harness handoff that is its most common use.
    app.open_handoff_picker();
    app.apply_msg(AppMsg::Successors {
        session_id: "s1".into(),
        rows: serde_json::json!([
            { "provider": "claude", "found": true },
            { "provider": "opencode", "found": false },
        ]),
    });
    let ids: Vec<String> = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .map(|i| i.id.clone())
        .collect();
    assert_eq!(ids, vec!["claude".to_string(), "opencode".to_string()]);
}

fn agent_stream(id: &str) -> Agent {
    serde_json::from_value(serde_json::json!({
        "session_id": id, "cwd": "/repo", "mode": "responding", "transport": "stream"
    }))
    .unwrap()
}

#[tokio::test]
async fn stream_sessions_open_transcript_only_without_warming_a_pty() {
    let mut app = test_app();
    app.set_agents(vec![agent_stream("s1")]);
    app.selected = 1;
    app.open_agent();
    assert_eq!(
        app.chat_mode,
        ChatMode::Transcript,
        "headless sessions default straight to the transcript"
    );
    assert!(
        app.terms.is_empty(),
        "no PTY stream is warmed for a stream-transport session"
    );

    // The `t` terminal toggle is a no-op with a toast.
    app.toggle_chat_mode();
    assert_eq!(app.chat_mode, ChatMode::Transcript);
    assert!(app.terms.is_empty());
    assert_eq!(app.toast(), Some("headless session — no terminal"));
}

/// It has no terminal, only its chat, whatever it ran on.
#[tokio::test]
async fn a_stopped_session_opens_on_its_chat_and_a_resumed_one_on_its_terminal() {
    let mut app = test_app();
    app.show_all_sessions = true;
    app.set_agents(vec![agent_cwd("s1", "/repo", "stopped")]);
    app.selected = 1;
    app.open_agent();
    assert_eq!(app.chat_mode, ChatMode::Transcript);
    app.toggle_chat_mode();
    assert_eq!(app.chat_mode, ChatMode::Transcript);
    assert_eq!(app.toast(), Some("stopped session — no terminal"));
    assert!(app.terms.is_empty() && app.no_terminal.is_empty());

    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.close_chat();
    app.open_agent();
    assert_eq!(app.chat_mode, ChatMode::Terminal);
    assert!(app.terms.contains_key("s1"));
}

/// Its last screen may say why it ended, which its chat does not.
#[tokio::test]
async fn a_session_that_stops_keeps_its_last_screen_until_it_is_opened_again() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    app.set_agents(vec![agent_cwd("s1", "/repo", "stopped")]);
    assert_eq!(app.chat_mode, ChatMode::Terminal);
    // There is nothing left to type into: writing goes to its chat.
    app.dispatch_action(crate::keys::Action::Attach);
    assert!(!app.term_attached());
    assert_eq!(app.chat_mode, ChatMode::Transcript);
    assert!(app.insert_mode);

    app.close_chat();
    app.open_agent();
    assert_eq!(app.chat_mode, ChatMode::Transcript);
    app.toggle_chat_mode();
    assert_eq!(app.chat_mode, ChatMode::Terminal, "the last screen");
}

#[tokio::test]
async fn ensure_terminal_never_streams_a_headless_session() {
    let mut app = test_app();
    app.set_agents(vec![agent_stream("s1")]);
    app.ensure_terminal("s1".into());
    assert!(app.terms.is_empty() && app.term_tasks.is_empty());
    assert!(
        app.no_terminal.contains("s1"),
        "recorded so watch panes say 'transcript only'"
    );
}

#[tokio::test]
async fn send_echo_survives_stale_refolds_and_retires_on_match() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    app.input = "hello there".into();
    app.send_input();
    assert_eq!(app.pending_echo.as_deref(), Some("hello there"));
    assert!(app.input.is_empty(), "the composer clears on send");

    // A refold that doesn't yet carry the message keeps the echo…
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: snapshot(&["an older message"]),
        limit: CONVERSATION_PAGE,
    });
    assert_eq!(app.pending_echo.as_deref(), Some("hello there"));

    // …and the refold whose trailing user message matches retires it.
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: snapshot(&["an older message", "hello there"]),
        limit: CONVERSATION_PAGE,
    });
    assert!(app.pending_echo.is_none());
}

#[tokio::test]
async fn a_message_to_the_lookout_shows_once_without_the_hubs_digest() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    app.input = "whats your name".into();
    app.send_input();
    let delivered = format!(
        "{}\n```lookout-digest\n- Update the CLI [d2ac] in demo: finished\n```\n\nwhats your name",
        workspacer_kernel::hub_blocks::DIGEST_HEADING
    );
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: snapshot(&[&delivered]),
        limit: CONVERSATION_PAGE,
    });
    assert!(app.pending_echo.is_none(), "the delivered turn retires it");
    assert_eq!(app.turns().len(), 1);
    assert!(
        matches!(&app.turns()[0].parts[..], [crate::types::Part::Text(s)] if s == "whats your name")
    );
}

#[tokio::test]
async fn send_failure_restores_the_composer_and_drops_the_echo() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    app.input = "ship it".into();
    app.send_input();
    assert!(app.pending_echo.is_some());

    app.apply_msg(AppMsg::SendFailed {
        session_id: "s1".into(),
        text: "ship it".into(),
        error: "connection refused".into(),
    });
    assert!(app.pending_echo.is_none());
    assert_eq!(app.input, "ship it", "the message comes back to retry");
    assert_eq!(app.toast(), Some("Failed: connection refused"));
}

/// A failed send's text goes back to its own session's composer, never to
/// the one open now, and leaves the open chat's echo alone.
#[tokio::test]
async fn a_failed_send_goes_back_to_its_own_session_only() {
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s1", "/repo", "input"),
        agent_cwd("s2", "/other", "input"),
    ]);
    app.selected = 1;
    app.open_agent();
    app.input = "for s1".into();
    app.send_input();
    assert!(app.pending_echo.is_some());
    app.input = "typing".into();
    app.apply_msg(AppMsg::SendFailed {
        session_id: "s2".into(),
        text: "for s2".into(),
        error: "connection refused".into(),
    });
    assert_eq!(app.input, "typing", "not into another chat's composer");
    assert_eq!(app.drafts.get("s2").map(String::as_str), Some("for s2"));
    assert!(app.pending_echo.is_some(), "s1's echo is not s2's");
}

/// A first message handed back unsent takes its echo with it.
#[tokio::test]
async fn an_unsent_first_message_retires_its_echo() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    app.input = "first".into();
    app.send_input();
    assert!(app.pending_echo.is_some());
    app.apply_msg(AppMsg::FirstMessageUnsent {
        session_id: "s1".into(),
        text: "first".into(),
        error: "gone".into(),
    });
    assert!(app.pending_echo.is_none());
    assert_eq!(app.input, "first");
}

#[tokio::test]
async fn a_transcript_refold_invalidates_the_memoized_render() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    app.transcript_cache = Some(TranscriptCache {
        width: 80,
        session_id: app.chat_session_id(),
        commits: app.commits(),
        lines: Vec::new(),
        texts: Vec::new(),
    });
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: snapshot(&["fresh"]),
        limit: CONVERSATION_PAGE,
    });
    assert!(
        app.transcript_cache.is_none(),
        "new turns drop the cached lines so the next draw re-renders"
    );
}

/// The memo is keyed on the fold's commit counter, so the render cost of a
/// long conversation is paid when a turn commits — not on every streamed
/// token. Before this split a several-hundred-KB transcript was re-parsed
/// and re-wrapped per token, which the delta rate outruns.
#[tokio::test]
async fn a_streamed_token_does_not_invalidate_the_committed_render() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    app.seed_fold(
        "s1",
        &serde_json::json!({
            "seq": 1,
            "items": [{ "kind": "user_message", "text": "go" }]
        }),
    );
    let before = app.commits();

    // One assistant_text delta: the live tail moves, nothing commits.
    app.apply_msg(AppMsg::ConvDelta(Box::new(crate::claudemon::ConvDelta {
        session_id: "s1".into(),
        seq: 2,
        reset: false,
        items: vec![serde_json::json!({ "kind": "assistant_text", "text": "wor" })],
        epoch: None,
        reactions: None,
    })));
    assert_eq!(
        app.commits(),
        before,
        "streamed text is pending, not a committed turn"
    );
    assert_eq!(app.pending_text(), Some("wor"));

    // A tool call in the same stream DOES commit, so the memo must rebuild.
    app.apply_msg(AppMsg::ConvDelta(Box::new(crate::claudemon::ConvDelta {
        session_id: "s1".into(),
        seq: 3,
        reset: false,
        items: vec![serde_json::json!({
            "kind": "tool_use", "id": "t1", "name": "Bash", "input": {}
        })],
        epoch: None,
        reactions: None,
    })));
    assert!(
        app.commits() > before,
        "a committed turn bumps the render key"
    );
}

/// A sequencing gap must fire ONE resync, not one per delta that lands
/// during the round trip — each of those re-folded the whole conversation,
/// and an older response arriving after a newer one adopted a stale
/// snapshot.
#[tokio::test]
async fn a_sequencing_gap_resyncs_once_while_the_fetch_is_in_flight() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/repo", "input")]);
    app.selected = 1;
    app.open_agent();
    app.seed_fold(
        "s1",
        &serde_json::json!({
            "seq": 1,
            "items": [{ "kind": "user_message", "text": "go" }]
        }),
    );

    let gap = |seq: u64| {
        AppMsg::ConvDelta(Box::new(crate::claudemon::ConvDelta {
            session_id: "s1".into(),
            seq,
            reset: false,
            items: vec![serde_json::json!({ "kind": "assistant_text", "text": "x" })],
            epoch: None,
            reactions: None,
        }))
    };
    // seq 9 can't follow seq 1 with one item — that's the gap.
    app.apply_msg(gap(9));
    assert!(
        app.resyncing.contains_key("s1"),
        "first gap claims the slot"
    );
    assert!(
        !app.begin_resync("s1"),
        "further gaps during the fetch are dropped"
    );

    // The snapshot landing releases the slot for the next real gap.
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: snapshot(&["fresh"]),
        limit: CONVERSATION_PAGE,
    });
    assert!(!app.resyncing.contains_key("s1"));
    assert!(app.begin_resync("s1"), "a later gap can resync again");
}

/// A fetch that fails sends nothing back, so the guard must self-heal
/// rather than wedging resync for the session forever.
#[tokio::test]
async fn a_stale_resync_claim_expires() {
    let mut app = test_app();
    app.resyncing.insert(
        "s1".into(),
        Instant::now() - std::time::Duration::from_secs(30),
    );
    assert!(app.begin_resync("s1"), "a stale claim is reclaimable");
}

fn questions(v: serde_json::Value) -> Vec<crate::types::Question> {
    serde_json::from_value(v).unwrap()
}

#[test]
fn question_flow_clears_when_the_set_is_gone() {
    let mut app = test_app();
    let qs = questions(serde_json::json!([
        {"question": "One?"}, {"question": "Two?"}
    ]));
    app.question_flow = Some(QuestionFlow::new("s1".into(), &qs));
    // s1 is live but no longer has a pending question → the stepper drops.
    app.set_agents(vec![agent("s1")]);
    assert!(app.question_flow.is_none());
}

#[test]
fn question_flow_clears_when_a_same_length_set_supersedes_it() {
    // A different question set of the SAME length (the old one was
    // resolved elsewhere, the agent asked again) must not inherit the
    // stale flow's position and recorded answers.
    let mut app = test_app();
    let old = questions(serde_json::json!([
        {"question": "Old one?"}, {"question": "Old two?"}
    ]));
    let mut flow = QuestionFlow::new("s1".into(), &old);
    flow.idx = 1;
    flow.answers[0] = Some("2".into());
    app.question_flow = Some(flow);

    let asking: Agent = serde_json::from_value(serde_json::json!({
        "session_id": "s1", "cwd": "/w", "mode": "question",
        "pending": {"kind": "question", "questions": [
            {"question": "New one?"}, {"question": "New two?"}
        ]}
    }))
    .unwrap();
    app.set_agents(vec![asking]);
    assert!(
        app.question_flow.is_none(),
        "the superseded flow drops instead of answering unseen questions"
    );
}

#[tokio::test]
async fn jumplist_steps_back_and_forward() {
    let mut app = test_app();
    app.set_agents(vec![agent("s1"), agent("s2"), agent("s3")]);
    app.selected = 1;
    app.open_agent(); // s1
    app.selected = 2;
    app.open_agent(); // s2
    app.selected = 3;
    app.open_agent(); // s3
    app.jump_history(-1);
    assert_eq!(app.open_agent_id(), Some("s2"));
    app.jump_history(-1);
    assert_eq!(app.open_agent_id(), Some("s1"));
    app.jump_history(1);
    assert_eq!(app.open_agent_id(), Some("s2"));
}

// ── sidebar filter ──────────────────────────────────────────────────────

/// `apply_filter` derives the visible `agents` list from `all_agents`. Two
/// rules ride on it that nothing else enforces: TUI-spawned shells never get
/// a sidebar row, and the selection follows the agent it was on rather than
/// the row index it happened to occupy.
#[test]
fn the_filter_narrows_by_name_cwd_or_state() {
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s1", "/repo/alpha", "responding"),
        agent_cwd("s2", "/repo/beta", "input"),
    ]);

    let visible = |app: &App| -> Vec<String> {
        app.agents
            .iter()
            .map(|a| a.session_id.to_string())
            .collect()
    };
    assert_eq!(visible(&app), vec!["s1", "s2"], "no filter shows all");

    app.filter = Some("alpha".into());
    app.apply_filter();
    assert_eq!(visible(&app), vec!["s1"], "matches the cwd");

    app.filter = Some("input".into());
    app.apply_filter();
    assert_eq!(visible(&app), vec!["s2"], "matches the state");

    // Subsequence, not substring — that is what fuzzy_match does. "aph" is
    // not contiguous anywhere in /repo/alpha, but its letters appear in
    // order; /repo/beta has no 'p' after an 'a' at all.
    app.filter = Some("aph".into());
    app.apply_filter();
    assert_eq!(visible(&app), vec!["s1"]);

    app.filter = Some("zzz".into());
    app.apply_filter();
    assert!(visible(&app).is_empty());

    // An empty string is not a filter.
    app.filter = Some(String::new());
    app.apply_filter();
    assert_eq!(visible(&app), vec!["s1", "s2"]);
}

#[test]
fn the_filter_keeps_the_selection_on_the_same_agent() {
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s1", "/repo/alpha", "input"),
        agent_cwd("s2", "/repo/beta", "input"),
    ]);
    app.selected = 2; // row 0 is the dashboard, so this is s2

    app.filter = Some("beta".into());
    app.apply_filter();
    assert_eq!(
        app.selected, 1,
        "s2 is now the only row, and still selected"
    );

    // Filtering the selected agent away drops the selection to the dashboard
    // rather than leaving it pointing at a row that no longer exists.
    app.filter = Some("alpha".into());
    app.apply_filter();
    assert_eq!(app.selected, 0);
}

// ── harpoon ─────────────────────────────────────────────────────────────

/// Pins are session ids; a pin whose agent isn't RUNNING is simply absent
/// from the reachable slots (kept in the store — a stopped session resumes
/// under the same id), so the live slots stay gap-free in pin order.
#[test]
fn harpoon_keeps_pin_order_and_skips_non_running_sessions() {
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s1", "/repo/alpha", "input"),
        agent_cwd("s2", "/repo/beta", "input"),
    ]);
    app.pinned = vec!["s2".into(), "not-running".into(), "s1".into()];
    app.rebuild_harpoon();
    assert_eq!(
        app.harpoon,
        vec!["s2", "s1"],
        "in pin order, not agent order"
    );

    // The session in /repo/beta is REPLACED by a brand-new one in the same
    // cwd: the pin does NOT transfer — the session is the identity now (two
    // agents in one cwd made the old cwd rule ambiguous). The pinned id stays
    // in the store (s2 could resume), just with no reachable slot.
    app.set_agents(vec![
        agent_cwd("s1", "/repo/alpha", "input"),
        agent_cwd("s9", "/repo/beta", "input"),
    ]);
    app.rebuild_harpoon();
    assert_eq!(
        app.harpoon,
        vec!["s1"],
        "a new session is a new agent, not the old pin"
    );
    assert!(
        app.pinned.contains(&"s2".to_string()),
        "the stopped pin is kept, not culled"
    );
}

// ── transport resolution ────────────────────────────────────────────────

/// Which transport a session runs on, and which a respawn should use. These
/// disagree on purpose: an unknown session reads as `pty` for display, but a
/// respawn of one falls back to the *configured* transport, because that is
/// the only signal available for a row we have never seen live.
#[test]
fn transport_reads_the_session_and_respawn_falls_back_to_config() {
    use crate::config::Transport;
    let mut app = test_app();
    let stream: Agent = serde_json::from_value(serde_json::json!({
        "session_id": "s-stream", "cwd": "/repo", "mode": "input", "transport": "stream"
    }))
    .unwrap();
    app.set_agents(vec![agent_cwd("s-pty", "/repo", "input"), stream]);

    assert_eq!(app.transport_for("s-pty"), "pty");
    assert_eq!(app.transport_for("s-stream"), "stream");
    assert_eq!(
        app.transport_for("s-never-seen"),
        "pty",
        "an unknown session displays as pty"
    );

    assert!(!app.is_stream_session("s-pty"));
    assert!(app.is_stream_session("s-stream"));
    assert!(!app.is_stream_session("s-never-seen"));

    // A respawn keeps the session's own transport — flipping one under the
    // user loses a terminal view, or hands out one that cannot exist.
    assert_eq!(app.respawn_transport("s-pty"), Transport::Pty);
    assert_eq!(app.respawn_transport("s-stream"), Transport::Stream);

    // ...but a session we have never seen live respawns on the configured
    // transport, NOT on the pty default that transport_for reports.
    app.transport = Transport::Stream;
    assert_eq!(app.respawn_transport("s-never-seen"), Transport::Stream);
    app.transport = Transport::Pty;
    assert_eq!(app.respawn_transport("s-never-seen"), Transport::Pty);
}

/// The rename toast must report what actually happened.
///
/// `$XDG_CONFIG_HOME/workspacer/` is created by `workspacer serve`; a machine that
/// only ever installed the standalone `wks-tui` has no such directory, so every
/// `names::save` failed with ENOENT — permanently — while this path toasted
/// "Renamed" and the rename was gone on the next launch. The test harness
/// creates only `$XDG_CONFIG_HOME`, exactly like that machine, so the whole
/// suite already ran in the broken state and could not see it.
#[tokio::test]
async fn a_rename_reaches_disk_and_the_toast_says_so() {
    isolate_config();
    let cfg = crate::config::config_dir().expect("config_dir");
    let file = cfg.join("tui-names.json");
    let _ = std::fs::remove_file(&file);

    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s1", "/work/renamed-repo", "input")]);
    app.selected = 1;
    app.open_rename();
    for ch in "backend".chars() {
        app.handle_rename_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char(ch),
        ));
    }
    app.handle_rename_key(crossterm::event::KeyEvent::from(
        crossterm::event::KeyCode::Enter,
    ));

    assert_eq!(
        app.toast(),
        Some("Renamed"),
        "the toast must not claim success for a write that failed"
    );
    assert!(
        file.is_file(),
        "names::save never created {} — the rename lives only in memory and is gone on the next launch",
        file.display()
    );
    assert_eq!(
        crate::names::load()
            .get("/work/renamed-repo")
            .map(String::as_str),
        Some("backend"),
        "the rename did not survive a reload"
    );
}

/// A window snapshot whose first item is not the log's first: `older` texts
/// stand for retained history above it.
fn window(texts: &[&str], window_first_seq: u64) -> Box<serde_json::Value> {
    let items: Vec<serde_json::Value> = texts
        .iter()
        .map(|t| serde_json::json!({ "kind": "user_message", "text": t }))
        .collect();
    Box::new(serde_json::json!({
        "items": items,
        "seq": window_first_seq + texts.len() as u64 - 1,
        "first_seq": 1,
        "window_first_seq": window_first_seq,
    }))
}

#[tokio::test]
async fn a_chat_opens_on_one_page_and_scrolling_up_at_the_top_asks_for_more() {
    let mut app = test_app();
    app.set_agents(vec![agent_stream("s1")]);
    app.selected = 1;
    app.open_agent();
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE);

    // The first page starts past the log's first item: there is more above.
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["newer"], 40),
        limit: CONVERSATION_PAGE,
    });
    assert!(app.chat_has_older());
    app.chat_follow = false;
    app.chat_scroll = 3;
    app.chat_total = 20;

    // Not at the top yet: an upward scroll only scrolls.
    press(&mut app, 'k');
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE);
    assert!(app.older_loading.is_none());

    app.chat_scroll = 0;
    press(&mut app, 'k');
    assert_eq!(
        app.older_loading,
        Some(("s1".to_string(), CONVERSATION_PAGE * 2)),
        "the read is repeated with twice the limit"
    );
    assert_eq!(
        app.conv_limit("s1"),
        CONVERSATION_PAGE,
        "the session's limit is raised only once that read lands"
    );

    // A second press while that read is out asks for nothing more.
    press(&mut app, 'k');
    assert_eq!(
        app.older_loading,
        Some(("s1".to_string(), CONVERSATION_PAGE * 2))
    );

    // The wider snapshot lands: the view keeps its distance from the bottom,
    // and a snapshot reaching the first item ends the paging.
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["older", "newer"], 1),
        limit: CONVERSATION_PAGE * 2,
    });
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE * 2);
    assert_eq!(app.chat_restore, Some(20));
    assert!(app.older_loading.is_none());
    assert!(!app.chat_has_older());
    app.chat_restore = None;
    press(&mut app, 'k');
    assert_eq!(
        app.conv_limit("s1"),
        CONVERSATION_PAGE * 2,
        "nothing older to ask for"
    );
}

#[tokio::test]
async fn a_whole_read_or_an_old_daemon_offers_no_older_page() {
    let mut app = test_app();
    app.set_agents(vec![agent_stream("s1")]);
    app.selected = 1;
    app.open_agent();
    // No window fields at all: an old daemon that ignored `limit`.
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: snapshot(&["all of it"]),
        limit: CONVERSATION_PAGE,
    });
    assert!(!app.chat_has_older());
    app.chat_follow = false;
    press(&mut app, 'k');
    assert!(app.older_loading.is_none());
}

/// A snapshot of a live log: one window, with the epoch its `seq` counts in.
fn live(texts: &[&str], seq: u64, epoch: u64) -> Box<serde_json::Value> {
    let items: Vec<serde_json::Value> = texts
        .iter()
        .map(|t| serde_json::json!({ "kind": "user_message", "text": t }))
        .collect();
    Box::new(serde_json::json!({
        "items": items, "seq": seq, "first_seq": 1, "window_first_seq": 1, "epoch": epoch,
    }))
}

/// Re-opening a chat reads its snapshot again. When that names the position
/// the fold already holds, the fold (and the render memoized for it) is kept.
#[tokio::test]
async fn a_snapshot_the_fold_already_holds_is_not_refolded() {
    let mut app = test_app();
    app.set_agents(vec![agent_stream("s1")]);
    app.selected = 1;
    app.open_agent();
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: live(&["one"], 1, 7),
        limit: CONVERSATION_PAGE,
    });
    let held = app.commits();

    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: live(&["one"], 1, 7),
        limit: CONVERSATION_PAGE,
    });
    assert_eq!(app.commits(), held, "the same position re-folds nothing");

    // More items, another log life, or a daemon naming no epoch: all re-fold.
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: live(&["one", "two"], 2, 7),
        limit: CONVERSATION_PAGE,
    });
    let grown = app.commits();
    assert!(grown > held);
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: live(&["other", "log"], 2, 8),
        limit: CONVERSATION_PAGE,
    });
    let rebuilt = app.commits();
    assert!(
        rebuilt > grown,
        "the same seq in another epoch is another log"
    );
    assert_eq!(app.turns().len(), 1);
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: snapshot(&["other", "log"]),
        limit: CONVERSATION_PAGE,
    });
    assert!(
        app.commits() > rebuilt,
        "no epoch named: nothing to compare"
    );
}

/// A reset frame starts the fold over in the frame's log life, so a snapshot
/// of the old life at the same count is not mistaken for current.
#[tokio::test]
async fn a_reset_delta_moves_the_fold_to_its_log_life() {
    let mut app = test_app();
    app.set_agents(vec![agent_stream("s1")]);
    app.selected = 1;
    app.open_agent();
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: live(&["one"], 1, 7),
        limit: CONVERSATION_PAGE,
    });
    app.apply_msg(AppMsg::ConvDelta(Box::new(crate::claudemon::ConvDelta {
        session_id: "s1".into(),
        seq: 1,
        reset: true,
        items: vec![serde_json::json!({ "kind": "user_message", "text": "rebuilt" })],
        epoch: Some(9),
        reactions: None,
    })));
    let held = app.commits();
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: live(&["one"], 1, 7),
        limit: CONVERSATION_PAGE,
    });
    assert!(
        app.commits() > held,
        "the old life's snapshot is adopted, not skipped"
    );
}

/// The id the app is showing a launch under, read off its Starting row.
fn starting_id(app: &App) -> String {
    let rows: Vec<_> = app.all_agents.iter().filter(|a| a.starting).collect();
    assert_eq!(rows.len(), 1, "exactly one Starting row");
    rows[0].session_id.to_string()
}

#[tokio::test]
async fn a_launch_is_shown_starting_and_focused_before_the_daemon_answers() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/repo", "input")]);
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);

    let id = starting_id(&app);
    assert_eq!(
        app.open_agent_id(),
        Some(id.as_str()),
        "the new agent is focused"
    );
    let row = app.all_agents.iter().find(|a| a.session_id == id).unwrap();
    assert_eq!(row.display_state(), "starting");
    assert_eq!(row.cwd_str(), "/w");
    assert!(
        app.terms.is_empty() && app.no_terminal.is_empty(),
        "nothing is attached to a session the daemon has not confirmed"
    );
    // A terminal asked for early is not opened, and not ruled out either.
    app.ensure_terminal(id.clone());
    assert!(app.terms.is_empty() && !app.no_terminal.contains(id.as_str()));

    // A roster poll that does not list it yet keeps the row.
    app.apply_msg(AppMsg::Agents(vec![agent_cwd("s0", "/repo", "input")]));
    assert_eq!(starting_id(&app), id);

    // The daemon lists it, then the launch is confirmed: one row, the daemon's.
    app.apply_msg(AppMsg::Agents(vec![
        agent_cwd("s0", "/repo", "input"),
        agent_cwd(&id, "/w", "input"),
    ]));
    app.apply_msg(AppMsg::Spawned {
        proposed: id.clone(),
        session_id: id.as_str().into(),
        first_message: None,
    });
    assert!(app.launching.is_empty() && app.starting.is_empty());
    assert_eq!(
        app.all_agents.iter().filter(|a| a.session_id == id).count(),
        1
    );
    assert_eq!(app.open_agent_id(), Some(id.as_str()));
}

#[tokio::test]
async fn a_launch_the_hub_renamed_moves_to_the_real_id() {
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let proposed = starting_id(&app);

    app.apply_msg(AppMsg::Agents(vec![agent_cwd("real", "/w", "input")]));
    app.apply_msg(AppMsg::Spawned {
        proposed: proposed.clone(),
        session_id: "real".into(),
        first_message: None,
    });
    assert_eq!(
        app.open_agent_id(),
        Some("real"),
        "the view follows the real id"
    );
    assert!(
        !app.all_agents.iter().any(|a| a.session_id == proposed),
        "nothing is left under the proposed id"
    );
    assert!(!app.workspaces.contains_key(proposed.as_str()));
    assert!(!app.jumplist.contains(&proposed));
    assert_eq!(app.all_agents.len(), 1);
}

/// A refused launch stays listed, marked, until the user relaunches or
/// dismisses it; nothing opens over what they are doing.
#[tokio::test]
async fn a_refused_launch_keeps_its_row_marked() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/repo", "input")]);
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let proposed = starting_id(&app);
    app.close_chat();

    app.apply_msg(AppMsg::SpawnFailed {
        proposed: proposed.clone(),
        error: "no such provider".into(),
        timed_out: false,
        stopped: false,
    });
    assert!(
        matches!(app.view, View::List),
        "the user stays where they were"
    );
    assert!(app.spawn_form.is_none());
    assert!(app.launching.is_empty());
    let row = app
        .all_agents
        .iter()
        .find(|a| a.session_id == proposed)
        .expect("still listed");
    assert_eq!(row.display_state(), "launch failed");
    assert!(app
        .toast()
        .is_some_and(|t| t.contains("/w") && t.contains("no such provider")));
    // Nothing is read from or sent to it.
    assert!(app.is_launch_row(&proposed));
}

#[tokio::test]
async fn a_resume_is_not_shown_under_a_new_row() {
    let mut app = test_app();
    let mut stopped = agent_cwd("s1", "/repo", "stopped");
    stopped.transport = serde_json::from_value(serde_json::json!("stream")).unwrap();
    app.set_agents(vec![stopped]);
    app.seen_live.insert("s1".into());
    app.set_agents(app.local_agents.clone());
    let before = app.all_agents.len();
    let resumed = app.all_agents[0].clone();
    app.spawn_agent_in(
        "/repo".into(),
        crate::profiles::Profile::default_profile(),
        false,
        None,
        Some(resumed),
    );
    assert_eq!(app.all_agents.len(), before);
    assert!(app.launching.is_empty());
}

/// A first message the hub could not confirm comes back to the user in its
/// session's composer, never sent again on its own.
#[tokio::test]
async fn an_unconfirmed_first_message_is_kept_in_its_chats_composer() {
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s0", "/repo", "input"),
        agent_cwd("m1", "/w", "input"),
    ]);
    app.selected = 1;
    app.open_agent();
    assert_eq!(app.open_agent_id(), Some("s0"));

    app.apply_msg(AppMsg::FirstMessageUnsent {
        session_id: "m1".into(),
        text: "do the thing".into(),
        error: "do not retry automatically: gone".into(),
    });
    assert!(
        app.input.is_empty(),
        "another chat's composer is left alone"
    );
    assert!(app.toast().is_some_and(|t| t.contains("not confirmed")));

    app.selected = 2;
    app.open_agent();
    assert_eq!(app.open_agent_id(), Some("m1"));
    assert_eq!(app.input, "do the thing", "its own chat gets it back");
    assert!(app.drafts.is_empty());
}

/// Every chat has its own composer: text typed into one is kept when the
/// user leaves it (for another chat or the list), never carried into
/// another agent's composer, and a first message handed back while text is
/// typed in its chat joins that text instead of waiting unseen.
#[tokio::test]
async fn each_chat_keeps_its_own_composer() {
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s0", "/repo", "input"),
        agent_cwd("m1", "/w", "input"),
    ]);
    app.selected = 1;
    app.open_agent();
    app.input = "for s0".into();

    app.selected = 2;
    app.open_agent();
    assert_eq!(app.open_agent_id(), Some("m1"));
    assert!(app.input.is_empty(), "s0's text does not follow into m1");
    app.input = "for m1".into();
    app.apply_msg(AppMsg::FirstMessageUnsent {
        session_id: "m1".into(),
        text: "do the thing".into(),
        error: "gone".into(),
    });
    assert_eq!(
        app.input, "do the thing\n\nfor m1",
        "handed back beside what is typed"
    );
    assert!(app
        .toast()
        .is_some_and(|t| t.contains("this chat's composer")));

    // Closing the chat keeps its text for when it is opened again.
    app.close_chat();
    assert!(app.input.is_empty());
    app.selected = 1;
    app.open_agent();
    assert_eq!(app.input, "for s0");
    // A hand-back to a chat not shown waits as its draft, and says so.
    app.apply_msg(AppMsg::FirstMessageUnsent {
        session_id: "m1".into(),
        text: "again".into(),
        error: "gone".into(),
    });
    assert_eq!(app.input, "for s0");
    assert!(app
        .toast()
        .is_some_and(|t| t.contains("that chat's composer")));
    app.selected = 2;
    app.open_agent();
    assert_eq!(app.input, "again\n\ndo the thing\n\nfor m1");
}

/// A claudemon stand-in that records the request line of every call. A
/// spawn is never answered (the launch stays in flight for as long as the
/// test wants); anything else is answered `{}`.
async fn recording_claudemon() -> (Claudemon, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 8192];
            let mut got = 0;
            while !buf[..got].windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf[got..]).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got += n,
                }
            }
            let head = String::from_utf8_lossy(&buf[..got]).to_string();
            let line = head.lines().next().unwrap_or_default().to_string();
            let _ = tx.send(line.clone());
            if line.contains("/spawn") {
                held.push(stream);
                continue;
            }
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await;
        }
    });
    (Claudemon::new(format!("http://{addr}")), rx)
}

/// Every request line recorded so far, after giving spawned tasks a moment.
async fn requests(rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(Some(line)) =
        tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv()).await
    {
        out.push(line);
    }
    out
}

fn key(app: &mut App, code: crossterm::event::KeyCode) {
    app.handle_key(crossterm::event::KeyEvent::new(
        code,
        crossterm::event::KeyModifiers::NONE,
    ));
}

/// The confirmation of a launch the user is already typing into keeps them
/// in insert mode, with what they typed and where they had scrolled.
#[tokio::test]
async fn confirming_a_launch_being_typed_into_keeps_the_composer() {
    for renamed in [false, true] {
        let mut app = test_app();
        app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
        let proposed = starting_id(&app);
        app.insert_mode = true;
        app.input = "hel".into();
        app.chat_follow = false;
        app.chat_scroll = 5;

        let actual = if renamed {
            "real".to_string()
        } else {
            proposed.clone()
        };
        app.apply_msg(AppMsg::Agents(vec![agent_cwd(&actual, "/w", "input")]));
        app.apply_msg(AppMsg::Spawned {
            proposed: proposed.clone(),
            session_id: actual.as_str().into(),
            first_message: None,
        });
        assert_eq!(app.open_agent_id(), Some(actual.as_str()));
        assert!(app.insert_mode, "still typing (renamed: {renamed})");
        assert_eq!(app.input, "hel");
        assert_eq!((app.chat_scroll, app.chat_follow), (5, false));
        // The next keystroke is text, not a normal-mode command.
        key(&mut app, crossterm::event::KeyCode::Char('l'));
        assert_eq!(app.input, "hell");
    }
}

/// A launch the hub renamed while it sat in an unfocused split keeps its
/// tile, under the real id.
#[tokio::test]
async fn a_renamed_launch_in_an_unfocused_split_keeps_its_tile() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/repo", "input")]);
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let proposed = starting_id(&app);
    app.tiles = vec![proposed.clone(), "s0".into()];
    app.tile_focus = 1;
    app.focus_agent("s0".into());
    app.apply_msg(AppMsg::Agents(vec![
        agent_cwd("s0", "/repo", "input"),
        agent_cwd("real", "/w", "input"),
    ]));
    app.apply_msg(AppMsg::Spawned {
        proposed,
        session_id: "real".into(),
        first_message: None,
    });
    assert_eq!(app.tiles, vec!["real".to_string(), "s0".to_string()]);
    assert_eq!(app.open_agent_id(), Some("s0"));
}

/// Nothing about a proposed id reaches the daemon before the launch is
/// answered: no transcript read, no message. A message typed meanwhile is
/// held and sent to the id the launch is confirmed under.
#[tokio::test]
async fn a_launch_in_flight_is_not_asked_about_and_a_message_waits_for_it() {
    let mut app = test_app();
    let (cm, mut rx) = recording_claudemon().await;
    app.claudemon = cm;
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let proposed = starting_id(&app);
    assert_eq!(app.chat_mode, ChatMode::Transcript, "a stream row");

    app.insert_mode = true;
    app.input = "hello".into();
    key(&mut app, crossterm::event::KeyCode::Enter);
    assert!(app.input.is_empty());
    assert_eq!(app.pending_echo.as_deref(), Some("hello"));
    // Other paths that would read or act on it.
    app.maybe_load_transcript();
    app.insert_mode = false;
    app.signal("SIGINT", "Interrupted");
    app.cycle_permission_mode();
    app.dispatch("ok", async { Ok(()) });

    let early = requests(&mut rx).await;
    assert!(
        early.iter().all(|l| !l.contains(&proposed)),
        "nothing names the proposed id but the spawn: {early:?}"
    );
    assert!(early.iter().all(|l| !l.contains("/message")));

    app.apply_msg(AppMsg::Agents(vec![agent_cwd("real", "/w", "input")]));
    app.apply_msg(AppMsg::Spawned {
        proposed,
        session_id: "real".into(),
        first_message: None,
    });
    let after = requests(&mut rx).await;
    assert!(
        after
            .iter()
            .any(|l| l.starts_with("POST /sessions/real/message")),
        "the held message goes to the real id: {after:?}"
    );
    assert!(app.launch_held.is_empty());
}

/// A launch nobody answers is taken back once its deadline passes.
#[tokio::test]
async fn an_unanswered_launch_is_taken_back_at_its_deadline() {
    let mut app = test_app();
    let (cm, _requests) = recording_claudemon().await;
    app.claudemon = cm;
    let (tx, mut msgs) = tokio::sync::mpsc::unbounded_channel();
    app.tx = tx;
    app.launch_deadline = std::time::Duration::from_millis(100);
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let proposed = starting_id(&app);

    let failed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match msgs.recv().await {
                Some(msg @ AppMsg::SpawnFailed { .. }) => return msg,
                Some(_) => continue,
                None => panic!("channel closed"),
            }
        }
    })
    .await
    .expect("the launch gives up");
    assert!(matches!(
        failed,
        AppMsg::SpawnFailed {
            timed_out: true,
            stopped: false,
            ..
        }
    ));
    app.apply_msg(failed);
    assert!(app.launching.is_empty());
    let row = app
        .all_agents
        .iter()
        .find(|a| a.session_id == proposed)
        .expect("its row waits for it");
    assert_eq!(row.display_state(), "may still start");
    assert!(app.toast().is_some_and(|t| t.contains("not answered")));
}

/// An open chat holding a windowed first page, scrolled to its top, with a
/// scroll-up read out.
fn app_paging_up() -> App {
    let mut app = test_app();
    app.set_agents(vec![agent_stream("s1")]);
    app.selected = 1;
    app.open_agent();
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["newer"], 40),
        limit: CONVERSATION_PAGE,
    });
    app.resyncing.clear();
    app.chat_follow = false;
    app.chat_scroll = 0;
    app.chat_total = 20;
    press(&mut app, 'k');
    assert_eq!(
        app.older_loading,
        Some(("s1".to_string(), CONVERSATION_PAGE * 2))
    );
    app
}

/// Lines appended while the wider read was out are counted: the view's
/// distance from the bottom is taken when the read lands.
#[tokio::test]
async fn a_scroll_up_read_anchors_on_the_transcript_as_it_is_when_it_lands() {
    let mut app = app_paging_up();
    app.chat_scroll = 2;
    app.chat_total = 26; // six lines streamed in meanwhile
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["older", "newer"], 1),
        limit: CONVERSATION_PAGE * 2,
    });
    assert_eq!(app.chat_restore, Some(24));
}

/// A read with the old limit that was already out does not end the scroll-up
/// read, and once the wider snapshot is held a narrower one is not adopted.
#[tokio::test]
async fn a_narrower_read_neither_ends_paging_nor_replaces_a_wider_window() {
    let mut app = app_paging_up();
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["newer", "newest"], 40),
        limit: CONVERSATION_PAGE,
    });
    assert!(
        app.older_loading.is_some(),
        "the page-sized read is not the one asked for"
    );
    assert!(app.chat_restore.is_none());

    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["older", "newer", "newest"], 1),
        limit: CONVERSATION_PAGE * 2,
    });
    assert!(app.older_loading.is_none());
    assert!(!app.chat_has_older());
    let held = app.commits();

    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["newest"], 42),
        limit: CONVERSATION_PAGE,
    });
    assert_eq!(app.commits(), held, "the narrower snapshot is dropped");
    assert!(
        !app.chat_has_older(),
        "the wider window is still the one held"
    );
}

/// A scroll-up read that fails says so, frees the read slot and leaves the
/// session's limit where it was.
#[tokio::test]
async fn a_failed_scroll_up_read_is_reported_and_changes_no_limit() {
    let mut app = app_paging_up();
    app.apply_msg(AppMsg::TranscriptFailed {
        session_id: "s1".into(),
        limit: CONVERSATION_PAGE * 2,
        error: "connection refused".into(),
    });
    assert!(app.older_loading.is_none());
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE);
    assert!(app
        .toast()
        .is_some_and(|t| t.contains("connection refused")));
    // The slot is free: the next scroll-up asks again at once.
    press(&mut app, 'k');
    assert!(app.older_loading.is_some());
}

/// Paging stops doubling at its cap.
#[tokio::test]
async fn paging_up_is_capped() {
    let mut app = app_paging_up();
    app.older_loading = None;
    app.resyncing.clear();
    app.conv_limits
        .insert("s1".into(), crate::app::CONVERSATION_LIMIT_MAX);
    press(&mut app, 'k');
    assert!(app.older_loading.is_none(), "nothing wider is asked for");
    assert_eq!(app.conv_limit("s1"), crate::app::CONVERSATION_LIMIT_MAX);
}

/// A terminal launch still being answered can neither be attached to nor
/// typed into from the palette: its keystrokes would go to an id the daemon
/// may not know. Once confirmed, attach works.
#[tokio::test]
async fn a_launch_in_flight_cannot_be_attached_to_or_inserted_into() {
    let mut app = test_app();
    let (cm, mut rx) = recording_claudemon().await;
    app.claudemon = cm;
    app.transport = crate::config::Transport::Pty;
    app.spawn_agent_in(
        "/w".into(),
        crate::profiles::Profile::default_profile(),
        false,
        None,
        None,
    );
    let proposed = starting_id(&app);
    assert_eq!(app.chat_mode, ChatMode::Terminal, "a terminal row");
    assert_eq!(app.open_session_id().as_deref(), Some(proposed.as_str()));

    key(&mut app, crossterm::event::KeyCode::Enter);
    assert!(!app.term_attached(), "attach waits for the launch");
    assert!(app.toast().is_some_and(|t| t.contains("still starting")));
    app.toast = None;
    app.run_palette_action(PaletteAction::Insert("a snippet".into()));
    assert!(app.toast().is_some_and(|t| t.contains("still starting")));
    // Even attached by some other path, no keystroke is sent under it.
    app.term_attached = true;
    key(&mut app, crossterm::event::KeyCode::Char('y'));
    assert!(!app.term_attached);
    let early = requests(&mut rx).await;
    assert!(
        early.iter().all(|l| !l.contains(&proposed)),
        "nothing names the proposed id but the spawn: {early:?}"
    );

    app.apply_msg(AppMsg::Agents(vec![agent_cwd(&proposed, "/w", "input")]));
    app.apply_msg(AppMsg::Spawned {
        proposed: proposed.clone(),
        session_id: proposed.as_str().into(),
        first_message: None,
    });
    key(&mut app, crossterm::event::KeyCode::Enter);
    assert!(app.term_attached(), "attached once the launch is confirmed");
}

/// A scroll-up read that lands after another chat took the scroll-up slot
/// still raises its session's limit, so later reads of it are adopted (a
/// narrower one would be dropped, and the chat would freeze at the next
/// delta gap).
#[tokio::test]
async fn a_wider_read_landing_after_another_chat_paged_raises_its_limit() {
    let mut app = app_paging_up();
    app.set_agents(vec![agent_stream("s1"), agent_stream("s2")]);
    app.focus_agent("s2".into());
    app.apply_msg(AppMsg::Transcript {
        session_id: "s2".into(),
        snapshot: window(&["b"], 40),
        limit: CONVERSATION_PAGE,
    });
    app.chat_follow = false;
    app.chat_scroll = 0;
    press(&mut app, 'k');
    assert_eq!(
        app.older_loading,
        Some(("s2".to_string(), CONVERSATION_PAGE * 2))
    );

    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["older", "newer"], 1),
        limit: CONVERSATION_PAGE * 2,
    });
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE * 2);
    // A later read of s1, at its limit, is adopted and frees its slot.
    let held = app.folds.get("s1").map(|f| f.commits());
    assert!(app.begin_resync("s1"));
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["older", "newer", "newest"], 1),
        limit: app.conv_limit("s1"),
    });
    assert!(!app.resyncing.contains_key("s1"));
    assert!(
        app.folds.get("s1").map(|f| f.commits()) > held,
        "the read is adopted"
    );
    // A narrower read that is dropped still frees the slot.
    assert!(app.begin_resync("s1"));
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["newest"], 3),
        limit: CONVERSATION_PAGE,
    });
    assert!(!app.resyncing.contains_key("s1"));
}

/// Limits grow only while a chat is read: closing it, or its log being
/// rebuilt, starts its reads from one page again.
#[tokio::test]
async fn read_limits_reset_when_the_chat_closes_or_its_log_is_rebuilt() {
    let mut app = app_paging_up();
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["older", "newer"], 1),
        limit: CONVERSATION_PAGE * 2,
    });
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE * 2);
    app.close_chat();
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE);
    assert!(!app.read_limits.contains_key("s1"));

    app.selected = 1;
    app.open_agent();
    // A scroll-up read asked after reopening.
    app.wide_reads.insert("s1".into(), CONVERSATION_PAGE * 4);
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["older", "newer"], 1),
        limit: CONVERSATION_PAGE * 4,
    });
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE * 4);
    app.apply_msg(AppMsg::ConvDelta(Box::new(crate::claudemon::ConvDelta {
        session_id: "s1".into(),
        seq: 1,
        reset: true,
        items: vec![serde_json::json!({ "kind": "user_message", "text": "rebuilt" })],
        epoch: Some(9),
        reactions: None,
    })));
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE);
    assert!(!app.read_limits.contains_key("s1"));
}

/// A saved chat picked up again arrives as its end only: the frame says how
/// much was said, and a read says where the chat starts, so scrolling up still
/// reaches the rest.
#[tokio::test]
async fn the_end_of_a_saved_chat_is_read_again_to_page_back_from() {
    let mut app = test_app();
    app.set_agents(vec![agent_stream("s1")]);
    app.selected = 1;
    app.open_agent();
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: live(&["one"], 1, 7),
        limit: CONVERSATION_PAGE,
    });
    app.apply_msg(AppMsg::ConvDelta(Box::new(crate::claudemon::ConvDelta {
        session_id: "s1".into(),
        seq: 900,
        reset: true,
        items: vec![serde_json::json!({ "kind": "user_message", "text": "go on" })],
        epoch: Some(9),
        reactions: None,
    })));
    assert!(app.resyncing.contains_key("s1"), "the chat is read again");
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: Box::new(serde_json::json!({
            "seq": 900, "first_seq": 1, "window_first_seq": 900, "epoch": 9,
            "items": [{ "kind": "user_message", "text": "go on" }],
        })),
        limit: CONVERSATION_PAGE,
    });
    assert!(app.chat_has_older());
}

/// A wide read asked before the chat was closed (or its log rebuilt) that
/// lands afterwards is stale: it neither raises the limits back nor is
/// adopted.
#[tokio::test]
async fn a_wide_read_from_before_a_reset_is_dropped() {
    for rebuilt in [false, true] {
        let mut app = app_paging_up();
        if rebuilt {
            app.apply_msg(AppMsg::ConvDelta(Box::new(crate::claudemon::ConvDelta {
                session_id: "s1".into(),
                seq: 1,
                reset: true,
                items: vec![serde_json::json!({ "kind": "user_message", "text": "rebuilt" })],
                epoch: Some(9),
                reactions: None,
            })));
        } else {
            app.close_chat();
        }
        let held = app.folds.get("s1").map(|f| f.commits());
        app.apply_msg(AppMsg::Transcript {
            session_id: "s1".into(),
            snapshot: window(&["older", "newer"], 1),
            limit: CONVERSATION_PAGE * 2,
        });
        assert_eq!(
            app.conv_limit("s1"),
            CONVERSATION_PAGE,
            "rebuilt: {rebuilt}"
        );
        assert!(!app.read_limits.contains_key("s1"));
        assert_eq!(app.folds.get("s1").map(|f| f.commits()), held);
        assert!(!app.resyncing.contains_key("s1"), "its slot is free");
    }
}

// ── failed launches: kept where the user was, relaunched on request ─────────

fn ctrl(app: &mut App, c: char) {
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char(c),
        crossterm::event::KeyModifiers::CONTROL,
    ));
}

/// The launch in flight (there is one).
fn in_flight(app: &App) -> String {
    assert_eq!(app.launching.len(), 1, "one launch in flight");
    app.launching.iter().next().unwrap().clone()
}

fn refuse(app: &mut App, proposed: &str, timed_out: bool) {
    app.apply_msg(AppMsg::SpawnFailed {
        proposed: proposed.to_string(),
        error: if timed_out {
            "the launch was not answered within 360 s".into()
        } else {
            "no such provider".into()
        },
        timed_out,
        stopped: false,
    });
}

fn a_profile() -> crate::profiles::Profile {
    crate::profiles::Profile::default_profile()
}

/// A launch that fails while the user types into its chat leaves them there,
/// in insert mode, with everything meant for it in the composer: its first
/// message, a message held for it, and what they were typing. The rest of
/// what they type lands there too, never as commands, and Enter keeps it.
#[tokio::test]
async fn a_failed_launch_keeps_its_text_where_the_user_was_typing() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/repo", "input")]);
    app.spawn_managed_agent_in(
        Provider::Codex,
        "/w".into(),
        false,
        Some("the prompt".into()),
    );
    let proposed = starting_id(&app);
    app.insert_mode = true;
    app.input = "held".into();
    key(&mut app, crossterm::event::KeyCode::Enter);
    assert_eq!(
        app.launch_held.get(&proposed).map(String::as_str),
        Some("held")
    );
    app.input = "half a".into();

    refuse(&mut app, &proposed, false);
    assert_eq!(
        app.open_agent_id(),
        Some(proposed.as_str()),
        "still in its chat"
    );
    assert!(app.insert_mode, "still typing");
    assert!(app.spawn_form.is_none(), "nothing opens over it");
    assert_eq!(app.input, "the prompt\n\nheld\n\nhalf a");
    assert!(
        app.pending_echo.is_none(),
        "the held message is back, not echoed"
    );
    assert_eq!(app.chat_mode, ChatMode::Transcript);

    let before = app.all_agents.len();
    for c in " thought: q x S c".chars() {
        press(&mut app, c);
    }
    assert_eq!(app.input, "the prompt\n\nheld\n\nhalf a thought: q x S c");
    assert!(!app.should_quit && app.spawn_form.is_none());
    assert_eq!(app.all_agents.len(), before);
    key(&mut app, crossterm::event::KeyCode::Enter);
    assert_eq!(
        app.input, "the prompt\n\nheld\n\nhalf a thought: q x S c",
        "nothing to send to: Enter keeps it"
    );
    assert!(app.toast().is_some_and(|t| t.contains("launch failed")));
}

/// A chord half typed when a launch fails does not complete afterwards.
#[tokio::test]
async fn a_failed_launch_clears_a_pending_chord() {
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let proposed = starting_id(&app);
    let leader = app.keymap.leader();
    app.pending_keys.push(leader);
    app.count = Some(3);
    refuse(&mut app, &proposed, false);
    assert!(app.pending_keys.is_empty() && app.count.is_none());
}

/// The choice needs a hub, starts off, and outlives a launch that failed.
#[tokio::test]
async fn the_spawn_form_offers_a_worktree_where_there_is_a_hub() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let mut app = test_app();
    app.open_spawn();
    app.handle_key(ctrl_t);
    assert!(!app.spawn_form.as_ref().unwrap().worktree);
    assert!(app.toast().unwrap().contains("hub"));

    let (client, _events) = crate::bus::BusClient::connect("ws://127.0.0.1:9/bus".into(), None);
    app.set_bus(Some(client));
    app.profiles = vec![a_profile()];
    app.open_spawn();
    let cwd = app.spawn_form.as_ref().unwrap().cwd.clone();
    app.handle_key(ctrl_t);
    let form = app.spawn_form.as_ref().unwrap();
    assert!(form.worktree && form.cwd == cwd);
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    let proposed = starting_id(&app);
    app.apply_msg(AppMsg::SpawnFailed {
        proposed: proposed.clone(),
        error: "not a git repository".into(),
        timed_out: false,
        stopped: false,
    });
    app.relaunch(&proposed);
    assert!(app.spawn_form.as_ref().unwrap().worktree);
    app.spawn_form = None;
    app.open_spawn();
    assert!(!app.spawn_form.as_ref().unwrap().worktree);
}

/// An older hub starts the agent without the worktree: stopped again, its
/// row in the roster is not the launch come true, whenever it is listed.
#[tokio::test]
async fn an_agent_stopped_for_want_of_a_worktree_is_not_taken_for_its_launch() {
    for listed_first in [false, true] {
        let mut app = test_app();
        app.spawn_managed_agent_in(Provider::Codex, "/w".into(), true, Some("go".into()));
        let p = starting_id(&app);
        if listed_first {
            app.set_agents(vec![agent_cwd(&p, "/w", "responding")]);
        }
        app.apply_msg(AppMsg::SpawnFailed {
            proposed: p.clone(),
            error: "no worktree".into(),
            timed_out: false,
            stopped: true,
        });
        app.set_agents(vec![agent_cwd(&p, "/w", "stopped")]);
        app.upsert_local(agent_cwd(&p, "/w", "stopped"));
        assert_eq!(app.all_agents.len(), 1);
        assert_eq!(app.all_agents[0].display_state(), "launch failed");
        assert!(app.failed_launch(&p).is_some() && app.input == "go");
        press(&mut app, 'S');
        assert!(app.spawn_form.as_ref().unwrap().worktree);
    }
}

/// Found only later, an agent that works in the folder itself says so.
#[tokio::test]
async fn a_late_agent_without_its_worktree_says_so() {
    for (cwd, said) in [("/w", true), ("/worktrees/w/agent", false)] {
        let mut app = test_app();
        app.spawn_managed_agent_in(Provider::Codex, "/w".into(), true, None);
        let p = starting_id(&app);
        refuse(&mut app, &p, true);
        app.set_agents(vec![agent_cwd(&p, cwd, "input")]);
        assert_eq!(app.toast().unwrap().contains("WITHOUT a worktree"), said);
    }
}

/// Relaunching is `S` on the row: the form opens then, prefilled and holding
/// the text, and replaces the row only when submitted. Dismissing is `X`
/// (twice while it holds text). "New agent" is always a blank form.
#[tokio::test]
async fn relaunch_and_dismiss_are_explicit_and_a_new_agent_is_blank() {
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/repo", "input")]);
    app.spawn_managed_agent_in(
        Provider::Codex,
        "/w".into(),
        false,
        Some("the prompt".into()),
    );
    let proposed = starting_id(&app);
    refuse(&mut app, &proposed, false);
    assert!(!app.insert_mode);
    assert_eq!(app.input, "the prompt");

    press(&mut app, 'c');
    let blank = app.spawn_form.clone().expect("new agent");
    assert!(blank.initial_prompt.is_none() && blank.relaunch_of.is_none());
    key(&mut app, crossterm::event::KeyCode::Esc);

    press(&mut app, 'S');
    let form = app.spawn_form.clone().expect("the relaunch form");
    assert_eq!(form.cwd, "/w");
    assert_eq!(
        app.spawn_provider_choices().get(form.provider_idx),
        Some(&Provider::Codex)
    );
    assert_eq!(form.initial_prompt.as_deref(), Some("the prompt"));
    assert_eq!(form.relaunch_of.as_deref(), Some(proposed.as_str()));
    assert!(form.warning.is_none(), "a refusal started nothing");
    key(&mut app, crossterm::event::KeyCode::Esc);
    assert!(app.failed_launch(&proposed).is_some(), "Esc leaves the row");
    assert_eq!(app.input, "the prompt");

    press(&mut app, 'S');
    key(&mut app, crossterm::event::KeyCode::Enter);
    assert!(app.failed_launch(&proposed).is_none());
    assert!(!app.all_agents.iter().any(|a| a.session_id == proposed));
    assert!(!app.drafts.contains_key(&proposed));
    let again = in_flight(&app);
    assert_eq!(
        app.launches[&again].form.initial_prompt.as_deref(),
        Some("the prompt")
    );

    refuse(&mut app, &again, false);
    press(&mut app, 'X');
    assert!(
        app.failed_launch(&again).is_some(),
        "it holds text: asked first"
    );
    assert!(app.toast().is_some_and(|t| t.contains("X again")));
    press(&mut app, 'X');
    assert!(app.failed_launch(&again).is_none());
    assert!(!app.all_agents.iter().any(|a| a.session_id == again));
    assert!(matches!(app.view, View::List));
    assert!(app.input.is_empty() && !app.drafts.contains_key(&again));

    // With nothing in it, one X.
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let empty = in_flight(&app);
    refuse(&mut app, &empty, false);
    press(&mut app, 'X');
    assert!(app.failed_launch(&empty).is_none());
}

/// A launch's first message is never lost and never sent twice, whatever
/// becomes of the launch. Sent by this client after the launch (Claude's
/// paste, a managed launch to claudemon directly), a launch not answered
/// never had it sent, so it is put in the composer. Riding the launch
/// request over the bus, a launch that may have gone through may have
/// delivered it: it is shown as such and kept out of the composer.
#[tokio::test]
async fn a_launch_prompt_is_never_lost_or_sent_twice() {
    // Claude, refused: back in the composer.
    let mut app = test_app();
    app.spawn_agent_in(
        "/c".into(),
        a_profile(),
        false,
        Some("claude prompt".into()),
        None,
    );
    let p = in_flight(&app);
    refuse(&mut app, &p, false);
    assert_eq!(app.input, "claude prompt");

    // Claude, timed out, then listed under the proposed id: the chat becomes
    // the agent's, its composer holding the prompt, unsent.
    let mut app = test_app();
    app.spawn_agent_in(
        "/c".into(),
        a_profile(),
        false,
        Some("claude prompt".into()),
        None,
    );
    let p = in_flight(&app);
    refuse(&mut app, &p, true);
    assert_eq!(app.input, "claude prompt");
    app.apply_msg(AppMsg::Agents(vec![agent_cwd(&p, "/c", "input")]));
    assert!(app.launches.is_empty());
    assert_eq!(app.open_agent_id(), Some(p.as_str()));
    assert_eq!(app.input, "claude prompt");
    assert!(app.toast().is_some_and(|t| t.contains("not sent")));

    // Timed out and never listed: after a while it reads "not confirmed",
    // the prompt still in its composer.
    let mut app = test_app();
    app.spawn_agent_in(
        "/c".into(),
        a_profile(),
        false,
        Some("claude prompt".into()),
        None,
    );
    let p = in_flight(&app);
    refuse(&mut app, &p, true);
    let failure = app.launches.get_mut(&p).unwrap().failure.as_mut().unwrap();
    failure.at = std::time::Instant::now() - LAUNCH_SETTLE - std::time::Duration::from_secs(1);
    app.apply_msg(AppMsg::Agents(Vec::new()));
    let row = app.all_agents.iter().find(|a| a.session_id == p).unwrap();
    assert_eq!(row.display_state(), "not confirmed");
    assert_eq!(app.input, "claude prompt");

    // Managed, over the bus: the prompt rode the timed-out request. It is
    // not in the composer, but shown. An agent under another id is not it;
    // under its own id it takes the chat, the message still shown there as
    // possibly delivered, and `p` puts it in the composer.
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/m", "input")]);
    app.spawn_managed_agent_in(
        Provider::Codex,
        "/m".into(),
        false,
        Some("rode along".into()),
    );
    let p = in_flight(&app);
    app.launches.get_mut(&p).unwrap().prompt_rides = true;
    refuse(&mut app, &p, true);
    assert_eq!(app.input, "", "not where Enter would send it again");
    assert_eq!(
        app.failed_launch(&p)
            .and_then(|(_, f)| f.prompt_maybe_sent.as_deref()),
        Some("rode along")
    );
    let mut minted = agent_cwd("real", "/m", "input");
    minted.provider = Provider::Codex;
    let mut s0 = agent_cwd("s0", "/m", "input");
    s0.provider = Provider::Codex;
    app.apply_msg(AppMsg::Agents(vec![s0.clone(), minted]));
    assert!(app.failed_launch(&p).is_some(), "not matched by directory");
    let mut late = agent_cwd(&p, "/m", "input");
    late.provider = Provider::Codex;
    app.apply_msg(AppMsg::Agents(vec![s0, late]));
    assert!(app.launches.is_empty());
    assert_eq!(app.open_agent_id(), Some(p.as_str()));
    assert_eq!(app.input, "");
    assert!(app.toast().is_some_and(|t| t.contains("may have arrived")));
    assert_eq!(
        app.unconfirmed_first.get(&p).map(String::as_str),
        Some("rode along")
    );
    app.insert_mode = false;
    app.chat_mode = ChatMode::Transcript;
    press(&mut app, 'p');
    assert_eq!(app.input, "rode along", "p puts it in the composer");
    assert!(app.unconfirmed_first.is_empty());

    // `p` before the launch turns up: it may still have arrived.
    let mut app = test_app();
    app.spawn_managed_agent_in(
        Provider::Codex,
        "/m".into(),
        false,
        Some("rode along".into()),
    );
    let p = in_flight(&app);
    app.launches.get_mut(&p).unwrap().prompt_rides = true;
    refuse(&mut app, &p, true);
    app.insert_mode = false;
    app.chat_mode = ChatMode::Transcript;
    press(&mut app, 'p');
    assert_eq!(app.input, "rode along");
    assert!(app.toast().is_some_and(|t| t.contains("may have arrived")));
    let mut late = agent_cwd(&p, "/m", "input");
    late.provider = Provider::Codex;
    app.apply_msg(AppMsg::Agents(vec![late]));
    assert!(app.launches.is_empty());
    assert!(
        app.toast()
            .is_some_and(|t| t.contains("may have arrived") && !t.contains("not sent")),
        "{:?}",
        app.toast()
    );
    // A refused bus launch delivered nothing: the prompt comes back.
    app.spawn_managed_agent_in(
        Provider::Codex,
        "/m".into(),
        false,
        Some("refused one".into()),
    );
    let p = in_flight(&app);
    app.launches.get_mut(&p).unwrap().prompt_rides = true;
    refuse(&mut app, &p, false);
    assert_eq!(app.input, "refused one");
}

/// A fake claudemon that answers a managed spawn with `real`, and a
/// `/message` only unless `stall_messages`. Records each request as its line
/// and body.
async fn spawning_claudemon(
    stall_messages: bool,
) -> (Claudemon, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 8192];
            let mut got = 0;
            let head_end = loop {
                if let Some(at) = buf[..got].windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
                match stream.read(&mut buf[got..]).await {
                    Ok(0) | Err(_) => break got,
                    Ok(n) => got += n,
                }
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let length: usize = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse().unwrap_or(0))
                })
                .unwrap_or(0);
            while got < head_end + length {
                match stream.read(&mut buf[got..]).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got += n,
                }
            }
            let line = head.lines().next().unwrap_or_default().to_string();
            let body = String::from_utf8_lossy(&buf[head_end..got]).to_string();
            let _ = tx.send(format!("{line} {body}"));
            if stall_messages && line.contains("/message") {
                held.push(stream);
                continue;
            }
            let reply: &[u8] = if line.contains("/spawn") {
                b"HTTP/1.1 200 OK\r\nContent-Length: 21\r\nConnection: close\r\n\r\n{\"session_id\":\"real\"}"
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
            };
            let _ = stream.write_all(reply).await;
        }
    });
    (Claudemon::new(format!("http://{addr}")), rx)
}

/// Managed, to claudemon directly: the first message is not part of the
/// launch, so a slow first message never makes an answered launch look
/// unanswered. The confirmation carries it, for the app to send.
#[tokio::test]
async fn a_direct_managed_launch_is_confirmed_before_its_slow_first_message() {
    let mut app = test_app();
    let (cm, mut rx) = spawning_claudemon(true).await;
    app.claudemon = cm;
    let (tx, mut msgs) = tokio::sync::mpsc::unbounded_channel();
    app.tx = tx;
    app.launch_deadline = std::time::Duration::from_millis(100);
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, Some("first".into()));
    let p = in_flight(&app);
    assert!(!app.launches[&p].prompt_rides, "no bus here");
    let answered = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match msgs.recv().await {
                Some(msg @ (AppMsg::Spawned { .. } | AppMsg::SpawnFailed { .. })) => return msg,
                Some(_) => {}
                None => panic!("channel closed"),
            }
        }
    })
    .await
    .unwrap();
    let AppMsg::Spawned {
        proposed,
        session_id,
        first_message,
    } = answered
    else {
        panic!("the launch was answered: {answered:?}");
    };
    assert_eq!(proposed, p);
    assert_eq!(session_id.as_str(), "real");
    assert_eq!(first_message.as_deref(), Some("first"));
    assert!(requests(&mut rx)
        .await
        .iter()
        .all(|l| !l.contains("/message")));
}

/// The first message a confirmation carries goes before the one held for
/// the launch, in that order.
#[tokio::test]
async fn a_launchs_first_message_is_sent_before_the_one_held_for_it() {
    let mut app = test_app();
    let (cm, mut rx) = spawning_claudemon(false).await;
    app.claudemon = cm;
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let p = in_flight(&app);
    app.launch_held.insert(p.clone(), "second".into());
    app.apply_msg(AppMsg::Spawned {
        proposed: p.clone(),
        session_id: p.as_str().into(),
        first_message: Some("first".into()),
    });
    let sent: Vec<String> = requests(&mut rx)
        .await
        .into_iter()
        .filter(|l| l.contains("/message"))
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        sent[0].contains("\"first\"") && sent[1].contains("\"second\""),
        "{sent:?}"
    );
}

/// A launch that timed out is matched only by its own id: an agent that
/// turns up in its directory under another id is not taken for it. Under its
/// own id it takes the chat, with what was typed there. One that never turns
/// up reads "not confirmed" after a while.
#[tokio::test]
async fn a_timed_out_launch_is_matched_only_by_its_own_id() {
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let p = in_flight(&app);
    app.insert_mode = true;
    app.input = "typed".into();
    refuse(&mut app, &p, true);
    assert!(app.insert_mode);

    // Relaunch says it may start a duplicate.
    app.insert_mode = false;
    press(&mut app, 'S');
    let form = app.spawn_form.take().expect("the relaunch form");
    assert!(form.warning.is_some_and(|w| w.contains("duplicate")));

    let mut elsewhere = agent_cwd("minted", "/w", "input");
    elsewhere.provider = Provider::Codex;
    app.apply_msg(AppMsg::Agents(vec![elsewhere.clone()]));
    assert!(app.failed_launch(&p).is_some(), "another id is not it");
    assert_eq!(app.input, "typed");

    let mut late = agent_cwd(&p, "/w", "input");
    late.provider = Provider::Codex;
    app.apply_msg(AppMsg::Agents(vec![elsewhere.clone(), late]));
    assert!(app.launches.is_empty());
    assert_eq!(app.open_agent_id(), Some(p.as_str()));
    assert_eq!(app.input, "typed", "its composer stayed with it");
    assert_eq!(
        app.managed_providers.get(p.as_str()),
        Some(&Provider::Codex)
    );

    // Never listed under its id: "not confirmed" once it has settled.
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let p = in_flight(&app);
    refuse(&mut app, &p, true);
    app.apply_msg(AppMsg::Agents(vec![elsewhere.clone()]));
    let row = app.all_agents.iter().find(|a| a.session_id == p).unwrap();
    assert_eq!(row.display_state(), "may still start");
    let failure = app.launches.get_mut(&p).unwrap().failure.as_mut().unwrap();
    failure.at = std::time::Instant::now() - LAUNCH_SETTLE - std::time::Duration::from_secs(1);
    app.apply_msg(AppMsg::Agents(vec![elsewhere]));
    let row = app.all_agents.iter().find(|a| a.session_id == p).unwrap();
    assert_eq!(row.display_state(), "not confirmed");
}

/// A relaunch is never sent for a launch that started after all: adoption
/// closes the relaunch form, and a form left open for a launch that is no
/// longer a failed one refuses to submit.
#[tokio::test]
async fn a_relaunch_is_never_sent_for_a_launch_that_started() {
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, Some("hi".into()));
    let p = in_flight(&app);
    refuse(&mut app, &p, true);
    press(&mut app, 'S');
    assert!(app.spawn_form.is_some());
    let mut late = agent_cwd(&p, "/w", "input");
    late.provider = Provider::Codex;
    app.apply_msg(AppMsg::Agents(vec![late]));
    let form = app
        .spawn_form
        .as_ref()
        .expect("left open: keys still land in it");
    assert!(form
        .warning
        .as_deref()
        .is_some_and(|w| w.contains("started after all")));
    assert!(app.toast().is_some_and(|t| t.contains("relaunch form")));
    assert!(app.launching.is_empty() && app.launches.is_empty());
    press(&mut app, 'q');
    assert!(
        !app.should_quit && app.spawn_form.is_some(),
        "typed, not run"
    );
    key(&mut app, crossterm::event::KeyCode::Enter);
    assert!(app.spawn_form.is_none());
    assert!(app.launching.is_empty(), "nothing relaunched");
    assert!(app.toast().is_some_and(|t| t.contains("not sent")));

    // A form whose launch is no longer a failed one does not submit.
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let p = in_flight(&app);
    refuse(&mut app, &p, true);
    press(&mut app, 'S');
    app.launches.remove(&p);
    key(&mut app, crossterm::event::KeyCode::Enter);
    assert!(app.spawn_form.is_none());
    assert!(app.launching.is_empty(), "nothing launched");
    assert!(app.toast().is_some_and(|t| t.contains("not sent")));
}

/// A relaunch that cannot launch leaves the failed launch's row where it
/// was, with its text: the form stays open and says why.
#[tokio::test]
async fn a_relaunch_that_cannot_launch_keeps_the_row() {
    let mut app = test_app();
    app.spawn_agent_in("/c".into(), a_profile(), false, Some("kept".into()), None);
    let p = in_flight(&app);
    refuse(&mut app, &p, false);
    press(&mut app, 'S');
    assert!(app.spawn_form.is_some());
    app.profiles.clear();
    key(&mut app, crossterm::event::KeyCode::Enter);
    assert!(app
        .toast()
        .is_some_and(|t| t.contains("no profile selected")));
    assert!(app.spawn_form.is_some(), "the form stays open");
    assert!(app.failed_launch(&p).is_some(), "the row stays");
    assert_eq!(app.input, "kept");
}

/// A launch the hub renamed never overwrites text the real id already
/// holds: what was typed for the launch is appended to it.
#[tokio::test]
async fn a_renamed_launch_appends_its_text_to_the_real_ids() {
    // Its chat open: the real id's draft comes first in the composer.
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let p = in_flight(&app);
    assert_eq!(app.composer_for.as_deref(), Some(p.as_str()));
    app.input = "mine".into();
    app.drafts.insert("real".into(), "there".into());
    app.apply_msg(AppMsg::Spawned {
        proposed: p.clone(),
        session_id: "real".into(),
        first_message: None,
    });
    assert_eq!(app.composer_for.as_deref(), Some("real"));
    assert_eq!(app.input, "there\n\nmine");
    assert!(!app.drafts.contains_key("real"));

    // Its chat not open: the drafts are joined.
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let p = in_flight(&app);
    app.input = "mine".into();
    app.close_chat();
    assert_eq!(app.drafts.get(&p).map(String::as_str), Some("mine"));
    app.drafts.insert("real".into(), "there".into());
    app.apply_msg(AppMsg::Spawned {
        proposed: p.clone(),
        session_id: "real".into(),
        first_message: None,
    });
    assert_eq!(
        app.drafts.get("real").map(String::as_str),
        Some("there\n\nmine")
    );
}

/// A first message that may have gone with a launch is text the launch
/// holds: dismissing it asks twice even with an empty composer.
#[tokio::test]
async fn dismissing_a_launch_whose_first_message_may_have_gone_asks_twice() {
    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/m".into(), false, Some("rode".into()));
    let p = in_flight(&app);
    app.launches.get_mut(&p).unwrap().prompt_rides = true;
    refuse(&mut app, &p, true);
    assert_eq!(app.input, "");
    press(&mut app, 'X');
    assert!(app.failed_launch(&p).is_some(), "asked first");
    assert!(app.toast().is_some_and(|t| t.contains("X again")));
    press(&mut app, 'X');
    assert!(app.failed_launch(&p).is_none());
}

/// In the list, X dismisses a failed launch's row, and stops nothing.
#[tokio::test]
async fn x_in_the_list_dismisses_a_failed_launch_and_stops_nothing() {
    let mut app = test_app();
    let (cm, mut rx) = recording_claudemon().await;
    app.claudemon = cm;
    app.set_agents(vec![agent_cwd("live", "/repo", "input")]);
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let p = in_flight(&app);
    refuse(&mut app, &p, false);
    app.view = View::List;
    let at = app.agents.iter().position(|a| a.session_id == p).unwrap();
    app.selected = at + 1;
    press(&mut app, 'X');
    assert!(app.failed_launch(&p).is_none(), "dismissed from the list");

    let at = app
        .agents
        .iter()
        .position(|a| a.session_id == "live")
        .unwrap();
    app.selected = at + 1;
    press(&mut app, 'X');
    assert!(requests(&mut rx)
        .await
        .iter()
        .all(|l| !l.contains("signal")));
}

/// `:q` asks like `q` does, and a second `:q` in a row is the second press.
#[tokio::test]
async fn a_repeated_colon_q_confirms_the_quit() {
    let colon_q = |app: &mut App| {
        press(app, ':');
        press(app, 'q');
        key(app, crossterm::event::KeyCode::Enter);
    };
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/repo", "input")]);
    app.drafts.insert("s0".into(), "unsent".into());
    colon_q(&mut app);
    assert!(!app.should_quit);
    assert!(app.toast().is_some_and(|t| t.contains("1 unsent draft")));
    colon_q(&mut app);
    assert!(app.should_quit);

    // Anything in between disarms it.
    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/repo", "input")]);
    app.drafts.insert("s0".into(), "unsent".into());
    colon_q(&mut app);
    press(&mut app, 'j');
    colon_q(&mut app);
    assert!(!app.should_quit);
    // As does a cancelled command line.
    press(&mut app, ':');
    key(&mut app, crossterm::event::KeyCode::Esc);
    colon_q(&mut app);
    assert!(!app.should_quit);
}

/// In the composer a Ctrl/Alt chord is never typed: one bound globally
/// runs (Ctrl-C quits), any other does nothing.
#[tokio::test]
async fn ctrl_chords_in_the_composer_are_bindings_not_text() {
    use crossterm::event::{KeyCode, KeyModifiers};
    let mut app = test_app();
    app.set_agents(vec![
        agent_cwd("s0", "/repo", "input"),
        agent_cwd("s1", "/other", "input"),
    ]);
    // s1 then s0: jumping back, or to the alternate chat, would go to s1.
    app.focus_agent("s1".into());
    app.focus_agent("s0".into());
    app.insert_mode = true;
    press(&mut app, 'a');
    ctrl(&mut app, 'x');
    assert_eq!(app.input, "a", "an unbound chord is ignored");
    assert!(!app.should_quit);
    // AltGr (Ctrl+Alt on Windows consoles) is text, shifted or not.
    for (c, mods) in [
        ('@', KeyModifiers::CONTROL | KeyModifiers::ALT),
        (
            '|',
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT,
        ),
    ] {
        app.handle_key(crossterm::event::KeyEvent::new(KeyCode::Char(c), mods));
    }
    assert_eq!(app.input, "a@|");
    // A chord that would move to another chat does nothing here.
    ctrl(&mut app, 'o');
    ctrl(&mut app, '6');
    assert_eq!(app.open_agent_id(), Some("s0"));
    assert!(app.insert_mode);
    app.input = "a".into();
    ctrl(&mut app, 'c');
    assert_eq!(app.input, "a", "not typed");
    assert!(
        app.toast().is_some_and(|t| t.contains("unsent")),
        "it asked to quit"
    );
    ctrl(&mut app, 'c');
    assert!(app.should_quit);
}

/// Quitting with failed launches or unsent text asks first; with nothing
/// to lose it quits at once.
#[tokio::test]
async fn quitting_with_unsent_text_or_failed_launches_asks_first() {
    let mut app = test_app();
    press(&mut app, 'q');
    assert!(app.should_quit, "nothing to lose");

    let mut app = test_app();
    app.set_agents(vec![agent_cwd("s0", "/repo", "input")]);
    app.drafts.insert("s0".into(), "unsent".into());
    press(&mut app, 'q');
    assert!(!app.should_quit);
    assert!(app.toast().is_some_and(|t| t.contains("1 unsent draft")));
    press(&mut app, 'j');
    press(&mut app, 'q');
    assert!(!app.should_quit, "another key in between disarms it");
    press(&mut app, 'q');
    assert!(app.should_quit);

    let mut app = test_app();
    app.spawn_managed_agent_in(Provider::Codex, "/w".into(), false, None);
    let p = in_flight(&app);
    refuse(&mut app, &p, false);
    ctrl(&mut app, 'c');
    assert!(!app.should_quit);
    assert!(app.toast().is_some_and(|t| t.contains("1 failed launch")));
    ctrl(&mut app, 'c');
    assert!(app.should_quit);
}

/// A draft is kept while its session is merely hidden (stopped, with "show
/// all" turned off), and goes when the session is gone from the roster.
#[tokio::test]
async fn drafts_go_only_with_their_session() {
    let mut app = test_app();
    app.show_all_sessions = true;
    app.set_agents(vec![agent_cwd("old", "/repo", "stopped")]);
    assert_eq!(app.all_agents.len(), 1);
    app.drafts.insert("old".into(), "typed".into());
    app.toggle_stopped();
    app.set_agents(vec![agent_cwd("old", "/repo", "stopped")]);
    assert!(app.all_agents.is_empty(), "hidden");
    assert!(app.drafts.contains_key("old"), "but its draft is kept");
    app.set_agents(Vec::new());
    assert!(!app.drafts.contains_key("old"));
}

/// Only the read a scroll-up asked for is taken as that read: one of any
/// other width is stale. And a reset frees the read slot, so scrolling up
/// right after it asks again.
#[tokio::test]
async fn only_the_asked_wide_read_is_adopted_and_a_reset_frees_the_slot() {
    let mut app = app_paging_up();
    let held = app.folds.get("s1").map(|f| f.commits());
    app.apply_msg(AppMsg::Transcript {
        session_id: "s1".into(),
        snapshot: window(&["older", "newer"], 1),
        limit: CONVERSATION_PAGE * 4,
    });
    assert_eq!(app.folds.get("s1").map(|f| f.commits()), held);
    assert_eq!(app.conv_limit("s1"), CONVERSATION_PAGE);

    let mut app = app_paging_up();
    assert!(app.resyncing.contains_key("s1"));
    app.apply_msg(AppMsg::ConvDelta(Box::new(crate::claudemon::ConvDelta {
        session_id: "s1".into(),
        seq: 1,
        reset: true,
        items: vec![serde_json::json!({ "kind": "user_message", "text": "rebuilt" })],
        epoch: Some(9),
        reactions: None,
    })));
    assert!(!app.resyncing.contains_key("s1"));
}

/// Every daemon event and bus snapshot only says that the list changed: a
/// burst of them is one or two reads, not one each. A reader who asks for a
/// refresh gets it at once.
#[tokio::test]
async fn a_burst_of_change_events_does_not_read_the_list_for_each() {
    let mut app = test_app();
    let (cm, mut rx) = recording_claudemon().await;
    app.claudemon = cm;
    let (tx, _msgs) = tokio::sync::mpsc::unbounded_channel();
    app.tx = tx;
    app.on_connected();
    for _ in 0..50 {
        app.on_changed();
        app.apply_bus_event(crate::bus::BusEvent {
            topic: "sessions.snapshot".into(),
            data: serde_json::json!({ "sessionId": "s1" }),
            hub: None,
        });
        tokio::task::yield_now().await;
    }
    let reads = |lines: Vec<String>| {
        lines
            .iter()
            .filter(|l| l.starts_with("GET /sessions "))
            .count()
    };
    let read = reads(requests(&mut rx).await);
    assert!((1..=2).contains(&read), "{read} reads");

    // Well inside the gap after that read.
    app.refresh();
    assert_eq!(reads(requests(&mut rx).await), 1);
}

// ── a hub in front: everything comes from it ────────────────────────────────

/// A hub that answers `method` with `answer(method, params)`, hands on every
/// frame it is sent, and sends the events it is given.
#[allow(clippy::type_complexity)]
async fn scripted_hub(
    answer: impl Fn(&str, &serde_json::Value) -> serde_json::Value + Send + 'static,
) -> (
    crate::bus::BusClient,
    tokio::sync::mpsc::UnboundedReceiver<crate::bus::BusEvent>,
    tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
    tokio::sync::mpsc::UnboundedSender<serde_json::Value>,
) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (frames_tx, frames) = tokio::sync::mpsc::unbounded_channel();
    let (events_tx, mut events) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();
        loop {
            let reply = tokio::select! {
                Some(event) = events.recv() => serde_json::json!({"op": "event", "event": event}),
                frame = read.next() => {
                    let Some(Ok(Message::Text(text))) = frame else { return };
                    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                    let _ = frames_tx.send(v.clone());
                    if v["op"] != "call" {
                        continue;
                    }
                    let result = answer(v["method"].as_str().unwrap(), &v["params"]);
                    serde_json::json!({"op": "result", "id": v["id"], "result": result})
                }
            };
            let _ = write.send(Message::Text(reply.to_string())).await;
        }
    });
    let (client, delivered) = crate::bus::BusClient::connect(format!("ws://{addr}/bus"), None);
    (client, delivered, frames, events_tx)
}

#[tokio::test]
async fn with_a_hub_the_list_chats_and_names_are_the_hubs() {
    let (bus, mut delivered, mut frames, events) = scripted_hub(|method, params| match method {
        "sessions.snapshots" => serde_json::json!([
            {"session_id": "kid", "sessionId": "kid", "sparse": true, "cwd": "/w/app",
             "mode": "approval", "transport": "stream", "parentSessionId": "boss",
             "pending": {"kind": "approval", "tool": "Bash", "raw": {"tool_input": {}}}},
            {"session_id": "other", "sessionId": "other", "sparse": true, "cwd": "/w/app",
             "mode": "input", "transport": "pty", "label": "Docs",
             "usage": {"model": "opus", "contextTokens": 5, "costUSD": 1.0},
             "requested_selection": {"model": "opus", "context_window": 1000000},
             "requestedSelection": {"model": "opus", "contextWindow": 1000000}},
            {"session_id": "boss", "sessionId": "boss", "sparse": true, "cwd": "/w/app",
             "mode": "responding", "transport": "stream", "label": "Release",
             "status_line": {"cost_usd": 2.5}},
            {"sessionId": "far", "hub": "studio", "mode": "input"},
        ]),
        "sessions.conversation" => {
            assert_eq!(params["sessionId"], "boss");
            serde_json::json!({"seq": 1, "epoch": 7, "first_seq": 1, "window_first_seq": 1,
                "items": [{"kind": "user_message", "text": "ship it"}]})
        }
        _ => serde_json::json!({"ok": true}),
    })
    .await;
    let (tx, mut msgs) = tokio::sync::mpsc::unbounded_channel();
    let (ptx, _prx) = tokio::sync::mpsc::unbounded_channel();
    isolate_config();
    // Nothing listens there: with a hub the engine's own address is not used.
    let engine = Claudemon::new("http://127.0.0.1:1".into());
    let mut app = App::new(engine, Vec::new(), Vec::new(), Config::default(), tx, ptx);
    app.set_bus(Some(bus));
    assert!(!app.connected);

    // Run the app on what arrives until `done`.
    macro_rules! until {
        ($done:expr) => {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                #[allow(clippy::redundant_closure_call)]
                while !$done(&app) {
                    tokio::select! {
                        Some(msg) = msgs.recv() => app.apply_msg(msg),
                        Some(ev) = delivered.recv() => app.apply_bus_event(ev),
                    }
                }
            })
            .await
            .unwrap()
        };
    }
    until!(|app: &App| app.agents.len() == 3);
    assert!(app.connected);
    let shown: Vec<(String, usize)> = app
        .agents
        .iter()
        .map(|a| (app.agent_name(a), a.depth))
        .collect();
    assert_eq!(
        shown,
        [
            ("Docs".to_string(), 0),
            ("Release".to_string(), 0),
            ("/w/app".to_string(), 1)
        ]
    );
    let by = |app: &App, id: &str| {
        let found = app.all_agents.iter().find(|a| a.session_id == id);
        found.cloned().unwrap()
    };
    assert!(by(&app, "kid").needs_you() && by(&app, "kid").approval().is_some());
    assert!(!by(&app, "other").needs_you(), "its turn is over");
    assert!(!by(&app, "other").is_stream(), "its terminal can be opened");
    assert_eq!(app.status_lines["boss"].cost_usd, Some(2.5));

    // A row that changed comes whole; the list is not read for it.
    while frames.try_recv().is_ok() {}
    events
        .send(serde_json::json!({"type": "sessions.snapshot", "data":
            {"session_id": "kid", "sessionId": "kid", "sparse": true, "cwd": "/w/app",
             "mode": "input", "transport": "stream", "label": "Tests"}}))
        .unwrap();
    until!(|app: &App| app.agents.iter().any(|a| app.agent_name(a) == "Tests"));
    assert_eq!(by(&app, "kid").depth, 1, "still under its parent");
    let read = |v: &serde_json::Value| v["method"] == "sessions.snapshots";
    assert!(!std::iter::from_fn(|| frames.try_recv().ok()).any(|v| read(&v)));

    // Its conversation is followed on the hub.
    app.focus_agent("boss".into());
    until!(|app: &App| app.turns().len() == 1);
    let asked: Vec<_> = std::iter::from_fn(|| frames.try_recv().ok()).collect();
    let followed = asked
        .iter()
        .any(|v| v["op"] == "subscribe" && v["topics"][0] == "sessions.conversation.boss");
    assert!(followed);
    let say = |data: serde_json::Value| {
        events
            .send(serde_json::json!({"type": "sessions.conversation.boss", "data": data}))
            .unwrap();
    };
    say(serde_json::json!({"session_id": "boss", "ready": true, "seq": 1, "epoch": 7}));
    say(
        serde_json::json!({"session_id": "boss", "seq": 2, "epoch": 7, "items":
        [{"kind": "assistant_text", "text": "Shipped."}]}),
    );
    until!(|app: &App| app.pending_text() == Some("Shipped.") || app.turns().len() == 2);
    let read = |v: &serde_json::Value| v["method"] == "sessions.conversation";
    assert!(
        !std::iter::from_fn(|| frames.try_recv().ok()).any(|v| read(&v)),
        "what was read stands where the hub starts"
    );
    // One that may lack something is read again.
    say(serde_json::json!({"session_id": "boss", "ready": true}));
    until!(|app: &App| app.pending_text().is_none() && app.turns().len() == 1);

    // A shell tab stays, though the hub does not list its session.
    app.apply_msg(AppMsg::ShellSpawned {
        agent_id: "boss".into(),
        session_id: "sh".into(),
    });
    app.fold_fleet();
    assert_eq!(app.open_shell_tab(), Some("sh1"));
    assert!(app.terms.contains_key("sh"));
    app.close_tab();

    // A rename goes to the hub, for that agent alone.
    app.open_rename();
    assert_eq!(app.rename.as_ref().unwrap().input, "Release");
    app.rename.as_mut().unwrap().input = "Release 2".into();
    app.submit_rename();
    until!(|app: &App| app.toast() == Some("Renamed"));
    let renamed = std::iter::from_fn(|| frames.try_recv().ok())
        .find(|v| v["method"] == "sessions.rename")
        .unwrap();
    assert_eq!(
        renamed["params"],
        serde_json::json!({"sessionId": "boss", "name": "Release 2"})
    );
    assert!(!app.names.contains_key("/w/app"), "not for the directory");
}

#[tokio::test]
async fn an_unreachable_hub_says_why_and_nothing_else_is_shown() {
    let (bus, mut delivered) = crate::bus::BusClient::connect("ws://127.0.0.1:1/bus".into(), None);
    let mut app = test_app();
    app.set_bus(Some(bus));
    let event = delivered.recv().await.unwrap();
    assert_eq!(event.topic, crate::bus::TOPIC_BUS_DISCONNECTED);
    app.apply_bus_event(event);
    assert!(!app.connected);
    assert!(app.toast().unwrap().starts_with("cannot reach the hub:"));
}

/// The hub lists history apart, and its shell tabs not at all.
#[test]
fn past_sessions_are_read_from_recent_rows() {
    let row = serde_json::json!({"sessionId": "old", "provider": "claude", "cwd": "/w",
        "mode": "stopped", "transport": "stream", "name": "Last week", "title": ""});
    let past = crate::federation::past_agent(&row).unwrap();
    assert!(past.is_stopped() && past.is_stream() && !past.transport_assumed);
    assert_eq!(past.label.as_deref(), Some("Last week"));
    let shell = serde_json::json!({"sessionId": "sh", "mode": "unknown", "transport": "pty"});
    assert!(crate::federation::past_agent(&shell).is_none());
}

/// Whoever the agent is, and with no look at its provider's files.
#[tokio::test]
async fn the_runs_overlay_shows_the_subagents_the_engine_knows() {
    let mut app = test_app();
    let row = serde_json::json!({"session_id": "s", "mode": "responding", "provider": "codex",
    "subagents": [
        {"id": "a", "type": "Explore", "status": "complete", "startedAt": 1},
        {"id": "b", "type": "worker", "status": "running", "startedAt": 2,
         "description": "Trace the boot flow", "lastToolName": "Read"},
    ]});
    app.all_agents = vec![serde_json::from_value(row).unwrap()];
    app.runs_open = Some("s".into());
    let (_, runs, subagents) = app.open_runs_view().unwrap();
    assert!(runs.is_empty());
    let shown: Vec<_> = subagents
        .iter()
        .map(|(state, sub)| (*state, sub.agent_type.as_str(), sub.last_tool_name.as_str()))
        .collect();
    use crate::runs::RunState;
    assert_eq!(
        shown,
        [
            (RunState::Running, "worker", "Read"),
            (RunState::Done, "Explore", "")
        ]
    );
}
