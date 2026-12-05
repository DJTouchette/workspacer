//! Automatic limit-aware routing of local spawns (`routing.autoSelect`).
use super::*;
use workspacer_hub::{Hub, Options, Status};

/// Provider launchers are fixture files (ready) or absent paths (not ready),
/// so readiness never depends on this machine's PATH.
fn fixture(policy: Option<String>, ready: &[&str], config: Value) -> Fixture {
    let fixture = Fixture::with_routing_policy(policy);
    let bin = fixture.dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let mut binaries = json!({});
    for provider in [
        "claude",
        "codex",
        "copilot",
        "opencode",
        "antigravity",
        "pi",
    ] {
        let path = bin.join(provider);
        if ready.contains(&provider) {
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
        }
        binaries[provider] = json!(path);
    }
    fixture
        .config
        .save(json!({"agents":{"binaries":binaries}}), true)
        .unwrap();
    fixture.config.save(config, true).unwrap();
    fixture
}
fn cross() -> Value {
    json!({"routing":{"crossProvider":true}})
}
async fn spawn(fixture: &Fixture, mut params: Value) -> (Value, Plan) {
    params["cwd"] = json!(fixture.project);
    let receipt = fixture.coordinator.spawn_sanitized(params).await.unwrap();
    let plan = fixture.fake.plans.lock().unwrap().last().unwrap().clone();
    (receipt, plan)
}
/// The model identity launched (Claude's legacy spelling carries the window).
fn model(plan: &Plan) -> String {
    plan.request["model_identity"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}
fn rows(fixture: &Fixture, kind: &str) -> Vec<Value> {
    std::fs::read_to_string(fixture.dir.path().join("config/routing-decisions.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["kind"] == kind)
        .collect()
}

#[tokio::test]
async fn an_unpinned_role_spawn_is_routed_logged_and_reported() {
    let fixture = fixture(None, &["claude", "codex"], cross());
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer"})).await;
    // The mixed profile's frontier row: Codex first.
    assert_eq!(plan.provider, "codex");
    assert_eq!(model(&plan), "gpt-5.6-sol");
    assert_eq!(plan.request["effort"], "high");
    let auto = &receipt["routing"]["auto"];
    assert_eq!(auto["applied"], true, "{receipt}");
    assert_eq!(auto["provider"], "codex");
    assert_eq!(auto["capability"], "frontier");
    assert_eq!(receipt["routing"]["capability"], "frontier");
    let decisions = rows(&fixture, "decision");
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["auto"], true);
    assert_eq!(decisions[0]["decision"]["model"], "gpt-5.6-sol");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn the_decision_id_always_joins_the_spawn_row_to_its_decision() {
    let fixture = fixture(None, &["claude", "codex"], cross());
    let (receipt, _) = spawn(
        &fixture,
        json!({"role":"scout","decisionId":"caller-supplied-id"}),
    )
    .await;
    let decisions = rows(&fixture, "decision");
    let spawns = rows(&fixture, "spawn");
    assert_eq!((decisions.len(), spawns.len()), (1, 1));
    let id = decisions[0]["decisionId"].as_str().unwrap();
    assert_ne!(id, "caller-supplied-id");
    assert_eq!(spawns[0]["decisionId"], id);
    assert_eq!(receipt["routing"]["decisionId"], id);
    assert_eq!(receipt["routing"]["auto"]["decisionId"], id);
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn an_explicit_model_wins() {
    let fixture = fixture(None, &["claude", "codex"], cross());
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer","model":"haiku"})).await;
    assert_eq!(plan.provider, "claude");
    assert_eq!(model(&plan), "haiku");
    assert_eq!(receipt["routing"]["auto"]["applied"], false);
    assert_eq!(
        receipt["routing"]["auto"]["skipped"],
        "the caller named a model"
    );
    assert!(rows(&fixture, "decision").is_empty());
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn a_provider_pin_keeps_the_provider() {
    let fixture = fixture(None, &["claude", "codex"], cross());
    // mixed balanced is Codex first; the Claude pin takes its Claude row,
    // which neither the config default (opus, no effort) nor the caller has.
    let (receipt, plan) = spawn(&fixture, json!({"role":"scout","provider":"claude"})).await;
    assert_eq!(plan.provider, "claude");
    assert_eq!(model(&plan), "sonnet");
    assert_eq!(plan.request["effort"], "high");
    assert_eq!(receipt["routing"]["auto"]["constraint"], "caller provider");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn an_unready_provider_falls_back_and_an_unready_pin_is_not_routed() {
    let fixture = fixture(None, &["claude"], cross());
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer"})).await;
    assert_eq!(plan.provider, "claude");
    assert_eq!(model(&plan), "opus");
    assert!(
        receipt["routing"]["auto"]["reason"]
            .to_string()
            .contains("codex is not ready"),
        "{receipt}"
    );
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer","provider":"codex"})).await;
    assert_eq!(receipt["routing"]["auto"]["applied"], false);
    assert_eq!(plan.provider, "codex");
    assert_ne!(model(&plan), "gpt-5.6-sol");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn the_directory_ceiling_caps_the_choice() {
    let fixture = fixture(
        Some("ceilings:\n  default: {max_capability: cheap}\n".into()),
        &["claude", "codex"],
        cross(),
    );
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer"})).await;
    assert_eq!(receipt["routing"]["auto"]["capability"], "cheap");
    assert_eq!(model(&plan), "gpt-5.6-luna");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn the_routing_mode_changes_the_choice() {
    let normal = fixture(None, &["claude", "codex"], cross());
    let (_, plan) = spawn(&normal, json!({"role":"scout"})).await;
    assert_eq!(model(&plan), "gpt-5.6-terra");
    normal.coordinator.close().await;
    let conserve = fixture(
        Some("modes:\n  global: conserve\n".into()),
        &["claude", "codex"],
        cross(),
    );
    let (receipt, plan) = spawn(&conserve, json!({"role":"scout"})).await;
    assert_eq!(receipt["routing"]["auto"]["mode"], "conserve");
    assert_eq!(receipt["routing"]["auto"]["capability"], "cheap");
    assert_eq!(model(&plan), "gpt-5.6-luna");
    conserve.coordinator.close().await;
}

#[tokio::test]
async fn auto_select_off_leaves_the_spawn_unrouted() {
    let fixture = fixture(
        None,
        &["claude", "codex"],
        json!({"routing":{"autoSelect":false,"crossProvider":true}}),
    );
    let (receipt, plan) = spawn(&fixture, json!({"role":"scout"})).await;
    assert_eq!(plan.provider, "claude");
    assert_eq!(model(&plan), "opus");
    assert_eq!(
        receipt["routing"]["auto"]["skipped"],
        "routing.autoSelect is off"
    );
    assert!(rows(&fixture, "decision").is_empty());
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn cross_provider_off_keeps_the_default_provider_and_its_window() {
    let fixture = fixture(None, &["claude", "codex"], json!({}));
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer"})).await;
    assert_eq!(plan.provider, "claude");
    assert_eq!(model(&plan), "opus");
    assert_eq!(plan.request["effort"], "high");
    // Auto keeps the configured Claude window "Provider default" gets.
    assert_eq!(plan.request["context_window"], 1_000_000);
    assert_eq!(receipt["routing"]["auto"]["constraint"], "default provider");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn library_mcp_servers_keep_claude() {
    let fixture = fixture(None, &["claude", "codex"], cross());
    let (receipt, plan) = spawn(
        &fixture,
        json!({"role":"implementer","mcpItemIds":["library-server"]}),
    )
    .await;
    assert_eq!(plan.provider, "claude");
    assert_eq!(
        receipt["routing"]["auto"]["constraint"],
        "library MCP servers need Claude"
    );
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn a_caller_effort_is_clamped_to_the_row_floor_and_otherwise_kept() {
    let fixture = fixture(None, &["claude", "codex"], json!({}));
    // reviewer: Claude sonnet, min_effort high.
    let (receipt, plan) = spawn(&fixture, json!({"role":"reviewer","effort":"low"})).await;
    assert_eq!(plan.request["effort"], "high");
    assert_eq!(receipt["routing"]["auto"]["effortClampedFrom"], "low");
    let (_, plan) = spawn(&fixture, json!({"role":"reviewer","effort":"max"})).await;
    assert_eq!(plan.request["effort"], "max");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn critical_risk_raises_the_capability_floor() {
    let fixture = fixture(
        Some("ceilings:\n  default: {max_capability: frontier_plus}\n".into()),
        &["claude", "codex"],
        cross(),
    );
    let (receipt, plan) = spawn(&fixture, json!({"role":"scout","risk":"critical"})).await;
    assert_eq!(receipt["routing"]["auto"]["capability"], "frontier_max");
    assert_eq!(plan.request["effort"], "xhigh");
    fixture.coordinator.close().await;
}

/// The MCP facade, with the real coordinator answering `launch.spawn` as the
/// hub's execution provider.
async fn facade(fixture: &Fixture) -> (Hub, String) {
    let mut options = Options::default();
    options.control_plane_only = true;
    options.token = "auto-routing-owner".into();
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let address = match *hub.handle().status().borrow() {
        Status::Ready {
            mcp_address: Some(address),
            ..
        } => address.to_string(),
        _ => panic!("missing facade"),
    };
    use workspacer_hub::protocol::Frame;
    let mut connection = hub.handle().connect().await.unwrap();
    assert_eq!(connection.recv().await.unwrap().op, "hello");
    connection
        .send(Frame {
            op: "register".into(),
            methods: vec!["launch.spawn".into()],
            ..Frame::default()
        })
        .unwrap();
    assert_eq!(connection.recv().await.unwrap().op, "registered");
    let coordinator = fixture.coordinator.clone();
    tokio::spawn(async move {
        while let Some(frame) = connection.recv().await {
            if frame.op != "call" {
                continue;
            }
            let params = frame.params.unwrap_or_default();
            let response = match coordinator.spawn_sanitized(params).await {
                Ok(value) => Frame {
                    op: "result".into(),
                    id: frame.id,
                    result: Some(value),
                    ..Frame::default()
                },
                Err(error) => Frame::error(frame.id, error.to_string()),
            };
            connection.send(response).unwrap();
        }
    });
    (hub, address)
}
async fn spawn_agent(address: &str, arguments: Value) -> Value {
    let response = reqwest::Client::new()
        .post(format!("http://{address}/mcp"))
        .bearer_auth("auto-routing-owner")
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-03-26")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"spawn_agent","arguments":arguments}}))
        .send()
        .await
        .unwrap();
    let body: Value = response.json().await.unwrap();
    assert_ne!(body["result"]["isError"], true, "{body}");
    serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn spawn_agent_routes_a_role_keeps_an_explicit_model_and_the_default_provider() {
    let fixture = fixture(None, &["claude", "codex"], json!({}));
    let (hub, address) = facade(&fixture).await;
    // A role and nothing else: routed, and on the default provider.
    let receipt = spawn_agent(&address, json!({"role":"scout","cwd":fixture.project})).await;
    assert_eq!(receipt["routing"]["auto"]["applied"], true, "{receipt}");
    let plan = fixture.fake.plans.lock().unwrap().last().unwrap().clone();
    assert_eq!(plan.provider, "claude");
    assert_eq!(model(&plan), "sonnet");
    // An explicit model stays pinned.
    let receipt = spawn_agent(
        &address,
        json!({"role":"scout","model":"haiku","cwd":fixture.project}),
    )
    .await;
    assert_eq!(receipt["routing"]["auto"]["applied"], false);
    let plan = fixture.fake.plans.lock().unwrap().last().unwrap().clone();
    assert_eq!(model(&plan), "haiku");
    hub.shutdown().unwrap();
    fixture.coordinator.close().await;
}
