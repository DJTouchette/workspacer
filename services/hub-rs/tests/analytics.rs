use serde_json::{Value, json};
use std::sync::Arc;
use workspacer_hub::services::{usage::analytics::Analytics, usage::pricing::Pricing};

#[tokio::test]
async fn catalog_leaves_analytics_to_the_registered_provider() {
    use workspacer_hub::{Hub, Options, client::Client, protocol::Frame};
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config");
    let mut options = Options::default();
    options.config_dir = Some(config.clone());
    options.home_dir = Some(root.path().join("home"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    let scope = client.call("brain.info", json!({})).await.unwrap();
    let history_created = config.join("headless-analytics.sqlite").exists();
    let mut provider = hub.handle().connect().await.unwrap();
    provider.recv().await.unwrap();
    provider
        .send(Frame {
            methods: vec!["analytics.summary".into(), "analytics.recent".into()],
            ..Frame::op("register")
        })
        .unwrap();
    let registered = provider.recv().await.unwrap();
    let provider_task = tokio::spawn(async move {
        let mut methods = Vec::new();
        while let Some(call) = provider.recv().await {
            if call.op != "call" {
                continue;
            }
            methods.push(call.method.clone());
            provider
                .send(Frame {
                    id: call.id,
                    result: Some(json!({"source":"provider-fixture","method":call.method})),
                    ..Frame::op("result")
                })
                .unwrap();
        }
        methods
    });
    let mut replies = Vec::new();
    for method in ["analytics.summary", "analytics.recent"] {
        replies.push((method, client.call(method, json!({})).await));
    }
    client.close();
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
    let methods = provider_task.await.unwrap();
    assert_eq!(scope["scope"], "catalog");
    assert!(
        !history_created,
        "catalog startup must not open the headless analytics store"
    );
    assert_eq!(registered.op, "registered");
    assert_eq!(methods, ["analytics.summary", "analytics.recent"]);
    for (method, reply) in replies {
        assert_eq!(
            reply.unwrap(),
            json!({"source":"provider-fixture","method":method})
        );
    }
}

#[tokio::test]
async fn full_analytics_registration_reports_engine_failure_instead_of_empty_history() {
    // EmbeddedDaemon permits one process-wide runtime. The independent watcher
    // test also owns one, so isolate this real lifecycle instead of serializing
    // the entire test binary or weakening the engine control.
    if std::env::var_os("WKS_ANALYTICS_FULL_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &exact_name!(
                    "full_analytics_registration_reports_engine_failure_instead_of_empty_history"
                ),
            ])
            .env("WKS_ANALYTICS_FULL_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success(), "isolated full analytics lifecycle failed");
        return;
    }
    use claudemon::daemon::{
        ServeConfig,
        embedded::{EmbeddedDaemon, Options as EngineOptions},
    };
    use workspacer_hub::{Hub, Options, client::Client};
    let root = tempfile::tempdir().unwrap();
    let mut engine = EmbeddedDaemon::start_with_options(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.path().join("engine.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
    )
    .unwrap();
    engine.ready().await.unwrap();
    let mut options = Options::default();
    options.engine = Some(engine.client());
    options.config_dir = Some(root.path().join("config"));
    options.home_dir = Some(root.path().join("home"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    assert_eq!(
        client.call("brain.info", json!({})).await.unwrap()["scope"],
        "full"
    );
    assert_eq!(
        client.call("analytics.summary", json!({})).await.unwrap()["totals"]["sessions"],
        0
    );
    assert_eq!(
        client.call("analytics.recent", json!({})).await.unwrap(),
        json!([])
    );
    engine.shutdown().await.unwrap();
    let mut failures = Vec::new();
    for method in ["analytics.summary", "analytics.recent"] {
        failures.push((method, client.call(method, json!({})).await));
    }
    client.close();
    let shutdown = tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap();
    // Explicit shutdown may win, or any independently supervised engine
    // producer may report the deliberate stop first. Keep this exact list tied
    // to sessions::observe, live_streams::run and analytics::Watcher::run;
    // unrelated cleanup failures must still fail the test.
    if let Err(error) = shutdown {
        let message = error.to_string();
        assert!(
            [
                "embedded session engine stopped",
                "embedded session update stream closed",
                "embedded live stream producer stopped",
                "embedded conversation producer closed",
                "embedded status-line producer closed",
                "analytics engine update stream closed",
            ]
            .contains(&message.as_str()),
            "{error:#}"
        );
    }
    for (method, result) in failures {
        assert!(
            result.is_err(),
            "{method} manufactured measured empty history"
        );
    }
}
#[test]
fn persistent_headless_analytics_retains_deduplicated_model_splits_and_filters() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".claude/projects");
    let project = root.join("fixture");
    std::fs::create_dir_all(&project).unwrap();
    let main = project.join("claude-session.jsonl");
    let sub = project.join("claude-session/subagents");
    std::fs::create_dir_all(&sub).unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/analytics-history-cases.json"
    ))
    .unwrap();
    let case = &fixture["cases"][0];
    std::fs::write(&main, case["mainJsonl"].as_str().unwrap()).unwrap();
    std::fs::write(
        sub.join("agent-sub.jsonl"),
        case["subagentJsonl"].as_str().unwrap(),
    )
    .unwrap();
    let pricing = Arc::new(Pricing::new(dir.path().into()));
    let path = dir.path().join("headless-analytics.sqlite");
    let rows: Vec<Value> = case["snapshots"]
        .as_object()
        .unwrap()
        .values()
        .map(|r| {
            let mut r = r.clone();
            r["cwd"] = dir.path().to_string_lossy().to_string().into();
            if r["session_id"] == "claude-session" {
                r["transcript_path"] = main.to_string_lossy().to_string().into();
            }
            r
        })
        .collect();
    let db = Analytics::open(path.clone(), pricing.clone()).unwrap();
    let now = 1_790_553_600_000;
    let first = db
        .observe_and_read(
            "analytics.summary",
            &json!({}),
            &rows,
            std::slice::from_ref(&root),
            now,
        )
        .unwrap();
    assert_eq!(first["totals"]["sessions"], 3);
    assert_eq!(first["totals"]["unrecordedSessions"], 1);
    assert_eq!(first["totals"]["inputTokens"], 3500);
    assert_eq!(first["totals"]["outputTokens"], 350);
    assert_eq!(first["byModel"].as_array().unwrap().len(), 4);
    assert_eq!(
        first["byModel"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == "gpt-5")
            .unwrap()["costUSD"],
        json!(0.75),
        "retain the private-companion managed-provider cost assertion"
    );
    let filtered = db
        .read("analytics.summary", &json!({"provider":"claude"}))
        .unwrap();
    assert_eq!(filtered["totals"]["inputTokens"], 1500);
    assert_eq!(filtered["byProvider"].as_array().unwrap().len(), 2);
    let recent = db
        .read("analytics.recent", &json!({"provider":"codex","limit":1}))
        .unwrap();
    assert_eq!(recent[0]["sessionId"], "codex-session");
    assert!(
        db.read("analytics.summary", &json!({"since":"not a date"}))
            .is_err()
    );
    drop(db);
    std::fs::remove_file(&main).unwrap();
    let db = Analytics::open(path, pricing).unwrap();
    assert_eq!(
        db.observe_and_read("analytics.summary", &json!({}), &rows, &[root], now)
            .unwrap()["totals"],
        first["totals"]
    );
    assert_eq!(
        db.observe_and_read("analytics.summary", &json!({}), &[], &[], now)
            .unwrap()["totals"],
        first["totals"]
    );
}
#[test]
fn a_malformed_database_is_an_error_and_an_outside_transcript_is_not_measured_empty_history() {
    let dir = tempfile::tempdir().unwrap();
    let pricing = Arc::new(Pricing::new(dir.path().into()));
    let path = dir.path().join("broken.sqlite");
    std::fs::write(&path, "not sqlite").unwrap();
    assert!(Analytics::open(path, pricing.clone()).is_err());
    let db = Analytics::open(dir.path().join("history.sqlite"), pricing).unwrap();
    let outside = dir.path().join("outside.jsonl");
    std::fs::write(&outside, "{}").unwrap();
    let summary = db
        .observe_and_read(
            "analytics.summary",
            &json!({}),
            &[json!({"session_id":"one","transcript_path":outside})],
            &[dir.path().join("allowed")],
            0,
        )
        .unwrap();
    assert_eq!(summary["totals"]["sessions"], 0);
}
/// Claude's own total covers calls its transcript never shows, and restarts at
/// zero once the process was killed: it raises a cost, never lowers one.
#[test]
fn claudes_own_cost_raises_what_the_transcript_adds_up_to() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("projects");
    let transcript = root.join("p/one.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let turn = json!({"type":"assistant","message":{"id":"a","model":"claude-opus-5-6",
        "usage":{"input_tokens":1_000_000,"output_tokens":0}}});
    std::fs::write(&transcript, format!("{turn}\n")).unwrap();
    let service = Analytics::open(
        dir.path().join("history.sqlite"),
        Arc::new(Pricing::new(dir.path().into())),
    )
    .unwrap();
    for (own, expected) in [(0.5, 4.0), (4.25, 4.25), (0.01, 4.25)] {
        let row = json!({"session_id":"one","provider":"claude","mode":"input",
            "transcript_path":transcript,"status_line":{"cost_usd":own}});
        let summary = service
            .observe_and_read(
                "analytics.summary",
                &json!({}),
                &[row],
                std::slice::from_ref(&root),
                0,
            )
            .unwrap();
        assert_eq!(summary["totals"]["costUSD"], json!(expected), "{own}");
    }
}
/// A model without a known price is never given one: its tokens are counted
/// apart, in the totals and in every breakdown.
#[test]
fn tokens_without_a_known_price_are_counted_as_unpriced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("projects");
    let transcript = root.join("p/mixed.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let turn = |id: &str, model: &str| {
        json!({"type":"assistant","message":{"id":id,"model":model,
            "usage":{"input_tokens":1_000_000,"output_tokens":0}}})
        .to_string()
            + "\n"
    };
    std::fs::write(
        &transcript,
        turn("a", "claude-opus-5-6") + &turn("b", "glm-9"),
    )
    .unwrap();
    let path = dir.path().join("history.sqlite");
    let pricing = Arc::new(Pricing::new(dir.path().into()));
    let service = Analytics::open(path.clone(), pricing.clone()).unwrap();
    let claude = json!({"session_id":"mixed","provider":"claude","mode":"input","cwd":"/work/app",
        "started_at":"2026-12-01T00:00:00Z","transcript_path":transcript});
    let codex = |model: &str, tokens: u64, cost: Value| {
        json!({"session_id":"codex","provider":"codex","mode":"input","cwd":"/work/app",
            "started_at":"2026-12-02T00:00:00Z","usage":{"costUSD":0},
            "status_line":{"model_display":model,"total_input_tokens":tokens,
                "total_output_tokens":0,"cost_usd":cost}})
    };
    let read = |service: &Analytics, rows: &[Value]| {
        service
            .observe_and_read(
                "analytics.summary",
                &json!({}),
                rows,
                std::slice::from_ref(&root),
                0,
            )
            .unwrap()
    };
    let rows = [claude.clone(), codex("gpt-5.6", 500, Value::Null)];
    let summary = read(&service, &rows);
    assert_eq!(summary["totals"]["costUSD"], json!(4.0));
    assert_eq!(summary["totals"]["unpricedTokens"], 1_000_500);
    let of = |summary: &Value, group: &str, key: &str| {
        let rows = summary[group].as_array().unwrap();
        let row = rows.iter().find(|row| row["key"] == key).unwrap();
        (
            row["costUSD"].as_f64().unwrap(),
            row["unpricedTokens"].clone(),
        )
    };
    for (group, key, expected) in [
        ("byModel", "claude-opus-5-6", (4., json!(0))),
        ("byModel", "glm-9", (0., json!(1_000_000))),
        ("byModel", "gpt-5.6", (0., json!(500))),
        ("byDay", "2026-12-02", (0., json!(500))),
        ("byProject", "/work/app", (4., json!(1_000_500))),
        ("byProvider", "codex", (0., json!(500))),
    ] {
        assert_eq!(of(&summary, group, key), expected, "{group} {key}");
    }
    // Unchanged files keep the split, and a price that arrives settles it.
    assert_eq!(read(&service, &rows)["totals"], summary["totals"]);
    let priced = read(&service, &[codex("gpt-5", 1_000, json!(0.5))]);
    assert_eq!(of(&priced, "byProvider", "codex"), (0.5, json!(0)));
    // It then goes on without one: what came before stays priced.
    let mixed = read(&service, &[codex("gpt-5.6", 1_600, Value::Null)]);
    assert_eq!(of(&mixed, "byProvider", "codex"), (0.5, json!(600)));
    assert_eq!(of(&mixed, "byModel", "gpt-5"), (0.5, json!(0)));
    assert_eq!(of(&mixed, "byModel", "gpt-5.6"), (0., json!(600)));
    assert_eq!(
        read(&service, &[codex("gpt-5.6", 1_600, Value::Null)])["totals"],
        mixed["totals"]
    );
    // Claude's own total may hold a price made up for the other model.
    let mut own = claude.clone();
    own["status_line"] = json!({"cost_usd":9.0});
    assert_eq!(read(&service, &[own])["totals"], mixed["totals"]);
    // Once the user names a price, the past is priced with it.
    let rates = dir.path().join(".workspacer/model-rates.json");
    std::fs::create_dir_all(rates.parent().unwrap()).unwrap();
    std::fs::write(&rates, r#"{"glm-9":{"input":2,"output":2}}"#).unwrap();
    let known = read(&service, std::slice::from_ref(&claude));
    assert_eq!(of(&known, "byModel", "glm-9"), (2., json!(0)));
    std::fs::remove_file(&rates).unwrap();
    drop(service);

    // A store written before unpriced tokens were counted: the guessed rate
    // comes off, and a cost of nothing reads as unpriced.
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "ALTER TABLE session_history DROP COLUMN unpriced_tokens;
         ALTER TABLE session_model_usage DROP COLUMN unpriced_tokens;
         UPDATE session_history SET cost_usd=7 WHERE session_id='mixed';
         UPDATE session_model_usage SET cost_usd=3 WHERE model='glm-9';
         UPDATE session_history SET cost_usd=0.9 WHERE session_id='codex';
         UPDATE session_model_usage SET cost_usd=0.4 WHERE model='gpt-5.6';
         INSERT INTO session_history(session_id,provider,model,started_at,input_tokens,output_tokens,cost_usd,updated_at)
             VALUES('unsplit','codex','gpt-5.6','2026-12-02',40,2,0.3,''),
                   ('native','opencode','kimi-k9','2026-12-02',40,2,0.3,'');",
    )
    .unwrap();
    drop(db);
    let service = Analytics::open(path, pricing).unwrap();
    let summary = service.read("analytics.summary", &json!({})).unwrap();
    assert_eq!(of(&summary, "byProvider", "claude"), (4., json!(1_000_000)));
    assert_eq!(of(&summary, "byModel", "glm-9"), (0., json!(1_000_000)));
    // The whole guess for `gpt-5.6` comes off, so all 1,100 of its tokens
    // count: such a store never knew that a price once covered 500 of them.
    assert_eq!(of(&summary, "byProvider", "codex"), (0.5, json!(1_142)));
    assert_eq!(of(&summary, "byProvider", "opencode"), (0.3, json!(0)));
}
#[test]
fn a_transcript_under_a_removed_profile_keeps_its_usage_and_the_pass_saves_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let turn = |id: &str, input: u64| {
        json!({"type":"assistant","message":{"id":id,"model":"claude-sonnet","usage":{"input_tokens":input,"output_tokens":1}}})
            .to_string()
            + "\n"
    };
    let kept = dir.path().join("kept/projects");
    let removed = dir.path().join("removed/projects");
    let (one, two) = (kept.join("p/one.jsonl"), removed.join("p/two.jsonl"));
    for (path, id) in [(&one, "a"), (&two, "b")] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, turn(id, 100)).unwrap();
    }
    let service = Analytics::open(
        dir.path().join("history.sqlite"),
        Arc::new(Pricing::new(dir.path().into())),
    )
    .unwrap();
    // The removed profile's session is listed first: it must not stop the
    // one after it.
    let rows = |mode: &str| {
        vec![
            json!({"session_id":"two","provider":"claude","mode":mode,"transcript_path":two}),
            json!({"session_id":"one","provider":"claude","mode":mode,"transcript_path":one}),
        ]
    };
    let usage = |reply: &Value, id: &str| {
        let row = reply
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["sessionId"] == id)
            .unwrap();
        (row["inputTokens"].clone(), row["status"].clone())
    };
    let read = |rows: &[Value], roots: &[std::path::PathBuf], now| {
        service
            .observe_and_read("analytics.recent", &json!({}), rows, roots, now)
            .unwrap()
    };
    let both = [kept.clone(), removed.clone()];
    let first = read(&rows("input"), &both, 1_000);
    assert_eq!(usage(&first, "two"), (100.into(), "active".into()));
    // Its profile is gone, and both files grew.
    std::fs::write(&one, turn("a", 100) + &turn("c", 50)).unwrap();
    std::fs::write(&two, turn("b", 100) + &turn("d", 7)).unwrap();
    let roots = std::slice::from_ref(&kept);
    let after = read(&rows("stopped"), roots, 2_000);
    assert_eq!(usage(&after, "one"), (150.into(), "ended".into()));
    // Never read outside the configured folders, never forgotten.
    assert_eq!(usage(&after, "two"), (100.into(), "ended".into()));
    let summary = service.read("analytics.summary", &json!({})).unwrap();
    assert_eq!(
        summary["byModel"][0]["tokens"], 253,
        "its model split stays too"
    );
    // The profile is back: what was missed counts again.
    assert_eq!(usage(&read(&rows("stopped"), &both, 3_000), "two").0, 107);
}
#[cfg(unix)]
#[test]
fn a_subagent_link_out_of_the_claude_folder_or_to_nothing_costs_only_its_own_session() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("projects");
    let outside = dir.path().join("outside.jsonl");
    let turn = |id: &str| {
        json!({"type":"assistant","message":{"id":id,"model":"claude-sonnet","usage":{"input_tokens":10,"output_tokens":1}}})
            .to_string()
            + "\n"
    };
    std::fs::write(&outside, turn("secret")).unwrap();
    let mut rows = Vec::new();
    for (id, target) in [("linked", &outside), ("dangling", &root.join("gone"))] {
        let sub = root.join("p").join(id).join("subagents");
        std::fs::create_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink(target, sub.join("agent-1.jsonl")).unwrap();
        let main = root.join("p").join(format!("{id}.jsonl"));
        std::fs::write(&main, turn(id)).unwrap();
        rows.push(
            json!({"session_id":id,"provider":"claude","mode":"input","transcript_path":main}),
        );
    }
    let service = Analytics::open(
        dir.path().join("history.sqlite"),
        Arc::new(Pricing::new(dir.path().into())),
    )
    .unwrap();
    let reply = service
        .observe_and_read("analytics.recent", &json!({}), &rows, &[root], 1_000)
        .unwrap();
    assert_eq!(reply.as_array().unwrap().len(), 1);
    assert_eq!(reply[0]["sessionId"], "dangling");
    assert_eq!(reply[0]["inputTokens"], 10);
}
#[test]
fn pricing_roundtrip_and_shared_cost_contract() {
    let dir = tempfile::tempdir().unwrap();
    let pricing = Pricing::new(dir.path().into());
    let fixture: Value =
        serde_json::from_str(include_str!("../../../contracts/model-pricing-cases.json")).unwrap();
    for c in fixture["cases"].as_array().unwrap() {
        let model = c["model"].as_str().unwrap();
        assert_eq!(
            pricing.turn_cost(Some(model), &json!({"input_tokens":1000000})),
            c["input"].as_f64()
        );
        assert_eq!(
            pricing.turn_cost(Some(model), &json!({"output_tokens":1000000})),
            c["output"].as_f64()
        );
    }
    for c in fixture["cacheMultiplierCases"].as_array().unwrap() {
        let mut usage = json!({"input_tokens":c["inputTokens"],"output_tokens":c["outputTokens"],"cache_creation_input_tokens":c["cacheWriteTokens"],"cache_read_input_tokens":c["cacheReadTokens"]});
        for (from, to) in [
            ("ephemeral5m", "ephemeral_5m_input_tokens"),
            ("ephemeral1h", "ephemeral_1h_input_tokens"),
        ] {
            if let Some(value) = c.get(from) {
                usage["cache_creation"][to] = value.clone();
            }
        }
        let actual = pricing.turn_cost(c["model"].as_str(), &usage).unwrap();
        assert!(
            (actual - c["expectedUSD"].as_f64().unwrap()).abs() < 1e-10,
            "{c}"
        );
    }
    // A user's existing override file still prices its model prefix.
    std::fs::create_dir_all(pricing.path.parent().unwrap()).unwrap();
    std::fs::write(
        &pricing.path,
        json!({"fixture-model":{"input":1,"output":2,"cached_input":0.3}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        pricing.turn_cost(Some("fixture-model"), &json!({"input_tokens":1000000})),
        Some(1.)
    );
}

#[tokio::test]
async fn owned_watcher_records_terminal_hooks_without_an_analytics_query_and_joins() {
    let _engine = crate::ENGINE.lock().await;
    use claudemon::daemon::{
        ServeConfig,
        embedded::{EmbeddedDaemon, Options as EngineOptions},
    };
    use workspacer_hub::{
        Hub, Options,
        services::{accounts::profiles::Profiles, usage::analytics::Watcher},
    };
    let dir = tempfile::tempdir().unwrap();
    let mut engine = EmbeddedDaemon::start_with_options(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: dir.path().join("engine.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
    )
    .unwrap();
    let ready = engine.ready().await.unwrap();
    let service = Arc::new(
        Analytics::open(
            dir.path().join("history.sqlite"),
            Arc::new(Pricing::new(dir.path().into())),
        )
        .unwrap(),
    );
    let watcher = Watcher::new(
        service.clone(),
        Some(engine.client()),
        Arc::new(Profiles::new(dir.path().join("config"))),
        dir.path().into(),
    );
    let hub = Hub::start(Options::default()).unwrap();
    hub.ready().await.unwrap();
    let running = watcher.clone();
    let handle = hub.handle();
    let task = tokio::spawn(async move { running.run(handle).await });
    let http = reqwest::Client::new();
    for event in ["SessionStart", "SessionEnd"] {
        http.post(format!("http://{}/hook", ready.hook_addr))
            .json(&json!({"event":event,"session_id":"analytics-owned","cwd":dir.path()}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    // A pass follows engine updates within the watcher's active cadence (5 s).
    let observed = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let rows = service.read("analytics.recent", &json!({})).unwrap();
            if rows
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["sessionId"] == "analytics-owned" && r["status"] == "ended")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    watcher.close();
    task.await.unwrap().unwrap();
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
    engine.shutdown().await.unwrap();
    observed.expect("owned observer failed to persist terminal evidence");
    assert_eq!(
        service.read("analytics.summary", &json!({})).unwrap()["totals"]["unrecordedSessions"],
        1
    );
    let unavailable = Watcher::new(
        service.clone(),
        None,
        Arc::new(Profiles::new(dir.path().join("config"))),
        dir.path().into(),
    );
    assert!(
        unavailable
            .query("analytics.summary", json!({}))
            .await
            .is_err()
    );
    assert_eq!(
        service.read("analytics.summary", &json!({})).unwrap()["totals"]["sessions"],
        1
    );
}

#[test]
fn recomputation_replaces_old_model_slices_and_sidechains_do_not_replace_main_model() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("projects");
    let project = root.join("one");
    std::fs::create_dir_all(&project).unwrap();
    let main = project.join("session.jsonl");
    let sub = project.join("session/subagents");
    std::fs::create_dir_all(&sub).unwrap();
    let a = json!({"type":"assistant","uuid":"fallback-id","message":{"model":"claude-sonnet","usage":{"input_tokens":100,"output_tokens":10}}});
    let b = json!({"type":"assistant","message":{"id":"side","model":"claude-haiku","usage":{"input_tokens":2000,"output_tokens":20}}});
    std::fs::write(&main, a.to_string()).unwrap();
    std::fs::write(sub.join("agent.jsonl"), format!("{a}\n{b}")).unwrap();
    let service = Analytics::open(
        dir.path().join("history.sqlite"),
        Arc::new(Pricing::new(dir.path().into())),
    )
    .unwrap();
    let rows = vec![
        json!({"session_id":"session","provider":"claude","mode":"stopped","transcript_path":main}),
    ];
    let recent = service
        .observe_and_read(
            "analytics.recent",
            &json!({}),
            &rows,
            std::slice::from_ref(&root),
            1000,
        )
        .unwrap();
    assert_eq!(recent[0]["model"], "claude-sonnet");
    assert_eq!(recent[0]["peakContext"], 100);
    assert_eq!(recent[0]["inputTokens"], 2100);
    std::fs::remove_file(sub.join("agent.jsonl")).unwrap();
    std::fs::write(&main,json!({"type":"assistant","message":{"id":"new","model":"claude-opus","usage":{"input_tokens":50,"output_tokens":5}}}).to_string()).unwrap();
    let summary = service
        .observe_and_read("analytics.summary", &json!({}), &rows, &[root], 2000)
        .unwrap();
    assert_eq!(summary["byModel"].as_array().unwrap().len(), 1);
    assert_eq!(summary["byModel"][0]["key"], "claude-opus");
    assert_eq!(summary["totals"]["inputTokens"], 50);
}

#[test]
fn background_passes_skip_unchanged_rows_and_refold_growing_transcripts_at_most_every_30s() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("projects");
    let project = root.join("one");
    std::fs::create_dir_all(&project).unwrap();
    let main = project.join("live.jsonl");
    let turn = |id: &str, input: u64| {
        json!({"type":"assistant","message":{"id":id,"model":"claude-sonnet","usage":{"input_tokens":input,"output_tokens":1}}})
            .to_string()
    };
    std::fs::write(&main, turn("a", 100) + "\n").unwrap();
    let path = dir.path().join("history.sqlite");
    let service = Analytics::open(path.clone(), Arc::new(Pricing::new(dir.path().into()))).unwrap();
    let rows = vec![
        json!({"session_id":"live","provider":"claude","mode":"input","transcript_path":main}),
    ];
    let stamp = || -> String {
        rusqlite::Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT updated_at FROM session_history WHERE session_id='live'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let first = service
        .observe_in_background(
            "analytics.recent",
            &json!({}),
            &rows,
            std::slice::from_ref(&root),
            1_000,
        )
        .unwrap();
    assert_eq!(first[0]["inputTokens"], 100);
    let written = stamp();
    // Nothing changed: the row is not rewritten, so its stamp holds.
    service
        .observe_in_background(
            "analytics.recent",
            &json!({}),
            &rows,
            std::slice::from_ref(&root),
            11_000,
        )
        .unwrap();
    assert_eq!(stamp(), written);
    // The transcript grows: a background pass moments after the last fold
    // keeps the totals it has; an explicit query folds at once.
    std::fs::write(&main, turn("a", 100) + "\n" + &turn("b", 50) + "\n").unwrap();
    let held = service
        .observe_in_background(
            "analytics.recent",
            &json!({}),
            &rows,
            std::slice::from_ref(&root),
            12_000,
        )
        .unwrap();
    assert_eq!(held[0]["inputTokens"], 100);
    let now = service
        .observe_and_read("analytics.recent", &json!({}), &rows, &[root], 13_000)
        .unwrap();
    assert_eq!(now[0]["inputTokens"], 150);
}
