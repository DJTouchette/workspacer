#![cfg(feature = "rust-hub")]
//! The Hosts view's reads and the owner's writes against a real, isolated
//! Rust hub (`docs/host-work-queue.md`): resources, queue, targets and
//! limits read together, a limits change, and a refused cancel.
use std::{sync::Arc, time::Duration};
use wks_native::requests::{ContextRequest, Policy};
use wks_native::{
    controller::{Command, Controller, View},
    embedded::{EmbeddedBackend, Mode, RustOptions},
    requests::TopologyRequest,
    requests::WorkspaceRequest,
    topology::hosts::{self, Snapshot, Support},
    topology::requests::HostAction,
    workspace::requests::LinkAction,
};

/// Send `request` and return the first view in which it has settled; its
/// answer is in the request's slot (typed, or keyed in `requests`).
async fn run(controller: &Controller, request: impl Into<ContextRequest>) -> Arc<View> {
    let request = request.into();
    let key = request.key();
    let mut views = controller.views.clone();
    let before = views.borrow().status(key).map_or(0, |s| s.number);
    controller.command(Command::Request(request)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let view: Arc<View> = views.borrow_and_update().clone();
            if view
                .status(key)
                .is_some_and(|s| !s.loading && s.number > before)
            {
                return view;
            }
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{key} never completed"))
}

#[tokio::test]
async fn hosts_view_reads_and_owner_writes_round_trip_through_the_hub() {
    let root = std::env::temp_dir().join(format!(
        "wks-native-hosts-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);

    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !views.borrow_and_update().shell.connected {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();

    // The work queue takes its first sample only after the hub is ready and
    // its own client has connected; on Windows the first sysinfo refresh is
    // slow enough that an immediate read can still carry `sampledAt: 0`.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let (snapshot, resources) = loop {
        let read = run(&controller, TopologyRequest::Hosts).await;
        assert_eq!(read.topology.hosts.error, None);
        let snapshot: Snapshot = read.topology.hosts.value.as_deref().cloned().unwrap();
        assert_eq!(snapshot.support(), Support::Supported, "{snapshot:?}");
        let resources = snapshot.resources.clone().expect("hosts.resources");
        if resources.sampled_at.is_some() {
            break (snapshot, resources);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never sampled: {snapshot:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert!(resources.cores.is_some_and(|n| n > 0), "{resources:?}");
    assert!(!resources.arch.is_empty(), "{resources:?}");
    // The graphs come with the snapshot and end at its own sample.
    let last = resources.history.last().expect("history");
    assert_eq!(Some(last.at), resources.sampled_at);
    assert!(snapshot.peers.is_empty(), "no peers configured");
    let list = snapshot.list.clone().expect("queue.list");
    assert!(list.local.items.is_empty());
    // Placement across peers: this hub is always one of the targets.
    let targets = snapshot.targets.as_ref().expect("queue.targets");
    assert!(targets.targets.iter().any(|t| t.local), "{snapshot:?}");
    let limits = snapshot.limits.clone().expect("queue.config");
    assert_eq!(limits.get("maxCpuUsage"), Some(90.));
    let cards = hosts::cards(&snapshot, &hosts::Live::default());
    assert_eq!(cards[0].host, "local");

    // The launch picker's own read, with a provider.
    let picker = run(
        &controller,
        TopologyRequest::QueueTargets {
            provider: Some("claude".into()),
            cwd: None,
        },
    )
    .await;
    assert_eq!(picker.topology.targets.error, None);
    assert!(picker.topology.targets.value.is_some());

    // The picker asks with the local project too.
    let project = root.join("home").to_string_lossy().into_owned();
    let resolved = run(
        &controller,
        TopologyRequest::QueueTargets {
            provider: Some("claude".into()),
            cwd: Some(project.clone()),
        },
    )
    .await;
    assert_eq!(resolved.topology.targets.error, None);
    assert!(resolved.topology.targets.value.is_some());

    // Saved project links and the matrix the Projects section draws.
    let read = run(&controller, WorkspaceRequest::ProjectLinks).await;
    assert_eq!(read.workspace.links.error, None);
    let links = read.workspace.links.value.as_deref().cloned().unwrap();
    assert!(!links.unsupported(), "{links:?}");
    {
        let matrix = links.matrix.clone().expect("projectLinks.matrix");
        assert!(matrix.peers().is_empty(), "no peers configured: {links:?}");
        assert_eq!(links.links.clone().expect("projectLinks.list"), vec![]);
        // The owner links a project to a peer that is not even configured
        // (it may be offline), then removes it.
        let set = run(
            &controller,
            WorkspaceRequest::LinkAction(LinkAction::Set {
                local_path: project.clone(),
                peer: "mac".into(),
                peer_path: "/Users/dev/app".into(),
            }),
        )
        .await;
        let set = &set.workspace.link_action;
        assert_eq!(set.error, None);
        let saved = &set.ready().unwrap().0;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].peer_path, "/Users/dev/app");
        let reread = run(&controller, WorkspaceRequest::ProjectLinks).await;
        let reread = reread.workspace.links.value.as_deref().cloned().unwrap();
        assert_eq!(reread.saved().len(), 1, "{reread:?}");
        let removed = run(
            &controller,
            WorkspaceRequest::LinkAction(LinkAction::Remove {
                local_path: project.clone(),
                peer: "mac".into(),
            }),
        )
        .await;
        let removed = &removed.workspace.link_action;
        assert_eq!(removed.error, None);
        assert!(removed.ready().unwrap().0.is_empty());
    }

    // The owner (this embedded connection) changes a limit; the answer is
    // a fresh snapshot showing it.
    let patch = hosts::config_patch(&limits, &[("maxCpuUsage", "75".into())])
        .unwrap()
        .unwrap();
    let saved = run(
        &controller,
        TopologyRequest::HostAction(HostAction::SetConfig(patch)),
    )
    .await;
    assert_eq!(saved.topology.host_action.error, None);
    let saved = saved
        .topology
        .host_action
        .value
        .as_deref()
        .cloned()
        .unwrap();
    assert_eq!(saved.limits.unwrap().get("maxCpuUsage"), Some(75.));
    // There is no agent limit to set.
    let refused = run(
        &controller,
        TopologyRequest::HostAction(HostAction::SetConfig(serde_json::json!({"maxAgents": 4}))),
    )
    .await;
    assert!(refused.topology.host_action.error.is_some());

    // A cancel of nothing is refused with the hub's reason.
    let refused = run(
        &controller,
        TopologyRequest::HostAction(HostAction::Cancel {
            id: "q_missing".into(),
            host: "local".into(),
        }),
    )
    .await;
    assert!(
        refused.topology.host_action.error.is_some(),
        "{:?}",
        refused.topology.host_action.value
    );
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
