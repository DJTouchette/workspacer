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

/// A configured ACP agent is outside the routing matrix: even with
/// crossProvider on, a role does not move the launch to a routed provider
/// or pick it a model, and the receipt says why.
#[tokio::test]
async fn an_acp_agent_with_a_role_is_not_routed() {
    let fixture = fixture(
        None,
        &["claude", "codex"],
        json!({"routing":{"crossProvider":true},
            "acp":{"agents":[{"id":"gem","name":"Gemini","command":"/opt/gemini","args":["--acp"]}]}}),
    );
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"acp","acpAgent":"gem","role":"implementer"}),
    )
    .await;
    assert_eq!(
        receipt["routing"]["auto"],
        json!({"applied":false,"skipped":"acp is outside the routing matrix"}),
        "{receipt}"
    );
    assert_eq!(plan.provider, "acp");
    assert_eq!(plan.request["acp_agent"], "gem");
    assert!(model(&plan).is_empty(), "no routed model: {}", plan.request);
    assert!(
        rows(&fixture, "decision").is_empty(),
        "no routing decision is logged"
    );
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
    assert_eq!(plan.request["effort"], "xhigh", "{receipt}");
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

#[tokio::test]
async fn a_caller_effort_off_the_routed_providers_ladder_gives_way_to_the_route() {
    // crossProvider lets the implementer land on Codex, whose ladder has no max.
    let fixture = fixture(None, &["claude", "codex"], cross());
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer","effort":"max"})).await;
    assert_eq!(plan.provider, "codex");
    assert_eq!(plan.request["effort"], "high");
    let auto = &receipt["routing"]["auto"];
    assert_eq!(auto["effort"], "high");
    assert_eq!(auto["effortClampedFrom"], "max");
    // An effort the routed ladder has is kept. (Above the row, the routing
    // ceiling's escalation scrub still applies, as it does to any spawn.)
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer","effort":"high"})).await;
    assert_eq!(plan.provider, "codex");
    assert_eq!(plan.request["effort"], "high", "{receipt}");
    assert!(
        receipt["routing"]["auto"]
            .get("effortClampedFrom")
            .is_none()
    );
    fixture.coordinator.close().await;
}

fn profiles(fixture: &Fixture, profiles: Value) {
    std::fs::write(
        fixture.dir.path().join("config/claude-profiles.json"),
        serde_json::to_vec(&json!({ "profiles": profiles })).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn a_profile_moves_the_route_only_where_the_launch_plan_applies_it() {
    // With no provider named the plan ignores a Codex profile; routing must
    // agree, whether it is on or off.
    for config in [json!({}), json!({"routing":{"autoSelect":false}})] {
        let fixture = fixture(None, &["claude", "codex"], config.clone());
        profiles(
            &fixture,
            json!([{"id":"codex-work","name":"Work","provider":"codex"},
                   {"id":"claude-work","name":"Claude work"}]),
        );
        let (receipt, plan) =
            spawn(&fixture, json!({"role":"scout","profileId":"codex-work"})).await;
        assert_eq!(plan.provider, "claude", "{config}: {receipt}");
        assert!(
            plan.metadata["settings"]["profileId"].is_null(),
            "{config}: the plan ignored the Codex profile"
        );
        let routed = config["routing"]["autoSelect"] != false;
        if routed {
            assert_eq!(receipt["routing"]["auto"]["constraint"], "default provider");
            assert_eq!(model(&plan), "sonnet");
        }
        // A Claude profile the plan applies keeps the route on Claude.
        let (receipt, plan) =
            spawn(&fixture, json!({"role":"scout","profileId":"claude-work"})).await;
        assert_eq!(plan.provider, "claude");
        assert_eq!(plan.metadata["settings"]["profileId"], "claude-work");
        if routed {
            assert_eq!(receipt["routing"]["auto"]["constraint"], "profile provider");
        }
        // Named Codex, the Codex profile applies and the route stays on Codex.
        let (receipt, plan) = spawn(
            &fixture,
            json!({"role":"scout","provider":"codex","profileId":"codex-work"}),
        )
        .await;
        assert_eq!(plan.provider, "codex");
        assert_eq!(plan.metadata["settings"]["profileId"], "codex-work");
        if routed {
            assert_eq!(receipt["routing"]["auto"]["constraint"], "caller provider");
        }
        fixture.coordinator.close().await;
    }
}

#[tokio::test]
async fn resumes_workflow_steps_managers_and_profile_models_are_not_routed() {
    let fixture = fixture(None, &["claude", "codex"], cross());
    // A resume keeps its session's model.
    let (first, _) = spawn(&fixture, json!({"provider":"claude"})).await;
    let id = first["sessionId"].as_str().unwrap().to_owned();
    let generation = fixture.coordinator.lifecycle.records()[&id]
        .generation
        .clone();
    // The fake engine lists every launched plan as live.
    fixture.fake.plans.lock().unwrap().clear();
    fixture
        .coordinator
        .lifecycle
        .stopped(&id, &generation)
        .await
        .unwrap();
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer","resumeSessionId":id})).await;
    assert_eq!(
        receipt["routing"]["auto"]["skipped"],
        "a resume keeps its session's model"
    );
    assert_eq!(plan.provider, "claude");
    // A workflow step launches its own pinned selection.
    // (Workflow admission itself requires the step's model.)
    let step = fixture.workflow_params();
    let receipt = fixture.coordinator.spawn_sanitized(step).await.unwrap();
    assert_eq!(
        receipt["routing"]["auto"]["skipped"],
        "a workflow step launches its own pinned selection"
    );
    // The Fleet Manager launches with agents.managerProvider/managerModels.
    let (receipt, _) = spawn(&fixture, json!({"role":"implementer","manager":true})).await;
    assert_eq!(
        receipt["routing"]["auto"]["skipped"],
        "the Fleet Manager launches with agents.managerProvider and managerModels"
    );
    // A Claude profile pinning --model keeps that model.
    profiles(
        &fixture,
        json!([{"id":"pinned","name":"Pinned","extraArgs":["--model","haiku"]}]),
    );
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer","profileId":"pinned"})).await;
    assert_eq!(
        receipt["routing"]["auto"]["skipped"],
        "the selected profile pins --model"
    );
    assert_eq!(model(&plan), "haiku");
    assert!(
        rows(&fixture, "decision").is_empty(),
        "nothing above was routed"
    );
    fixture.coordinator.close().await;
}

fn caller(token: &str, federated: bool) -> workspacer_hub::Caller {
    workspacer_hub::Caller {
        call_id: 1,
        activity_seq: 0,
        connection_id: 1,
        federated,
        authenticated_host: false,
        trusted: false,
        scope: "operator".into(),
        plugin_id: String::new(),
        token_id: token.into(),
        relay_scope: None,
    }
}

#[tokio::test]
async fn a_fork_keeps_its_sources_selection() {
    let fixture = fixture(None, &["claude", "codex"], json!({}));
    let (source, source_plan) = spawn(&fixture, json!({"role":"implementer"})).await;
    assert_eq!(source["routing"]["auto"]["applied"], true);
    let id = source["sessionId"].as_str().unwrap();
    let receipt = fixture
        .coordinator
        .fork_for(caller("fork-owner", false), json!({"sessionId":id}))
        .await
        .unwrap();
    assert!(receipt["routing"]["auto"].is_null(), "{receipt}");
    let plan = fixture.fake.plans.lock().unwrap().last().unwrap().clone();
    assert_eq!(plan.request["fork"], true);
    assert_eq!(plan.provider, source_plan.provider);
    assert_eq!(model(&plan), model(&source_plan));
    assert_eq!(
        rows(&fixture, "decision").len(),
        1,
        "only the source routed"
    );
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn a_remote_execution_keeps_its_leased_selection() {
    use workspacer_hub::services::topology::remote_dispatch::Receiver;
    let mut fixture = fixture(None, &["claude", "codex"], cross());
    fixture.project =
        workspacer_hub::services::platform::paths::canonicalize(Path::new(&fixture.project))
            .unwrap()
            .to_string_lossy()
            .into_owned();
    let hub = Hub::start(Options::default()).unwrap();
    hub.ready().await.unwrap();
    let receiver = Receiver::open(
        fixture.dir.path().join("remote"),
        hub.handle(),
        Arc::new(super::RemoteExecution {
            coordinator: fixture.coordinator.clone(),
            cwd: fixture.project.clone(),
            provider: "claude",
        }),
    )
    .unwrap();
    let caller = caller("paired-fingerprint", true);
    let origin =
        json!({"protocol":2,"dispatchId":"abcdefghijklmnop","ownerKey":"paired-fingerprint"});
    receiver
        .prepare(
            caller.clone(),
            json!({"remoteOrigin":origin,"cwd":fixture.project,"provider":"claude"}),
        )
        .await
        .unwrap();
    let receipt = receiver
        .spawn(
            caller,
            json!({"remoteOrigin":origin,"cwd":fixture.project,"provider":"claude",
                "message":"remote work","role":"implementer"}),
        )
        .await
        .unwrap();
    assert!(receipt["routing"]["auto"].is_null(), "{receipt}");
    assert!(rows(&fixture, "decision").is_empty());
    let plan = fixture.fake.plans.lock().unwrap()[0].clone();
    assert_eq!(plan.provider, "claude");
    assert_eq!(plan.metadata["routing"]["role"], "implementer");
    receiver.close().await;
    fixture.coordinator.close().await;
    hub.shutdown().unwrap();
}

/// The receipt's `routing.auto` names exactly what launched.
fn assert_receipt_is_the_launch(receipt: &Value, plan: &Plan) {
    let auto = &receipt["routing"]["auto"];
    assert_eq!(auto["applied"], true, "{receipt}");
    assert_eq!(auto["provider"], plan.provider.as_str(), "{receipt}");
    assert_eq!(auto["model"], model(plan).as_str(), "{receipt}");
    assert_eq!(
        auto["effort"],
        plan.request["effort"].as_str().unwrap_or_default(),
        "{receipt}"
    );
    assert_eq!(
        auto["contextWindow"], plan.request["context_window"],
        "{receipt}"
    );
    assert_eq!(
        auto["escalationScrubbed"], plan.metadata["escalationScrubbed"],
        "{receipt}"
    );
}

#[tokio::test]
async fn a_caller_effort_above_the_ceiling_gives_way_to_the_routed_effort() {
    // The shipped ceiling is frontier; opus at max is frontier_max.
    let fixture = fixture(None, &["claude", "codex"], json!({}));
    let (receipt, plan) = spawn(
        &fixture,
        json!({"role":"implementer","provider":"claude","effort":"max"}),
    )
    .await;
    assert_receipt_is_the_launch(&receipt, &plan);
    assert_eq!(plan.provider, "claude");
    assert_eq!(model(&plan), "opus");
    assert_eq!(plan.request["effort"], "high");
    // Nothing was scrubbed, so the routed Claude window is kept.
    assert!(plan.metadata["escalationScrubbed"].is_null(), "{receipt}");
    assert_eq!(plan.request["context_window"], 1_000_000);
    let auto = &receipt["routing"]["auto"];
    assert_eq!(auto["effortClampedFrom"], "max");
    assert!(auto.get("proposed").is_none(), "{receipt}");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn a_spend_down_effort_step_stays_inside_the_ceiling() {
    // spend_down moves the implementer to frontier_max; the frontier ceiling
    // clamps it back and its effort step (high -> xhigh) would be scrubbed.
    let fixture = fixture(
        Some("modes:\n  global: spend_down\n".into()),
        &["claude", "codex"],
        cross(),
    );
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer"})).await;
    assert_receipt_is_the_launch(&receipt, &plan);
    assert_eq!(plan.provider, "codex");
    assert_eq!(model(&plan), "gpt-5.6-sol");
    assert_eq!(plan.request["effort"], "high");
    assert!(plan.metadata["escalationScrubbed"].is_null(), "{receipt}");
    assert_eq!(receipt["routing"]["auto"]["mode"], "spend_down");
    let decision = &rows(&fixture, "decision")[0]["decision"];
    assert_eq!(decision["effort"], "high", "{decision}");
    assert_eq!(decision["effortStep"]["to"], "high", "{decision}");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn a_caller_effort_above_the_ceiling_falls_back_to_the_rows_min_effort() {
    // A frontier row that names no effort, only a min_effort floor.
    let fixture = fixture(
        Some(
            "profiles:\n  mixed:\n    frontier: {provider: claude, model: opus, effort: '', min_effort: high}\n"
                .into(),
        ),
        &["claude", "codex"],
        json!({}),
    );
    // Without a caller effort the floor is what launches.
    let (receipt, plan) = spawn(&fixture, json!({"role":"implementer","provider":"claude"})).await;
    assert_receipt_is_the_launch(&receipt, &plan);
    assert_eq!(plan.request["effort"], "high", "{receipt}");
    // opus at max is above the frontier ceiling: the spawn takes the same
    // floor, never a dropped effort that the ceiling would refuse.
    let (receipt, plan) = spawn(
        &fixture,
        json!({"role":"implementer","provider":"claude","effort":"max"}),
    )
    .await;
    assert_receipt_is_the_launch(&receipt, &plan);
    assert_eq!(plan.provider, "claude");
    assert_eq!(model(&plan), "opus");
    assert_eq!(plan.request["effort"], "high", "{receipt}");
    assert!(plan.metadata["escalationScrubbed"].is_null(), "{receipt}");
    assert_eq!(receipt["routing"]["auto"]["effortClampedFrom"], "max");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn opus_at_xhigh_ranks_like_max_under_the_frontier_ceiling() {
    // No matrix row names opus at xhigh; it ranks like opus max
    // (frontier_max), above the shipped frontier ceiling.
    let fixture = fixture(None, &["claude", "codex"], json!({}));
    // Routed: the caller's xhigh gives way to the decision's effort.
    let (receipt, plan) = spawn(
        &fixture,
        json!({"role":"implementer","provider":"claude","effort":"xhigh"}),
    )
    .await;
    assert_receipt_is_the_launch(&receipt, &plan);
    assert_eq!(model(&plan), "opus");
    assert_eq!(plan.request["effort"], "high", "{receipt}");
    assert_eq!(receipt["routing"]["auto"]["effortClampedFrom"], "xhigh");
    assert!(plan.metadata["escalationScrubbed"].is_null(), "{receipt}");
    // Explicit, not routed: the ceiling scrub replaces the effort.
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"claude","model":"opus","effort":"xhigh"}),
    )
    .await;
    assert!(receipt["routing"]["auto"].is_null(), "{receipt}");
    assert_eq!(plan.request["effort"], "high", "{receipt}");
    let scrubbed = plan.metadata["escalationScrubbed"].as_array().unwrap();
    assert!(scrubbed.iter().any(|f| f == "effort"), "{receipt}");
    // sonnet at max still ranks with sonnet's strongest row and passes.
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"claude","model":"sonnet","effort":"max"}),
    )
    .await;
    assert_eq!(plan.request["effort"], "max", "{receipt}");
    assert!(plan.metadata["escalationScrubbed"].is_null(), "{receipt}");
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn an_effort_only_claude_spawn_keeps_its_window_when_the_ceiling_lowers_the_effort() {
    // Shipped defaults: Claude opus with the 1M window, a frontier ceiling.
    let fixture = fixture(None, &["claude", "codex"], json!({}));
    for effort in ["xhigh", "max"] {
        let (receipt, plan) = spawn(&fixture, json!({"provider":"claude","effort":effort})).await;
        assert_eq!(plan.provider, "claude");
        assert_eq!(model(&plan), "opus", "{effort}: {receipt}");
        assert_eq!(plan.request["effort"], "high", "{effort}: {receipt}");
        assert_eq!(
            plan.request["context_window"], 1_000_000,
            "{effort}: {receipt}"
        );
        let scrubbed = plan.metadata["escalationScrubbed"].as_array().unwrap();
        assert!(
            scrubbed.iter().any(|f| f == "effort"),
            "{effort}: {receipt}"
        );
        for kept in ["model", "modelIdentity", "contextWindow", "provider"] {
            assert!(!scrubbed.iter().any(|f| f == kept), "{effort}: {receipt}");
        }
    }
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn a_cheap_ceiling_keeps_sonnet_at_low() {
    let fixture = fixture(
        Some("ceilings:\n  default: {max_capability: cheap}\n".into()),
        &["claude", "codex"],
        json!({}),
    );
    // Below every effort named for sonnet, low is the cheap (no-effort) row.
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"claude","model":"sonnet","effort":"low"}),
    )
    .await;
    assert_eq!(model(&plan), "sonnet");
    assert_eq!(plan.request["effort"], "low", "{receipt}");
    assert!(plan.metadata["escalationScrubbed"].is_null(), "{receipt}");
    // sonnet at high is the balanced row, above the ceiling.
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"claude","model":"sonnet","effort":"high"}),
    )
    .await;
    assert!(
        plan.metadata["escalationScrubbed"]
            .as_array()
            .is_some_and(|f| f.iter().any(|f| f == "effort")),
        "{receipt}"
    );
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn a_window_spelling_listed_above_the_ceiling_is_replaced_with_its_window() {
    // A custom policy that lists opus[1m] at frontier_max, above the
    // shipped frontier ceiling, while plain opus high stays frontier.
    let fixture = fixture(
        Some(
            "profiles:\n  mixed:\n    frontier_max: {provider: claude, model: 'opus[1m]', effort: high}\n"
                .into(),
        ),
        &["claude", "codex"],
        json!({}),
    );
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"claude","model":"opus[1m]","effort":"high"}),
    )
    .await;
    assert_eq!(model(&plan), "opus", "{receipt}");
    assert!(plan.request["context_window"].is_null(), "{receipt}");
    let scrubbed = plan.metadata["escalationScrubbed"].as_array().unwrap();
    for field in ["model", "contextWindow"] {
        assert!(scrubbed.iter().any(|f| f == field), "{field}: {receipt}");
    }
    // Plain opus at high ranks as opus and launches untouched.
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"claude","model":"opus","effort":"high"}),
    )
    .await;
    assert_eq!(model(&plan), "opus");
    assert_eq!(plan.request["effort"], "high");
    assert!(plan.metadata["escalationScrubbed"].is_null(), "{receipt}");
    // The legacy form, plain opus with the window beside it, is opus[1m].
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"claude","model":"opus","contextWindow":1_000_000,"effort":"high"}),
    )
    .await;
    assert_eq!(model(&plan), "opus");
    assert!(plan.request["context_window"].is_null(), "{receipt}");
    fixture.coordinator.close().await;
}

/// Launches `params` and asserts it runs as opus at high with the 1M window,
/// the effort scrubbed at the ceiling or, for a routed role, clamped by
/// routing before launch.
async fn assert_clamped_to_windowed_high(fixture: &Fixture, params: Value) {
    let (receipt, plan) = spawn(fixture, params.clone()).await;
    assert_eq!(plan.provider, "claude", "{params}: {receipt}");
    assert_eq!(model(&plan), "opus", "{params}: {receipt}");
    assert_eq!(plan.request["effort"], "high", "{params}: {receipt}");
    assert_eq!(
        plan.request["context_window"], 1_000_000,
        "{params}: {receipt}"
    );
    let scrubbed = plan.metadata["escalationScrubbed"].as_array();
    assert!(
        scrubbed.is_some_and(|s| s.iter().any(|f| f == "effort"))
            || receipt["routing"]["auto"]["effortClampedFrom"] == params["effort"],
        "{params}: {receipt}"
    );
}

#[tokio::test]
async fn a_window_spelling_above_its_own_rows_meets_opus_at_max() {
    // Policy C: the frontier Claude alternative is opus[1m] at high; opus at
    // max stays frontier_max, above the shipped frontier ceiling.
    let fixture = fixture(
        Some(
            "profiles:\n  mixed:\n    frontier:\n      alternatives: [{provider: claude, model: 'opus[1m]', effort: high}]\n"
                .into(),
        ),
        &["claude", "codex"],
        json!({}),
    );
    for params in [
        json!({"provider":"claude","effort":"max"}),
        json!({"provider":"claude","effort":"xhigh"}),
        json!({"provider":"claude","model":"opus[1m]","effort":"max"}),
        json!({"provider":"claude","role":"implementer","effort":"max"}),
    ] {
        assert_clamped_to_windowed_high(&fixture, params).await;
    }
    fixture.coordinator.close().await;
}

#[tokio::test]
async fn a_ceiling_whose_replacement_ranks_above_it_refuses_the_spawn() {
    // Policy D: balanced lists opus[1m] at high, frontier_max lists opus at
    // high, and the ceiling is balanced.
    let fixture_with = |config: Value| {
        fixture(
            Some(
                "ceilings:\n  default: {max_capability: balanced}\nprofiles:\n  mixed:\n    balanced:\n      alternatives: [{provider: claude, model: 'opus[1m]', effort: high}]\n    frontier_max:\n      alternatives: [{provider: claude, model: opus, effort: high}]\n"
                    .into(),
            ),
            &["claude", "codex"],
            config,
        )
    };
    let fixture = fixture_with(json!({}));
    // The balanced replacement, opus[1m] high, itself ranks with opus high
    // at frontier_max: no row is within the ceiling, so nothing launches.
    for mut params in [
        json!({"provider":"claude","model":"opus[1m]","effort":"max"}),
        json!({"provider":"claude","effort":"max"}),
        json!({"provider":"claude","role":"scout"}),
    ] {
        params["cwd"] = json!(fixture.project);
        let launched = fixture.fake.plans.lock().unwrap().len();
        let error = fixture
            .coordinator
            .spawn_sanitized(params.clone())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("ceiling default (balanced)") && error.contains("no row within it"),
            "{params}: {error}"
        );
        assert_eq!(
            fixture.fake.plans.lock().unwrap().len(),
            launched,
            "{params}"
        );
    }
    // A Codex spawn's replacement is within the ceiling and still launches.
    let (receipt, plan) = spawn(
        &fixture,
        json!({"provider":"codex","model":"gpt-5.6-sol","effort":"high"}),
    )
    .await;
    assert_eq!(plan.provider, "codex", "{receipt}");
    assert_eq!(model(&plan), "gpt-5.6-terra", "{receipt}");
    fixture.coordinator.close().await;
    // With sonnet as the Claude default, the routing decision is refused
    // but the unrouted spawn is within the ceiling: it launches sonnet, and
    // the receipt says routing was refused rather than unavailable.
    let fixture = fixture_with(json!({"claude":{"defaultModel":"sonnet"}}));
    let (receipt, plan) = spawn(&fixture, json!({"role":"scout","provider":"claude"})).await;
    assert_eq!(plan.provider, "claude", "{receipt}");
    assert_eq!(model(&plan), "sonnet", "{receipt}");
    let reasons = receipt["routing"]["auto"]["reason"].to_string();
    assert!(
        reasons.contains("routing refused by ceiling default (balanced): the routing policy has no row within it for claude opus[1m] at high; launched without routing"),
        "{receipt}"
    );
    assert!(!reasons.contains("no substitute was launched"), "{receipt}");
    assert!(!reasons.contains("unavailable: ceiling"), "{receipt}");
    fixture.coordinator.close().await;
}
