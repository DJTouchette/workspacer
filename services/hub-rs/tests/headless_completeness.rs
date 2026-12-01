//! Shipping literal client calls must resolve in the actual owned headless hub.
use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
use serde_json::json;
use std::{collections::BTreeSet, time::Duration};
use workspacer_hub::{Options, backend::Backend, client::Client, services::namespaces};

#[tokio::test]
async fn every_shipped_client_literal_has_a_registered_headless_provider() {
    let _engine = ENGINE.lock().await;
    let brief_methods = declared_brief_methods();
    let calls = regex::Regex::new(
        r"(?s)(?:\bclient\s*\.\s*call|\bbusCall|\bcall)(?:<.*?>)?\(\s*'([a-z][\w.]*\.[\w.]+)'",
    )
    .unwrap();
    let clients: Vec<_> = [
        (
            "web",
            include_str!("../../../apps/desktop/src/renderer/src/backend/webBackend.ts"),
            71,
        ),
        ("mobile", include_str!("../assets/web/mobile.html"), 19),
        ("remote", include_str!("../assets/web/remote.html"), 8),
    ]
    .into_iter()
    .map(|(client, source, minimum)| {
        let names: BTreeSet<_> = calls
            .captures_iter(source)
            .map(|hit| hit[1].to_owned())
            .collect();
        assert!(
            names.len() >= minimum,
            "{client} parser or shipping surface lost its reviewed floor: {} < {minimum}",
            names.len()
        );
        (client, names)
    })
    .collect();
    let root = tempfile::tempdir().unwrap();
    let owner = full_backend(&root).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let (health, provided) = loop {
        let health = owner.handle().health().await.unwrap();
        let provided: BTreeSet<_> = health["methodNames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect();
        // Node/provider actors register asynchronously after the bus is ready.
        if (clients.iter().all(|(_, names)| names.is_subset(&provided))
            && brief_methods.is_subset(&provided))
            || tokio::time::Instant::now() >= deadline
        {
            break (health, provided);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let client = Client::connect(&owner.handle()).await.unwrap();
    let listed = client.call("nodes.list", json!({})).await;
    let wake = client
        .call("nodes.wake", json!({"id":"unconfigured"}))
        .await;
    let sleep = client
        .call("nodes.sleep", json!({"id":"unconfigured"}))
        .await;
    client.close();
    owner.shutdown().await.unwrap();
    assert_eq!(listed.unwrap(), json!([]));
    for result in [wake, sleep] {
        assert!(result.unwrap_err().to_string().contains("unknown node"));
    }
    assert_eq!(health["launchReady"], true);
    assert!(
        provided.len() >= 100,
        "headless registration unexpectedly sparse"
    );
    assert!(!provided.contains("fixture.unprovided"));
    let missing_briefs: Vec<_> = brief_methods.difference(&provided).collect();
    assert!(
        missing_briefs.is_empty(),
        "agent-facing brief methods lack providers: {missing_briefs:?}"
    );
    // The deprecated Electron renderer (`web`) still names methods deleted
    // with their dropped features and the old names of methods renamed on
    // the bus; those are recorded, not re-registered.
    let dropped = dropped_methods();
    for (client, names) in clients {
        let missing: Vec<_> = names
            .difference(&provided)
            .filter(|name| client != "web" || !dropped.contains(*name))
            .collect();
        assert!(
            missing.is_empty(),
            "{client} calls unprovided capabilities: {missing:?}"
        );
    }
}

/// The full standalone composition: the inputs cli/serve.rs sets, not extra
/// method registrations invented by a fixture. Every service installs.
async fn full_backend(root: &tempfile::TempDir) -> Backend {
    let config = root.path().join("config");
    let mut options = Options::default();
    options.home_dir = Some(root.path().join("home"));
    options.config_dir = Some(config.clone());
    options.data_dir = Some(config.clone());
    options.jobs_file = Some(config.join("jobs.json"));
    options.scoped_tokens = Some(config.join("tokens.json"));
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "headless-inventory-fixture".into();
    Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.path().join("daemon.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap()
}

/// One claudemon runtime per process: the full compositions take turns.
static ENGINE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Vocabulary methods no Rust owner registers in the standalone composition.
/// `fleet.selectDispatchModel` exists only with a workers-only pairing
/// (`Paired::install`). The other two were answered by the Electron main
/// process; their MCP tools (`summarize_agent_status`, `list_dispatches`) now
/// report the method unavailable. Shrink this list, never grow it.
const UNOWNED: &[&str] = &[
    "agents.summarizeStatus",
    "fleet.dispatches",
    "fleet.selectDispatchModel",
];

/// The production registration is the Published Language: building it
/// proves no method has two owners (`Options::handler` panics on a duplicate,
/// naming both sites), and the vocabulary and the handlers must agree.
#[tokio::test]
async fn production_registration_matches_the_vocabulary() {
    let _engine = ENGINE.lock().await;
    let root = tempfile::tempdir().unwrap();
    let owner = full_backend(&root).await;
    let handlers = owner.handle().registered_handlers().await.unwrap();
    let health = owner.handle().health().await.unwrap();
    owner.shutdown().await.unwrap();
    assert!(handlers.len() >= 150, "registration unexpectedly sparse");
    let provided: BTreeSet<String> = health["methodNames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap().to_owned())
        .collect();
    let vocabulary: BTreeSet<String> =
        serde_json::from_str::<serde_json::Value>(include_str!("../assets/hub-vocabulary.json"))
            .unwrap()["methods"]
            .as_array()
            .unwrap()
            .iter()
            .map(|method| method.as_str().unwrap().to_owned())
            .collect();
    let unhandled: Vec<_> = vocabulary
        .iter()
        .filter(|method| !provided.contains(*method) && !UNOWNED.contains(&method.as_str()))
        .collect();
    assert!(
        unhandled.is_empty(),
        "vocabulary methods without a handler: {unhandled:?}"
    );
    let stale: Vec<_> = UNOWNED
        .iter()
        .filter(|method| provided.contains(**method) || !vocabulary.contains(**method))
        .collect();
    assert!(
        stale.is_empty(),
        "UNOWNED entries now owned or gone: {stale:?}"
    );
    // Plugin methods arrive as socket providers, not host handlers; internal
    // methods are hub-to-itself plumbing outside the Published Language.
    let unlisted: Vec<_> = handlers
        .iter()
        .filter(|(method, _)| !method.starts_with("internal.") && !vocabulary.contains(*method))
        .map(|(method, site)| format!("{method} (registered at {site})"))
        .collect();
    assert!(
        unlisted.is_empty(),
        "handlers missing from assets/hub-vocabulary.json: {unlisted:?}"
    );
}

/// Every handler of the production composition was registered by the
/// context that owns its namespace (`services::namespaces::OWNERS`), or is a
/// listed exception (`EXCEPTIONS`, which only shrinks).
#[tokio::test]
async fn every_registered_method_belongs_to_the_context_that_installed_it() {
    let _engine = ENGINE.lock().await;
    let root = tempfile::tempdir().unwrap();
    let owner = full_backend(&root).await;
    let contexts = owner.handle().registered_contexts().await.unwrap();
    let handlers = owner.handle().registered_handlers().await.unwrap();
    owner.shutdown().await.unwrap();
    assert_eq!(
        contexts.keys().collect::<Vec<_>>(),
        handlers.keys().collect::<Vec<_>>(),
        "every handler has a recorded context"
    );
    let problems = namespaces::registration_violations(&contexts);
    assert!(
        problems.is_empty(),
        "namespace ownership broken:\n{}",
        problems.join("\n")
    );
}

/// The methods `droppedMethods` deletes and the old names `renamedMethods`
/// replaces (contracts/backend-capabilities.json).
fn dropped_methods() -> BTreeSet<String> {
    let contract: serde_json::Value =
        serde_json::from_str(include_str!("../../../contracts/backend-capabilities.json")).unwrap();
    ["droppedMethods", "renamedMethods"]
        .into_iter()
        .flat_map(|key| contract[key].as_object().unwrap().keys().cloned())
        .collect()
}

fn declared_brief_methods() -> BTreeSet<String> {
    let binding =
        regex::Regex::new(r#""(brief_[a-zA-Z_]+)"\s*=>\s*"(briefs\.[a-zA-Z.]+)""#).unwrap();
    let bindings: std::collections::BTreeMap<_, _> = binding
        .captures_iter(include_str!("../src/mcp.rs"))
        .map(|capture| (capture[1].to_owned(), capture[2].to_owned()))
        .collect();
    assert!(
        bindings.len() >= 3,
        "brief binding parser lost its reviewed floor"
    );
    let tools: serde_json::Value =
        serde_json::from_str(include_str!("../assets/mcp-effective-tools.json")).unwrap();
    let exposed: Vec<_> = tools["operator"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .filter(|name| name.starts_with("brief_"))
        .collect();
    assert!(exposed.len() >= 3);
    for name in exposed {
        assert!(
            bindings.contains_key(name),
            "exposed {name} has no parsed brief binding"
        );
    }
    let vocabulary: serde_json::Value =
        serde_json::from_str(include_str!("../assets/hub-vocabulary.json")).unwrap();
    bindings
        .into_values()
        .chain(
            vocabulary["methods"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|method| method.as_str())
                .filter(|method| method.starts_with("brief."))
                .map(str::to_owned),
        )
        .collect()
}

#[test]
fn headless_port_keeps_explicit_scope_standing_and_shared_client_wire_markers() {
    use workspacer_hub::auth::Scope;
    let standing: std::collections::BTreeMap<_, _> = [
        ("fleet.reportProgress", true),
        ("sessions.recent", true),
        ("sessions.reparent", false),
        ("sessions.close", false),
        ("sessions.orphans", false),
        ("fleet.notifyWhen", false),
        ("briefs.append", false),
        ("briefs.archive", false),
        ("briefs.check", false),
        ("terminals.open", false),
        ("fs.readImage", false),
        ("sessions.setPermissionMode", false),
        ("sessions.setModel", false),
        ("sessions.setEffort", false),
        ("launch.handoffBrief", false),
    ]
    .into();
    for method in declared_brief_methods() {
        assert_eq!(
            standing.get(method.as_str()),
            Some(&false),
            "undeclared brief scope standing: {method}"
        );
    }
    for scope in [Scope::View, Scope::Triage] {
        let allowed = scope.methods();
        assert!(allowed.len() >= 10);
        assert!(!allowed.iter().any(|method| method == "*"));
        for (method, scoped) in &standing {
            if !scoped || scope == Scope::View {
                assert_eq!(
                    allowed.iter().any(|allowed| allowed == method),
                    *scoped,
                    "{} {method}",
                    scope.name()
                );
            }
        }
    }
    let mobile = include_str!("../assets/web/mobile.html");
    for marker in [
        "[fleet] Worker escalated — blocked and did not complete:",
        "FLEET_ESCALATION_RE",
        "entry.escalation = escalation[2]",
        "FLEET · WORKER ESCALATED",
    ] {
        assert!(
            mobile.contains(marker),
            "mobile lost escalation marker {marker}"
        );
    }
    let progress = include_str!("../../../apps/desktop/src/main/services/progressReports.ts");
    for declaration in [
        "export const NOTE_MAX = 500",
        "export const MIN_INTERVAL_MS = 60_000",
        "export const MAX_REPORTS = 20",
    ] {
        assert!(
            progress.contains(declaration),
            "progress bounds drifted: {declaration}"
        );
    }
}

#[test]
fn orphan_candidates_exclude_dead_children_and_keep_adoption_guidance() {
    use workspacer_hub::services::sessions::agent_ops::orphans;
    let rows = [
        json!({"sessionId":"live-parent","status":"active","isWakeTarget":true}),
        json!({"sessionId":"live-child","status":"active","parentSessionId":"live-parent"}),
        json!({"sessionId":"dead-parent","status":"ended","isWakeTarget":true,"label":"predecessor","cwd":"/project"}),
        json!({"sessionId":"orphan-2","status":"active","parentSessionId":"dead-parent"}),
        json!({"sessionId":"orphan-1","status":"active","parentSessionId":"dead-parent"}),
        json!({"sessionId":"dead-child","status":"ended","parentSessionId":"dead-parent"}),
        json!({"sessionId":"dead-solo","status":"ended","isWakeTarget":true}),
    ];
    let result = orphans(&rows);
    assert_eq!(result["candidates"].as_array().unwrap().len(), 1);
    let candidate = &result["candidates"][0];
    assert_eq!(candidate["sessionId"], "dead-parent");
    assert_eq!(candidate["label"], "predecessor");
    assert_eq!(candidate["confirmedManager"], true);
    assert_eq!(candidate["children"], json!(["orphan-1", "orphan-2"]));
    assert!(
        result["note"]
            .as_str()
            .unwrap()
            .contains("do not guess between two candidates")
    );
    let empty = orphans(&rows[..2]);
    assert_eq!(empty["candidates"], json!([]));
    assert!(
        empty["note"]
            .as_str()
            .unwrap()
            .contains("Nothing is orphaned")
    );
}
