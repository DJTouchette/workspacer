//! The Hosts page and the launch host picker (`docs/host-work-queue.md`):
//! cards for this hub and its peers, cancel of queued work, the limits
//! editor, and a launch that goes through `queue.submit` instead of
//! starting an agent here.
use super::*;
use serde_json::json;
use wks_native::requests::ContextRequest;
use wks_native::requests::TopologyRequest;
use wks_native::requests::WorkspaceRequest;
use wks_native::topology::requests::HostAction;

fn resources(host: &str, open: bool) -> serde_json::Value {
    json!({"host": host, "sampledAt": 1,
        "cpu": {"model": "Test CPU", "cores": 8, "usagePct": 23.5, "usageAvgPct": 20.0,
            "pressureAvg10": 3.1},
        "memory": {"totalMb": 31800, "availableMb": if open { 12288 } else { 700 }, "pressureAvg10": null},
        "io": {"pressureAvg10": 0.4},
        "disk": {"freeMb": 80000, "totalMb": 500000},
        "system": {"os": "Linux", "arch": "x86_64", "uptimeSec": 86400},
        "sessions": {"live": 5, "working": 2},
        "queue": {"agentsRunning": 1, "shellSlots": 2, "shellRunning": 0,
            "queued": 1, "gate": {"open": open,
                "reasons": if open { json!([]) } else { json!(["available memory 700 MB < 1024 MB"]) }}}})
}

fn targets() -> serde_json::Value {
    json!({"targets": [
        {"host": "local", "local": true, "connected": true, "dispatch": true,
         "resources": resources("studio", true), "cwds": [], "eligible": true, "reasons": []},
        {"host": "gpu-box", "connected": true, "dispatch": true, "resources": resources("gpu-box", false),
         "cwds": ["/srv/api", "/srv/models"], "eligible": true, "reasons": []},
        {"host": "laptop", "connected": false, "dispatch": true, "resources": null,
         "cwds": [], "eligible": false, "reasons": ["not connected"]}
    ], "best": "local"})
}

fn snapshot() -> serde_json::Value {
    json!({
        "resources": resources("studio", true),
        "list": {"host": "studio", "items": [
            {"id": "q_run", "kind": "spawn", "state": "running", "label": "Profile",
             "spawn": {"provider": "claude", "cwd": "/work/hub"}, "sessionId": "s-1",
             "enqueuedAt": 1, "startedAt": 2},
            {"id": "q_wait", "kind": "spawn", "state": "queued", "label": "Nightly", "priority": 2,
             "spawn": {"provider": "claude", "cwd": "/work/api"}, "enqueuedAt": 3,
             "waitReason": "the last agent is still being measured"}
        ], "peers": [
            {"peer": "gpu-box", "ok": true, "items": [
                {"id": "q_peer", "kind": "spawn", "state": "queued", "label": "Eval",
                 "spawn": {"provider": "claude", "cwd": "/srv/models"}, "enqueuedAt": 4}]}
        ]},
        "targets": targets(),
        "config": {"maxShell": 2, "maxCpuUsage": 90, "maxCpuPressure": 60,
            "maxMemoryPressure": 25, "minAvailableMemoryMb": 1024, "minFreeDiskMb": 2048}
    })
}

#[gpui::test]
fn hosts_page_lists_each_host_and_cancels_queued_work(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.run_until_parked();
    click(&mut visual, "nav-menu");
    click(&mut visual, "nav-hosts");
    let sent = effects(&mut commands);
    assert!(sent.iter().any(|c| matches!(c, Command::WatchHosts(true))));
    assert!(
        sent.iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Topology(TopologyRequest::Hosts))
        )),
        "opening the page reads the hosts"
    );
    // Tall enough for every card without scrolling.
    visual.simulate_resize(size(px(1000.), px(1800.)));
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::Hosts),
        1,
        snapshot(),
    );
    for selector in [
        "host-card-0",
        "host-card-1",
        "host-card-2",
        "queue-row-0-0",
        "queue-row-0-1",
        "queue-row-1-0",
        "host-facts-0",
        "hosts-fleet",
        "hosts-best",
        "host-machine-0",
        "host-cpu-0",
        "host-memory-0",
        "host-disk-0",
        "host-agents-0",
        "host-pressure-0",
        "host-holding-1",
        "host-memory-flag-1",
        "host-dispatch-1",
    ] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    // This machine accepts work; the offline laptop is one short line, with
    // no stats that could pass for current ones.
    for selector in [
        "host-holding-0",
        "host-memory-flag-0",
        "host-cpu-2",
        "host-facts-2",
        "host-dispatch-2",
    ] {
        assert!(visual.debug_bounds(selector).is_none(), "{selector}");
    }
    let height = |visual: &mut VisualTestContext, card: &'static str| {
        visual.debug_bounds(card).unwrap().size.height
    };
    assert!(height(&mut visual, "host-card-2") * 2. < height(&mut visual, "host-card-1"));
    // Side by side on a wide page.
    let top = |visual: &mut VisualTestContext, tile: &'static str| {
        visual.debug_bounds(tile).unwrap().origin.y
    };
    assert_eq!(
        top(&mut visual, "host-cpu-0"),
        top(&mut visual, "host-disk-0")
    );
    // Running work has no Cancel; queued work does, on its own host.
    assert!(visual.debug_bounds("queue-cancel-0-0").is_none());
    click(&mut visual, "queue-cancel-1-0");
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Topology(TopologyRequest::HostAction(HostAction::Cancel { id, host })))
            if id == "q_peer" && host == "gpu-box"
    )));
    click(&mut visual, "queue-cancel-0-1");
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Topology(TopologyRequest::HostAction(HostAction::Cancel { id, host })))
            if id == "q_wait" && host == "local"
    )));

    // The limits editor sends only what changed and shows a refusal inline.
    click(&mut visual, "host-limits");
    assert!(visual.debug_bounds("host-limits-editor").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras.limit_inputs[0].update(cx, |input, cx| input.set_value("75", window, cx));
        })
    });
    click(&mut visual, "host-limits-save");
    let patch = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Topology(TopologyRequest::HostAction(
                HostAction::SetConfig(patch),
            ))) => Some(patch),
            _ => None,
        })
        .expect("save sends queue.setConfig");
    assert_eq!(patch, json!({"maxCpuUsage": 75}));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.topology.host_action = (wks_native::requests::RequestState {
                request: TopologyRequest::HostAction(HostAction::SetConfig(patch.clone())).into(),
                number: 9,
                loading: false,
                error: Some("queue.setConfig requires the server owner".into()),
                value: Arc::new(serde_json::Value::Null),
            })
            .into();
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("host-limits-error").is_some());
    assert!(visual.debug_bounds("host-limits-editor").is_some());
}

/// A hub from before the machine stats: what it does not send reads as
/// unknown, and what it does still shows.
#[gpui::test]
fn an_older_hubs_card_shows_what_it_knows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1200.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Hosts, window, cx);
        })
    });
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::Hosts),
        1,
        json!({"resources": {"host": "old", "sampledAt": 1, "cpu": {"usagePct": 12},
                "queue": {"agentSlots": 4, "agentsRunning": 1}},
            "list": {"host": "old", "items": [], "peers": []},
            "targets": {"targets": [], "best": null},
            "config": {"maxAgents": 4, "maxShell": 2}}),
    );
    for selector in [
        "host-cpu-0",
        "host-memory-0",
        "host-disk-0",
        "host-agents-0",
    ] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    for selector in [
        "host-machine-0",
        "host-pressure-0",
        "host-holding-0",
        "hosts-fleet",
    ] {
        assert!(visual.debug_bounds(selector).is_none(), "{selector}");
    }
    workspace.read_with(&visual, |this, _| {
        let card = &wks_native::topology::hosts::cards(
            &this.host_snapshot().unwrap(),
            &this.view.topology.hosts_live,
        )[0];
        let r = card.resources.as_ref().unwrap();
        assert_eq!(r.agents_line(), "— agents");
        assert_eq!(r.memory_pct(), None);
        assert_eq!(r.state_label(), "State unknown");
    });
}

#[gpui::test]
fn an_older_hub_says_the_queue_is_not_supported(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Hosts, window, cx);
        })
    });
    let missing = |m: &str| json!({"error": format!("no provider for {m}")});
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::Hosts),
        1,
        json!({"resources": missing("hosts.resources"), "list": missing("queue.list"),
            "targets": missing("queue.targets"), "config": missing("queue.config")}),
    );
    assert!(visual.debug_bounds("hosts-unsupported").is_some());
    assert!(visual.debug_bounds("host-card-0").is_none());
}

#[gpui::test]
fn a_launch_on_a_peer_submits_to_its_queue_and_opens_hosts(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1100.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/work/alpha".into();
            this.update_view(Arc::new(view), window, cx);
            this.show_new_session(window, cx);
        })
    });
    visual.run_until_parked();
    // No queue.targets answer (an older hub): no picker.
    assert!(visual.debug_bounds("launch-hosts").is_none());
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::QueueTargets {
            provider: None,
            cwd: None,
        }),
        1,
        targets(),
    );
    assert!(visual.debug_bounds("launch-hosts").is_some());
    // The laptop is offline: listed, disabled, with its reason.
    assert!(visual.debug_bounds("launch-host-reason-0").is_some());
    click(&mut visual, "launch-host-2");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.launch_host,
            wks_native::topology::hosts::HostChoice::Local
        )
    });

    click(&mut visual, "launch-host-1");
    // A peer's folders replace the local project picker.
    assert!(visual.debug_bounds("launch-peer-folders").is_some());
    click(&mut visual, "launch-host-cwd-1");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.prompt
                .update(cx, |input, cx| input.set_value("Run the evals", window, cx));
        })
    });
    // Its own worktree is remembered for that folder on that machine. Where
    // it starts is decided there, so nothing is asked here.
    click(&mut visual, "launch-worktree");
    visual.run_until_parked();
    assert!(visual.debug_bounds("launch-worktree-base").is_none());
    workspace.read_with(&visual, |this, _| {
        assert!(this.worktree_requested());
        assert!(
            this.settings
                .isolated_worktree(&this.project_scope, "gpu-box:/srv/models")
        );
    });
    effects(&mut commands);
    click(&mut visual, "launch-start");
    let sent = effects(&mut commands);
    assert!(
        !sent.iter().any(|c| matches!(c, Command::Create(_))),
        "a peer launch never spawns here"
    );
    let params = sent
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Topology(TopologyRequest::QueueSubmit(params))) => {
                Some(params)
            }
            _ => None,
        })
        .expect("a peer launch submits to the queue");
    assert_eq!(params["host"], "gpu-box");
    assert_eq!(params["kind"], "spawn");
    assert_eq!(params["spawn"]["cwd"], "/srv/models");
    assert_eq!(params["spawn"]["worktree"], true);
    assert_eq!(params["spawn"]["prompt"], "Run the evals");
    assert_eq!(params["spawn"]["provider"], "claude");

    // Where it landed is confirmed on the Hosts page.
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::QueueSubmit(params)),
        2,
        json!({"host": "gpu-box", "item": {"id": "q_new", "state": "queued", "kind": "spawn"}}),
    );
    workspace.read_with(&visual, |this, _| {
        assert!(!this.new_session);
        assert_eq!(this.screen, Screen::Hosts);
        assert_eq!(this.extras.notice, "Queued on gpu-box as q_new.");
    });
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Topology(TopologyRequest::Hosts))
    )));
}

#[gpui::test]
fn this_machine_still_spawns_directly_unless_queued(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1100.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/work/alpha".into();
            this.update_view(Arc::new(view), window, cx);
            this.show_new_session(window, cx);
        })
    });
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::QueueTargets {
            provider: None,
            cwd: None,
        }),
        1,
        targets(),
    );
    effects(&mut commands);
    click(&mut visual, "launch-start");
    let sent = effects(&mut commands);
    assert!(
        sent.iter()
            .any(|c| matches!(c, Command::Create(r) if r.cwd == "/work/alpha"))
    );
    assert!(!sent.iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Topology(TopologyRequest::QueueSubmit(_)))
    )));

    // "Queue if busy" sends the same launch through this hub's queue.
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1100.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/work/alpha".into();
            this.update_view(Arc::new(view), window, cx);
            this.show_new_session(window, cx);
            this.prompt
                .update(cx, |input, cx| input.set_value("Tidy up", window, cx));
        })
    });
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::QueueTargets {
            provider: None,
            cwd: None,
        }),
        1,
        targets(),
    );
    click(&mut visual, "launch-queue");
    effects(&mut commands);
    click(&mut visual, "launch-start");
    let sent = effects(&mut commands);
    assert!(!sent.iter().any(|c| matches!(c, Command::Create(_))));
    assert!(sent.iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Topology(TopologyRequest::QueueSubmit(p)))
            if p["host"] == "local" && p["spawn"]["cwd"] == "/work/alpha"
    )));
}

fn link_matrix() -> serde_json::Value {
    json!({
        "matrix": {"projects": [
            {"path": "/work/app", "name": "app", "remote": "github.com/dj/app", "peers": [
                {"peer": "gpu-box", "connected": true,
                 "resolved": {"path": "/srv/app", "via": "remote"}, "suggestions": [],
                 "choices": [{"path": "/srv/app", "name": "app", "remote": "github.com/dj/app"}]},
                {"peer": "mac", "connected": true, "resolved": null,
                 "suggestions": [{"path": "/Users/dj/app", "why": "name"}],
                 "choices": [{"path": "/Users/dj/app", "name": "app", "remote": null},
                             {"path": "/Users/dj/other", "name": "other",
                              "remote": "github.com/dj/other"}]},
                {"peer": "laptop", "connected": false, "resolved": null, "suggestions": [],
                 "choices": []}
            ]},
            {"path": "/work/web", "name": "web", "remote": null, "peers": [
                {"peer": "gpu-box", "connected": true,
                 "resolved": {"path": "/srv/web", "via": "link"}, "suggestions": [],
                 "choices": ["/srv/web"]},
                {"peer": "mac", "connected": true, "resolved": null, "suggestions": [],
                 "choices": [{"path": "/Users/dj/app", "name": "app", "remote": null}]}
            ]}
        ]},
        "links": {"links": [{"localPath": "/work/web", "peer": "gpu-box", "peerPath": "/srv/web"}]}
    })
}

#[gpui::test]
fn hosts_projects_link_matrix_accepts_chooses_and_unlinks(cx: &mut TestAppContext) {
    use wks_native::workspace::requests::LinkAction;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
        })
    });
    visual.run_until_parked();
    click(&mut visual, "nav-menu");
    click(&mut visual, "nav-hosts");
    assert!(
        effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::ProjectLinks))
        )),
        "opening Hosts reads the project links"
    );
    visual.simulate_resize(size(px(1200.), px(3200.)));
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::Hosts),
        1,
        snapshot(),
    );
    // Still loading: the section says so under the host cards.
    assert!(visual.debug_bounds("projects-section").is_some());
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::ProjectLinks),
        2,
        link_matrix(),
    );
    for selector in [
        "project-row-0",
        "project-row-1",
        "link-matched-0-0",
        "link-suggestion-0-1-0",
        "link-missing-0-2",
        "link-linked-1-0",
        "link-missing-1-1",
    ] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    // Only a saved link can be unlinked; an offline peer offers no choices.
    assert!(visual.debug_bounds("link-unlink-0-0").is_none());
    assert!(visual.debug_bounds("link-choose-0-2").is_none());

    click(&mut visual, "link-accept-0-1-0");
    let set = |local: &str, peer: &str, path: &str| LinkAction::Set {
        local_path: local.into(),
        peer: peer.into(),
        peer_path: path.into(),
    };
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Request(ContextRequest::Workspace(WorkspaceRequest::LinkAction(a)))
                if *a == set("/work/app", "mac", "/Users/dj/app"))),
        "Accept saves the suggestion with projectLinks.set"
    );

    click(&mut visual, "link-unlink-1-0");
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::LinkAction(LinkAction::Remove { local_path, peer })))
            if local_path == "/work/web" && peer == "gpu-box"
    )));

    // Choose… lists the peer's folders; picking one links it.
    click(&mut visual, "link-choose-0-1");
    assert!(visual.debug_bounds("link-choices-0-1").is_some());
    click(&mut visual, "link-choice-0-1-1");
    assert!(effects(&mut commands).iter().any(
        |c| matches!(c, Command::Request(ContextRequest::Workspace(WorkspaceRequest::LinkAction(a)))
            if *a == set("/work/app", "mac", "/Users/dj/other"))
    ));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.link_choose, None,
            "picking a folder closes the list"
        )
    });
    // (The test platform never forgets an element's debug bounds, so what
    // disappears is checked through state.)

    // The owner's refusal shows in that cell only.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: WorkspaceRequest::LinkAction(set("/work/app", "mac", "/Users/dj/app"))
                    .into(),
                number: 9,
                loading: false,
                error: Some("projectLinks.set requires the server owner".into()),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("link-error-0-1").is_some());
    assert!(visual.debug_bounds("link-error-0-0").is_none());

    // An older hub: the section says so instead of failing.
    let missing = |m: &str| json!({"error": format!("no provider for {m}")});
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::ProjectLinks),
        10,
        json!({"matrix": missing("projectLinks.matrix"), "links": missing("projectLinks.list")}),
    );
    assert!(visual.debug_bounds("projects-unsupported").is_some());
}

/// `queue.targets` asked for `/work/alpha`: the GPU box has it linked as
/// `/srv/models` (or, in `suggest`, only suggests `/srv/api`).
fn resolved_targets(suggest: bool) -> serde_json::Value {
    let mut value = targets();
    let gpu = &mut value["targets"][1];
    gpu["cwds"] = json!([
        {"path": "/srv/api", "name": "alpha", "remote": null},
        {"path": "/srv/models", "name": "models", "remote": "github.com/dj/alpha"}
    ]);
    if suggest {
        gpu["resolvedCwd"] = json!(null);
        gpu["resolvedVia"] = json!(null);
        gpu["suggestions"] = json!([{"path": "/srv/api", "why": "name"}]);
    } else {
        gpu["resolvedCwd"] = json!("/srv/models");
        gpu["resolvedVia"] = json!("link");
        gpu["suggestions"] = json!([]);
    }
    value
}

#[gpui::test]
fn a_peer_launch_preselects_the_linked_folder_and_links_a_suggestion(cx: &mut TestAppContext) {
    use wks_native::workspace::requests::LinkAction;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(1200.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = "/work/alpha".into();
            this.update_view(Arc::new(view), window, cx);
            this.show_new_session(window, cx);
        })
    });
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::QueueTargets {
            provider: None,
            cwd: None,
        }),
        1,
        targets(),
    );
    effects(&mut commands);
    // Choosing a peer asks where the local project is there.
    click(&mut visual, "launch-host-1");
    let asked = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(
                r @ ContextRequest::Topology(TopologyRequest::QueueTargets { .. }),
            ) => Some(r),
            _ => None,
        })
        .expect("a peer choice re-reads the targets for the local project");
    assert!(
        matches!(&asked, ContextRequest::Topology(TopologyRequest::QueueTargets { cwd: Some(cwd), .. }) if cwd == "/work/alpha")
    );

    request_state(
        &workspace,
        &mut visual,
        asked.clone(),
        2,
        resolved_targets(false),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.launch_host_cwd, "/srv/models");
    });
    assert!(visual.debug_bounds("launch-host-cwd-match-1").is_some());
    assert!(visual.debug_bounds("launch-host-cwd-match-0").is_none());
    assert!(visual.debug_bounds("launch-host-match").is_some());

    // Unresolved, with a suggestion: "Link & use" saves the link, then uses it.
    request_state(
        &workspace,
        &mut visual,
        asked.clone(),
        3,
        resolved_targets(true),
    );
    assert!(visual.debug_bounds("launch-link-suggestion-0").is_some());
    click(&mut visual, "launch-link-use-0");
    let link = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::LinkAction(a))) => Some(a),
            _ => None,
        })
        .expect("Link & use saves the link");
    assert_eq!(
        link,
        LinkAction::Set {
            local_path: "/work/alpha".into(),
            peer: "gpu-box".into(),
            peer_path: "/srv/api".into(),
        }
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::LinkAction(link)),
        5,
        json!({"links": [{"localPath": "/work/alpha", "peer": "gpu-box", "peerPath": "/srv/api"}]}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.launch_host_cwd, "/srv/api");
        assert!(this.extras.link_use.is_none());
    });
    assert!(
        effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Topology(TopologyRequest::QueueTargets { cwd: Some(cwd), .. })) if cwd == "/work/alpha"
        )),
        "the targets are re-read so the peer reports the link"
    );

    // Best fit sends the local folder; the receipt names the host and the
    // translated folder there.
    click(&mut visual, "launch-host-3");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.prompt
                .update(cx, |input, cx| input.set_value("Profile it", window, cx));
        })
    });
    effects(&mut commands);
    click(&mut visual, "launch-start");
    let params = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Topology(TopologyRequest::QueueSubmit(params))) => {
                Some(params)
            }
            _ => None,
        })
        .expect("Best fit submits to the queue");
    assert_eq!(params["host"], "any");
    assert_eq!(params["spawn"]["cwd"], "/work/alpha");
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Topology(TopologyRequest::QueueSubmit(params)),
        6,
        json!({"host": "gpu-box", "item": {"id": "q_best", "state": "queued", "kind": "spawn",
            "spawn": {"provider": "claude", "cwd": "/srv/api"},
            "source": {"kind": "remote", "originCwd": "/work/alpha"}}}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Best fit chose gpu-box: queued as q_best in /srv/api."
        );
    });
}

/// The picker's figures decide where work goes: opening the form reads the
/// hosts again, it keeps reading while open, and a failed read leaves the
/// chosen host alone rather than turning the launch into a local one.
#[gpui::test]
fn the_new_agent_form_reads_the_hosts_when_it_opens_and_while_it_stays_open(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let targets_request = || {
        ContextRequest::Topology(TopologyRequest::QueueTargets {
            provider: None,
            cwd: None,
        })
    };
    let asked = |commands: &mut _| {
        effects(commands)
            .into_iter()
            .filter(|c| {
                matches!(
                    c,
                    Command::Request(ContextRequest::Topology(
                        TopologyRequest::QueueTargets { .. }
                    ))
                )
            })
            .count()
    };
    request_state(&workspace, &mut visual, targets_request(), 1, targets());
    effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            Arc::make_mut(&mut this.view).shell.connected = true;
            this.show_new_session(window, cx);
        })
    });
    visual.run_until_parked();
    assert_eq!(asked(&mut commands), 1, "read on opening");
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(11));
    visual.run_until_parked();
    assert_eq!(asked(&mut commands), 1, "and again while open");

    click(&mut visual, "launch-host-1");
    workspace.update(&mut visual, |this, _| {
        let view = Arc::make_mut(&mut this.view);
        view.topology.targets.error = Some("timed out".into());
        view.topology.targets.value = None;
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.launch_peer().as_deref(), Some("gpu-box"));
    });

    workspace.update(&mut visual, |this, _| this.new_session = false);
    effects(&mut commands);
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(30));
    visual.run_until_parked();
    assert_eq!(asked(&mut commands), 0, "a closed form asks nothing");
}
