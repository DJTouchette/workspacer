use serde_json::{Value, json};
use workspacer_hub::{model_selection::foreign_manager_model, services::launch::models::catalog};
#[test]
fn claude_model_catalog_matches_shared_contract() {
    #[path = "support/sweepguard.rs"]
    mod sweepguard;
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/claude-model-catalog-cases.json"
    ))
    .unwrap();
    let mut tally = sweepguard::Tally::default();
    for case in fixture["cases"].as_array().unwrap() {
        let mut live: Vec<_> = case["live"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        // Alias runs are live sessions too: each adds its model to `live`.
        let runs: Vec<(String, String)> = case["aliasRuns"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|run| {
                (
                    run["alias"].as_str().unwrap().to_owned(),
                    run["model"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        live.extend(runs.iter().map(|(_, model)| model.clone()));
        tally.ran("other");
        assert_eq!(
            catalog(&case["config"], &live, &runs),
            case["expected"],
            "{}",
            case["name"]
        );
    }
    tally.require_every("Claude model catalog", 8).unwrap();
}

#[test]
fn provider_detection_and_spawn_override_are_isolated_from_parent_environment() {
    use workspacer_hub::services::launch::models::{check_all, resolve_spawn_binary};
    if std::env::var("WKS_PROVIDER_PARITY_CHILD").as_deref() == Ok("1") {
        let root = std::path::PathBuf::from(std::env::var_os("WKS_PROVIDER_PARITY_ROOT").unwrap());
        let rows = check_all(&json!({}));
        assert_eq!(rows.as_array().unwrap().len(), 6);
        for row in rows.as_array().unwrap() {
            match row["provider"].as_str().unwrap() {
                "codex" => {
                    assert_eq!(row["found"], true);
                    assert_eq!(row["resolvedPath"], json!(root.join("codex")));
                    assert_eq!(row["source"], "path");
                }
                // The checkAll row is the SPAWN resolution: the environment
                // tier chose a launcher that is not a file here.
                "claude" => {
                    assert_eq!(row["source"], "environment");
                    assert_eq!(row["found"], false);
                    assert!(row["resolvedPath"].is_null());
                }
                // WKS_PI_BIN names an existing file: Settings must show and
                // update exactly what a pi spawn runs.
                "pi" => {
                    assert_eq!(row["source"], "environment");
                    assert_eq!(row["found"], true);
                    assert_eq!(row["resolvedPath"], json!(root.join("codex")));
                    assert_eq!(
                        resolve_spawn_binary("pi", &json!({})),
                        root.join("codex").to_string_lossy()
                    );
                }
                _ => {
                    assert_eq!(row["found"], false);
                    assert!(row.get("resolvedPath").unwrap().is_null());
                    assert_eq!(row["source"], "missing");
                }
            }
        }
        assert_eq!(resolve_spawn_binary("claude", &json!({})), "escaped claude");
        assert_eq!(resolve_spawn_binary("copilot", &json!({})), "copilot");
        // A home-relative override runs, and reports, the expanded file.
        let tilde = json!({"agents":{"binaries":{"codex":" ~/codex "}}});
        assert_eq!(
            resolve_spawn_binary("codex", &tilde),
            root.join("codex").to_string_lossy()
        );
        let rows = check_all(&tilde);
        assert_eq!(rows[1]["provider"], "codex");
        assert_eq!(rows[1]["source"], "override");
        assert_eq!(rows[1]["customBin"], "~/codex");
        assert_eq!(rows[1]["resolvedPath"], json!(root.join("codex")));
        let config = json!({"agents":{"binaries":{"claude":" configured claude ","pi":root.join("codex"),"opencode":root}}});
        assert_eq!(resolve_spawn_binary("claude", &config), "configured claude");
        let rows = check_all(&config);
        // Rows: claude, codex, antigravity, copilot, opencode, pi.
        assert_eq!(rows[5]["provider"], "pi");
        assert_eq!(rows[5]["found"], true);
        assert_eq!(rows[5]["resolvedPath"], json!(root.join("codex")));
        assert_eq!(rows[4]["provider"], "opencode");
        assert_eq!(rows[4]["found"], false);
        assert!(rows[4]["resolvedPath"].is_null());
        let plan = workspacer_hub::services::launch::spawn_plan::resolve(
            &json!({"provider":"claude","transport":"pty","cwd":root}),
            &json!({}),
            None,
            &root,
            "fixture",
            false,
        )
        .unwrap();
        assert_eq!(plan.request["argv"][0], "escaped claude");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("codex"), "fixture, never executed").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &exact_name!(
                "provider_detection_and_spawn_override_are_isolated_from_parent_environment"
            ),
            "--nocapture",
        ])
        .env("WKS_PROVIDER_PARITY_CHILD", "1")
        .env("WKS_PROVIDER_PARITY_ROOT", root.path())
        .env("PATH", root.path())
        .env("WKS_CLAUDE_BIN", " escaped claude ")
        .env("WKS_PI_BIN", root.path().join("codex"))
        // `~/` is the platform's home variable (`USERPROFILE` on Windows).
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn provider_rpc_refuses_bad_admission_and_reports_missing_engine() {
    let root = tempfile::tempdir().unwrap();
    let mut options = workspacer_hub::Options::default();
    options.home_dir = Some(root.path().into());
    options.config_dir = Some(root.path().join("config"));
    let hub = workspacer_hub::Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = workspacer_hub::client::Client::connect(&hub.handle())
        .await
        .unwrap();
    for provider in ["codex", "copilot", "opencode", "pi"] {
        let error = client
            .call(
                "launch.models",
                json!({"provider":provider,"cwd":root.path()}),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no execution engine"), "{error}");
    }
    for params in [
        json!({"provider":"bogus","cwd":root.path()}),
        json!({"provider":"codex"}),
        json!({"provider":"codex","cwd":"relative"}),
    ] {
        assert!(client.call("launch.models", params).await.is_err());
    }
    // Claude, named or not, answers its alias catalog without the engine.
    for params in [json!({}), json!({"provider":"claude","cwd":root.path()})] {
        let catalog = client.call("launch.models", params).await.unwrap();
        assert!(catalog["aliases"].is_array(), "{catalog}");
    }
    client.close();
    hub.shutdown().unwrap();
}
#[test]
fn manager_model_vocabulary_ownership_matches_shared_contract() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/model-vocabulary-ownership-cases.json"
    ))
    .unwrap();
    assert!(fixture["ownershipCases"].as_array().unwrap().len() >= 20);
    for case in fixture["ownershipCases"].as_array().unwrap() {
        for provider in ["claude", "codex", "copilot", "opencode", "pi"] {
            let owners = case["owners"].as_array().unwrap();
            let expected = !owners.is_empty() && !owners.iter().any(|v| v == provider);
            assert_eq!(
                foreign_manager_model(provider, case["model"].as_str().unwrap()),
                expected,
                "{}: {provider}",
                case["name"]
            );
        }
    }
}

#[test]
fn context_without_a_claude_manager_model_is_refused_or_pruned_on_read() {
    use workspacer_hub::model_selection::manager_preferences;
    for models in [Value::Null, json!({"claude":""})] {
        let input = json!({"managerModels":models,"managerContextWindows":{"claude":1000000,"codex":272000}});
        assert!(
            manager_preferences(&input, true)
                .unwrap_err()
                .to_string()
                .starts_with("invalid-context-window")
        );
        let loaded = manager_preferences(&input, false).unwrap();
        assert!(loaded["managerContextWindows"].get("claude").is_none());
        assert_eq!(loaded["managerContextWindows"]["codex"], 272000);
    }
    let nullable = json!({"managerContextWindows":{"claude":null}});
    for strict in [false, true] {
        assert_eq!(
            manager_preferences(&nullable, strict).unwrap()["managerContextWindows"].get("claude"),
            Some(&Value::Null)
        );
    }
    for provider in ["copilot", "unknown"] {
        let input = json!({"managerContextWindows":{provider:1000000}});
        assert!(
            manager_preferences(&input, true)
                .unwrap_err()
                .to_string()
                .starts_with("unsupported-context-window")
        );
        assert_eq!(
            manager_preferences(&input, false).unwrap()["managerContextWindows"],
            json!({})
        );
    }
}

#[test]
fn model_selection_is_idempotent_and_fresh_context_defaults_never_rewrite_resume() {
    use workspacer_hub::model_selection::{
        DEFAULT_CODEX_CONTEXT_WINDOW, context_for_new_spawn, normalize_model_selection,
    };
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/model-context-windows.json"
    ))
    .unwrap();
    let defaults = fixture["providerContextDefaults"].as_array().unwrap();
    assert_eq!(defaults.len(), 1);
    assert_eq!(defaults[0]["provider"], "codex");
    assert_eq!(
        defaults[0]["freshContextWindow"],
        DEFAULT_CODEX_CONTEXT_WINDOW
    );
    assert_eq!(
        context_for_new_spawn(" CoDeX ", None, false),
        Some(DEFAULT_CODEX_CONTEXT_WINDOW)
    );
    assert_eq!(context_for_new_spawn("codex", None, true), None);
    assert_eq!(
        context_for_new_spawn("codex", Some(272000), false),
        Some(272000)
    );
    assert_eq!(
        context_for_new_spawn("codex", Some(272000), true),
        Some(272000)
    );
    assert_eq!(context_for_new_spawn("claude", None, false), None);
    let cases = fixture["selectionCases"].as_array().unwrap();
    assert!(cases.len() >= 10);
    let mut successful = 0;
    for case in cases.iter().filter(|case| case["error"].is_null()) {
        let once = normalize_model_selection(
            case["model"].as_str().unwrap(),
            case["contextWindow"].as_u64(),
        )
        .unwrap();
        assert!(!once.model.to_lowercase().ends_with("[1m]"));
        assert!(!once.model.to_lowercase().ends_with("-1m"));
        let twice = normalize_model_selection(&once.model, once.context_window).unwrap();
        assert_eq!(once.model, twice.model);
        assert_eq!(once.context_window, twice.context_window);
        successful += 1;
    }
    assert!(
        successful > 0,
        "no successful selection exercised idempotence"
    );
}

/// The login's own list (Claude Code's `initialize` models) leads the
/// catalog with the CLI's names; the built-in aliases follow so `[1m]`
/// variants survive; the CLI's `default` row and empty values are dropped.
#[test]
fn claude_cli_models_lead_the_catalog_with_their_own_names() {
    use workspacer_hub::services::launch::models::with_cli_models;
    let base = catalog(&json!({}), &[], &[]);
    let builtin = base["aliases"].as_array().unwrap().len();
    let cli = [
        json!({"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)"}),
        json!({"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5","description":"Best for everyday, complex tasks"}),
        json!({"value":"claude-mythos-1","resolvedModel":"claude-mythos-1","displayName":"Mythos [CVE]","description":"Security research"}),
        json!({"value":"claude-opus-4-8","displayName":"Opus 4.8","overflow":true}),
        json!({"value":"  ","displayName":"blank"}),
    ];
    let merged = with_cli_models(base.clone(), &cli);
    let rows = merged["aliases"].as_array().unwrap();
    assert_eq!(rows.len(), 3 + builtin);
    let models: Vec<_> = rows[..3]
        .iter()
        .map(|r| r["model"].as_str().unwrap())
        .collect();
    assert_eq!(models, ["opus", "claude-mythos-1", "claude-opus-4-8"]);
    assert_eq!(rows[1]["displayName"], "Mythos [CVE]");
    assert_eq!(rows[1]["value"], "claude-mythos-1");
    assert_eq!(rows[1]["description"], "Security research");
    assert_eq!(rows[1]["source"], "cli");
    // Mythos carries 1M inherently; its window comes from the shared table.
    assert_eq!(rows[1]["contextWindow"], 1_000_000);
    assert_eq!(rows[2]["overflow"], true);
    assert_eq!(&rows[3..], base["aliases"].as_array().unwrap().as_slice());
    // Everything but the rows is the catalog it was given.
    assert_eq!(merged["defaultModel"], base["defaultModel"]);
    // No usable CLI rows: the catalog is untouched.
    assert_eq!(with_cli_models(base.clone(), &cli[..1]), base);
    assert_eq!(with_cli_models(base.clone(), &[]), base);
}
