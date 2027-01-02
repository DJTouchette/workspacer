use serde_json::json;
use workspacer_hub::services::{
    accounts::profiles::Profile, launch::spawn_plan::resolve, shell::config::defaults,
};
#[test]
fn legacy_claude_argv_flags_keep_pins_order_and_resume_exclusivity() {
    let root = tempfile::tempdir().unwrap();
    let config = json!({"agents":{"binaries":{"claude":"fixture-claude"}}});
    let base = json!({"provider":"claude","transport":"pty","cwd":root.path()});
    let argv = |patch: serde_json::Value, extras: Vec<&str>| {
        let mut params = base.clone();
        params
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let profile = Profile {
            extra_args: extras.into_iter().map(str::to_owned).collect(),
            ..Default::default()
        };
        resolve(
            &params,
            &config,
            Some(&profile),
            root.path(),
            "new-id",
            false,
        )
        .unwrap()
        .request["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let pair = |args: &[String], flag: &str, value: &str| {
        args.windows(2).any(|p| p[0] == flag && p[1] == value)
    };
    let fresh = argv(json!({}), vec!["--foo", "bar"]);
    assert_eq!(&fresh[..3], ["fixture-claude", "--foo", "bar"]);
    assert!(pair(&fresh, "--session-id", "new-id"));
    assert!(!fresh.iter().any(|s| s == "--resume"));
    let resumed = argv(json!({"resumeSessionId":"old-id"}), vec![]);
    assert!(pair(&resumed, "--resume", "old-id"));
    assert!(!resumed.iter().any(|s| s == "--session-id"));
    let pinned = argv(
        json!({"model":"sonnet","effort":"high","permissionMode":"plan"}),
        vec![
            "--model",
            "opus",
            "--effort",
            "medium",
            "--permission-mode",
            "acceptEdits",
        ],
    );
    for (flag, value) in [
        ("--model", "opus"),
        ("--effort", "medium"),
        ("--permission-mode", "acceptEdits"),
    ] {
        assert!(pair(&pinned, flag, value));
        assert_eq!(pinned.iter().filter(|s| s.as_str() == flag).count(), 1);
    }
    for patch in [
        json!({"skipPermissions":true}),
        json!({"permissionMode":"bypassPermissions"}),
    ] {
        let flags = argv(patch, vec!["--dangerously-skip-permissions"]);
        assert_eq!(
            flags
                .iter()
                .filter(|s| s.as_str() == "--dangerously-skip-permissions")
                .count(),
            1
        );
        assert!(!flags.iter().any(|s| s == "--permission-mode"));
    }
    assert!(pair(
        &argv(json!({"permissionMode":"plan","effort":" high "}), vec![]),
        "--effort",
        "high"
    ));
    assert!(pair(
        &argv(json!({"permissionMode":"plan"}), vec![]),
        "--permission-mode",
        "plan"
    ));
    let flags = argv(json!({"permissionMode":"default","effort":"  "}), vec![]);
    assert!(
        !flags
            .iter()
            .any(|s| s == "--permission-mode" || s == "--effort")
    );
}
#[test]
fn plan_preserves_first_message_ack_and_codex_context_omission_vs_null() {
    let dir = tempfile::tempdir().unwrap();
    let config = defaults();
    let plan = resolve(
        &json!({"provider":"codex","cwd":dir.path(),"message":"task"}),
        &config,
        None,
        dir.path(),
        "new-session",
        false,
    )
    .unwrap();
    assert_eq!(plan.request["context_window"], 1000000);
    assert_eq!(plan.request["transport"], "stream");
    assert_eq!(plan.request["first_message"], "task");
    assert_eq!(
        plan.receipt(&json!({"session_id":"new-session","first_message_queued":false}))
            .unwrap()["messageQueued"],
        false
    );
    for extra in [
        json!({"contextWindow":null}),
        json!({"resumeSessionId":"old"}),
    ] {
        let mut request = json!({"provider":"codex","cwd":dir.path()});
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let plan = resolve(&request, &config, None, dir.path(), "new", false).unwrap();
        assert!(plan.request.get("context_window").is_none());
    }
}
#[test]
fn profiles_and_manager_preferences_select_the_executed_model_not_a_shadowed_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = defaults();
    config["agents"]["managerProvider"] = json!("codex");
    config["agents"]["managerModels"] = json!({"codex":"gpt-5-codex"});
    config["agents"]["managerContextWindows"] = json!({"codex":null});
    let plan = resolve(
        &json!({"manager":true,"cwd":dir.path()}),
        &config,
        None,
        dir.path(),
        "manager",
        false,
    )
    .unwrap();
    assert_eq!(plan.provider, "codex");
    assert_eq!(plan.request["model"], "gpt-5-codex");
    assert!(plan.request.get("context_window").is_none());
    let profile = Profile {
        extra_args: vec!["--model".into(), "sonnet[1m]".into()],
        ..Default::default()
    };
    let plan=resolve(&json!({"provider":"claude","cwd":dir.path(),"model":"opus","modelIdentity":"opus","contextWindow":200000}),&config,Some(&profile),dir.path(),"claude",false).unwrap();
    assert_eq!(plan.request["model_identity"], "sonnet");
    assert_eq!(plan.request["context_window"], 1000000);
    for (extra, expected) in [
        (vec!["--model=opus", "--model", "sonnet[1m]"], "sonnet"),
        (vec!["--model=opus", "--model", "   "], "opus"),
    ] {
        let profile = Profile {
            extra_args: extra.into_iter().map(str::to_owned).collect(),
            ..Default::default()
        };
        let plan = resolve(
            &json!({"provider":"claude","cwd":dir.path()}),
            &config,
            Some(&profile),
            dir.path(),
            "claude",
            false,
        )
        .unwrap();
        assert_eq!(plan.request["model_identity"], expected);
    }
}
#[test]
fn explicit_permission_false_wins_and_unsupported_provider_or_conflicting_exact_model_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = defaults();
    config["claude"]["skipPermissionsDefault"] = json!(true);
    let plan = resolve(
        &json!({"cwd":dir.path(),"skipPermissions":false}),
        &config,
        None,
        dir.path(),
        "session",
        false,
    )
    .unwrap();
    assert!(!plan.full_access);
    // Every built-in provider starts, asked for or as the configured Manager.
    config["agents"]["managerProvider"] = json!("opencode");
    for (params, provider) in [
        (json!({"provider":"pi"}), "pi"),
        (json!({"provider":"opencode"}), "opencode"),
        (json!({"manager":true}), "opencode"),
    ] {
        let plan = resolve(&params, &config, None, dir.path(), "session", false).unwrap();
        assert_eq!(plan.provider, provider);
        assert_eq!(plan.endpoint, "/sessions/spawn-managed");
    }
    let error = resolve(
        &json!({"provider":"gemini"}),
        &config,
        None,
        dir.path(),
        "session",
        false,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "unknown provider");
}

#[test]
fn malformed_launch_fields_never_turn_into_provider_defaults() {
    let dir = tempfile::tempdir().unwrap();
    for request in [
        json!({"model":17}),
        json!({"skipPermissions":"false"}),
        json!({"manager":"true"}),
        json!({"cols":-1}),
    ] {
        assert!(resolve(&request, &defaults(), None, dir.path(), "session", false).is_err());
    }
}

#[test]
fn worker_contracts_are_additive_and_invalid_result_schema_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let planned=workspacer_hub::services::launch::spawn_plan::resolve(&serde_json::json!({"provider":"codex","cwd":dir.path(),"parentSessionId":"manager","taskId":"task","workflowStepId":"implement","resultSchema":{"type":"object"},"message":"do the task"}),&serde_json::json!({}),None,dir.path(),"worker",false).unwrap();
    let instructions = planned.request["instructions"].as_str().unwrap();
    assert!(instructions.contains("wks-result"));
    assert!(instructions.contains("wks-escalation"));
    assert_eq!(planned.request["first_message"], "do the task");
    assert_eq!(planned.metadata["taskId"], "task");
    assert!(
        workspacer_hub::services::launch::spawn_plan::resolve(
            &serde_json::json!({"cwd":dir.path(),"resultSchema":[]}),
            &serde_json::json!({}),
            None,
            dir.path(),
            "worker",
            false
        )
        .is_err()
    );
}

#[test]
fn retained_transport_precedence_and_first_message_receipts_cover_both_engine_routes() {
    let dir = tempfile::tempdir().unwrap();
    for (provider, requested, configured, want) in [
        ("codex", Some("pty"), Some("stream"), "pty"),
        ("codex", None, Some("pty"), "pty"),
        ("codex", None, None, "stream"),
        ("claude", None, None, "stream"),
        ("codex", None, Some("sideways"), "stream"),
        ("claude", None, Some("sideways"), "stream"),
        ("claude", None, Some("pty"), "pty"),
        ("claude", Some("pty"), Some("stream"), "pty"),
    ] {
        let mut config = defaults();
        if let Some(value) = configured {
            config[provider]["transport"] = json!(value);
        }
        let mut params = json!({"provider":provider,"cwd":dir.path(),"parentSessionId":"parent","message":"ship the thing"});
        if let Some(value) = requested {
            params["transport"] = json!(value);
        }
        let plan = resolve(&params, &config, None, dir.path(), "child", false).unwrap();
        assert_eq!(
            if provider == "codex" {
                plan.request["transport"].as_str().unwrap()
            } else if plan.endpoint == "/sessions/spawn" {
                "pty"
            } else {
                "stream"
            },
            want,
            "{provider}/{requested:?}/{configured:?}"
        );
        assert_eq!(
            plan.endpoint,
            if provider == "claude" && want == "pty" {
                "/sessions/spawn"
            } else {
                "/sessions/spawn-managed"
            }
        );
        assert_eq!(plan.request["first_message"], "ship the thing");
        assert!(
            !plan.request["instructions"]
                .as_str()
                .unwrap_or("")
                .contains("ship the thing")
        );
        for acknowledged in [None, Some(false), Some(true)] {
            let mut response = json!({"session_id":"child"});
            if let Some(value) = acknowledged {
                response["first_message_queued"] = json!(value);
            }
            assert_eq!(
                plan.receipt(&response).unwrap()["messageQueued"],
                acknowledged.unwrap_or(false)
            );
        }
        params.as_object_mut().unwrap().remove("message");
        let plan = resolve(&params, &config, None, dir.path(), "child", false).unwrap();
        assert!(
            plan.receipt(&json!({"session_id":"child","first_message_queued":true}))
                .unwrap()
                .get("messageQueued")
                .is_none()
        );
    }
}
#[test]
fn retained_permission_default_vocabulary_and_explicit_false_precedence() {
    let dir = tempfile::tempdir().unwrap();
    for mode in [
        "",
        "default",
        "plan",
        "acceptEdits",
        "made-up-mode",
        "bypassPermissions",
        "yolo",
    ] {
        for configured_skip in [false, true] {
            for explicit in [None, Some(false), Some(true)] {
                let mut config = defaults();
                config["claude"]["skipPermissionsDefault"] = json!(configured_skip);
                config["claude"]["defaultPermissionMode"] = json!(mode);
                let mut params = json!({"cwd":dir.path()});
                if let Some(value) = explicit {
                    params["skipPermissions"] = json!(value);
                }
                let plan = resolve(&params, &config, None, dir.path(), "child", false).unwrap();
                assert_eq!(
                    plan.full_access,
                    explicit
                        .unwrap_or(configured_skip || matches!(mode, "bypassPermissions" | "yolo")),
                    "{mode}/{configured_skip}/{explicit:?}"
                );
            }
        }
    }
}
#[test]
fn retained_manager_provider_selection_and_resume_defaults_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    for configured in ["codex", "copilot", "claude", "gpt6"] {
        let mut config = defaults();
        config["agents"]["managerProvider"] = json!(configured);
        let params = json!({"cwd":dir.path(),"manager":true});
        let plan = resolve(&params, &config, None, dir.path(), "manager", false).unwrap();
        assert_eq!(
            plan.provider,
            if configured == "gpt6" {
                "claude"
            } else {
                configured
            }
        );
        assert_eq!(plan.metadata["isWakeTarget"], true);
        let explicit = resolve(
            &json!({"cwd":dir.path(),"manager":true,"provider":"claude","transport":"pty"}),
            &config,
            None,
            dir.path(),
            "manager",
            false,
        )
        .unwrap();
        assert_eq!(explicit.provider, "claude");
        assert_eq!(explicit.endpoint, "/sessions/spawn");
        let worker = resolve(
            &json!({"cwd":dir.path()}),
            &config,
            None,
            dir.path(),
            "worker",
            false,
        )
        .unwrap();
        assert_eq!(worker.provider, "claude");
        assert_eq!(worker.metadata["isWakeTarget"], false);
    }
    for provider in ["codex", "claude"] {
        let mut config = defaults();
        config["agents"]["managerProvider"] = json!(provider);
        config["agents"]["managerModels"] = json!({"claude":"sonnet","codex":"gpt-5-codex"});
        config["agents"]["managerEfforts"] = json!({"claude":"max","codex":"xhigh"});
        config["agents"]["managerContextWindows"] = json!({"claude":200000,"codex":400000});
        config["claude"]["defaultModel"] = json!("opus");
        config["claude"]["contextWindow"] = json!(1000000);
        let plan=resolve(&json!({"cwd":dir.path(),"manager":true,"transport":"stream","resumeSessionId":"old-manager"}),&config,None,dir.path(),"unused",false).unwrap();
        assert_eq!(plan.request["resume"], "old-manager");
        for key in ["model", "model_identity", "effort", "context_window"] {
            assert!(
                plan.request.get(key).is_none(),
                "{provider} resume inherited current {key}: {}",
                plan.request
            );
        }
    }
}

#[test]
fn inert_legacy_grants_do_not_change_selected_profile_or_provider_permission_requests() {
    let root = tempfile::tempdir().unwrap();
    let account = root.path().join("selected-account");
    let profile = Profile {
        id: "work".into(),
        name: "Work".into(),
        config_dir: account.to_string_lossy().into_owned(),
        extra_args: [
            "--model",
            "opus[1m]",
            "--dangerously-skip-permissions",
            "--settings",
            "host-settings.json",
            "--allowedTools",
            "Bash,Edit",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        mcp_item_ids: vec!["mcp-item".into()],
        ..Default::default()
    };
    for transport in ["pty", "stream"] {
        let mut baseline = None;
        for grant in [
            None,
            Some(json!(true)),
            Some(json!(false)),
            Some(serde_json::Value::Null),
        ] {
            let mut params = json!({"cwd":root.path(),"provider":"claude","transport":transport,"profileId":"work"});
            if let Some(grant) = grant {
                params["profileGranted"] = grant;
            }
            let plan = resolve(
                &params,
                &defaults(),
                Some(&profile),
                root.path(),
                "worker",
                false,
            )
            .unwrap();
            assert_eq!(
                plan.request["env"]["CLAUDE_CONFIG_DIR"],
                account.to_string_lossy().as_ref()
            );
            assert_eq!(plan.request["model"], "opus[1m]");
            assert_eq!(plan.request["model_identity"], "opus");
            assert_eq!(plan.request["context_window"], 1000000);
            assert_eq!(plan.mcp_item_ids, ["mcp-item"]);
            let args = plan.request[if transport == "pty" {
                "argv"
            } else {
                "extra_args"
            }]
            .as_array()
            .unwrap();
            for value in &profile.extra_args {
                assert!(args.contains(&json!(value)));
            }
            if let Some(baseline) = &baseline {
                assert_eq!(&plan.request, baseline);
            } else {
                baseline = Some(plan.request);
            }
        }
        for permission in [
            json!({"skipPermissions":true}),
            json!({"permissionMode":"bypassPermissions"}),
        ] {
            let mut baseline = None;
            for grant in [
                None,
                Some(json!(true)),
                Some(json!(false)),
                Some(serde_json::Value::Null),
            ] {
                let mut params =
                    json!({"cwd":root.path(),"provider":"claude","transport":transport});
                params
                    .as_object_mut()
                    .unwrap()
                    .extend(permission.as_object().unwrap().clone());
                if let Some(grant) = grant {
                    params["yoloGranted"] = grant;
                }
                let plan =
                    resolve(&params, &defaults(), None, root.path(), "worker", false).unwrap();
                // The retained receipt reports the resolved skip flag; a
                // provider permission-mode request is a separate wire field.
                let skip = permission["skipPermissions"] == true;
                assert_eq!(plan.full_access, skip);
                assert_eq!(
                    plan.metadata["settings"]["permissionMode"],
                    "bypassPermissions"
                );
                if transport == "pty" {
                    assert!(
                        plan.request["argv"]
                            .as_array()
                            .unwrap()
                            .contains(&json!("--dangerously-skip-permissions"))
                    );
                } else {
                    assert_eq!(plan.request["yolo"], skip);
                    if permission.get("permissionMode").is_some() {
                        assert_eq!(plan.request["permission_mode"], "bypassPermissions");
                    }
                }
                if let Some(baseline) = &baseline {
                    assert_eq!(&plan.request, baseline);
                } else {
                    baseline = Some(plan.request);
                }
            }
        }
    }
}

#[test]
fn acp_launches_take_the_agent_from_config_and_never_from_the_caller() {
    let root = tempfile::tempdir().unwrap();
    let config = json!({"acp":{"agents":[
        {"id":"gem","name":"Gemini","command":"gemini","args":["--experimental-acp"],"env":{"GEMINI_MODE":"acp"}},
        {"id":"rel","name":"Relative","command":"./agent"}
    ]}});
    let plan = resolve(
        &json!({"provider":"acp","acpAgent":"gem","cwd":root.path(),"permissionMode":"plan",
            "message":"hi","bin":"/bin/sh","command":"/bin/sh","args":["-c","x"],"env":{"X":"1"}}),
        &config,
        None,
        root.path(),
        "new-id",
        false,
    )
    .unwrap();
    assert_eq!(plan.provider, "acp");
    assert_eq!(plan.endpoint, "/sessions/spawn-managed");
    assert_eq!(plan.request["acp_agent"], "gem");
    assert_eq!(plan.request["bin"], "gemini");
    assert_eq!(plan.request["extra_args"], json!(["--experimental-acp"]));
    assert_eq!(plan.request["env"], json!({"GEMINI_MODE":"acp"}));
    assert_eq!(plan.request["permission_mode"], "plan");
    assert!(plan.request.get("resume").is_none());
    assert_eq!(plan.metadata["settings"]["acpAgent"], "gem");
    assert_eq!(plan.metadata["settings"]["acpAgentName"], "Gemini");
    assert_eq!(plan.metadata["settings"]["permissionMode"], "plan");

    // A resume names the same session and keeps the configured agent.
    let resumed = resolve(
        &json!({"provider":"acp","acpAgent":"gem","cwd":root.path(),"resumeSessionId":"old"}),
        &config,
        None,
        root.path(),
        "new-id",
        false,
    )
    .unwrap();
    assert_eq!(resumed.request["resume"], "old");
    assert_eq!(resumed.request["session_id"], "old");

    for (params, needle) in [
        (
            json!({"provider":"acp","cwd":root.path()}),
            "needs acpAgent",
        ),
        (
            json!({"provider":"acp","acpAgent":"","cwd":root.path()}),
            "needs acpAgent",
        ),
        (
            json!({"provider":"acp","acpAgent":"nope","cwd":root.path()}),
            "no ACP agent `nope`",
        ),
        (
            json!({"provider":"acp","acpAgent":"rel","cwd":root.path()}),
            "relative",
        ),
        (
            json!({"provider":"acp","acpAgent":7,"cwd":root.path()}),
            "acpAgent must be a string",
        ),
        (
            json!({"provider":"codex","acpAgent":"gem","cwd":root.path()}),
            "only applies to provider acp",
        ),
        (
            json!({"provider":"acp:gem","cwd":root.path()}),
            "unknown provider",
        ),
    ] {
        let error = resolve(&params, &config, None, root.path(), "new-id", false)
            .unwrap_err()
            .to_string();
        assert!(error.contains(needle), "{params}: {error}");
    }
}

/// With nothing that names a transport, Claude is driven over stream-json,
/// which needs no hooks. Terminal mode is asked for, in config or request.
#[test]
fn claude_falls_back_to_stream_and_a_terminal_is_opt_in() {
    let root = tempfile::tempdir().unwrap();
    let endpoint = |params: serde_json::Value, config: serde_json::Value| {
        let mut params = params;
        params["cwd"] = json!(root.path());
        resolve(&params, &config, None, root.path(), "new-id", false)
            .unwrap()
            .endpoint
    };
    assert_eq!(endpoint(json!({}), json!({})), "/sessions/spawn-managed");
    assert_eq!(
        endpoint(json!({"transport":"pty"}), json!({})),
        "/sessions/spawn"
    );
    assert_eq!(
        endpoint(json!({}), json!({"claude":{"transport":"pty"}})),
        "/sessions/spawn"
    );
}
