#![cfg(unix)]
//! Conversation-history controls through the real bus, the embedded engine and
//! a deterministic fake Claude stream CLI (no model calls): the conversation
//! carries reasoning and user-message uuids, `sessions.compact` marks a
//! compaction boundary, `sessions.rewindFiles` returns the CLI's own verdict, and
//! `sessions.revert` is refused for Claude with the alternative named. Turn
//! checkpoints (`sessions.checkpoints`, `sessions.turnDiff`,
//! `sessions.restoreCheckpoint`) record, show and restore a turn's edit.
use claudemon::{
    child_env::SanitizeChildEnvironment,
    daemon::{ServeConfig, embedded::Options as EngineOptions},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use workspacer_hub::{Options, backend::Backend, client::Client, services::shell::config::Config};

const TEST: &str = "history_controls_reach_the_stream_cli_through_the_bus";

#[test]
fn history_controls_reach_the_stream_cli_through_the_bus() {
    if let Some(root) = std::env::var_os("WKS_HISTORY_FIXTURE") {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(PathBuf::from(root)));
        return;
    }
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("bin")).unwrap();
    std::fs::create_dir(root.path().join("home")).unwrap();
    let python = Command::new("python3")
        .args(["-I", "-S", "-c", "import sys; print(sys.executable)"])
        .scrub_host_authority()
        .output()
        .unwrap();
    assert!(python.status.success());
    let python = String::from_utf8(python.stdout).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let binary = root.path().join("bin/claude");
    std::fs::write(
        &binary,
        format!(
            "#!{}\n{}",
            python.trim(),
            include_str!("fixtures/fake_claude_history_session.py")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.process_group(0);
    let mut child = command
        .args(["--exact", &exact_name!(TEST), "--nocapture"])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.path().join("bin").display()),
        )
        .env("HOME", root.path().join("home"))
        .env("XDG_CONFIG_HOME", root.path().join("xdg"))
        .env("WKS_HISTORY_FIXTURE", root.path())
        .env("HUB_TOKEN", "fixture-owner")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(180);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "isolated history-controls fixture failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn until(phase: &str, mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("history-controls fixture timed out: {phase}"));
}

async fn start(root: &Path) -> Backend {
    let config_dir = root.join("config");
    let mut options = Options::default();
    options.token = "fixture-owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.scoped_tokens = Some(config_dir.join("tokens.json"));
    options.config_dir = Some(config_dir);
    options.data_dir = Some(root.join("data"));
    options.home_dir = Some(root.join("home"));
    let backend = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.join("state.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    until("backend-launch-ready", async || {
        backend
            .handle()
            .health()
            .await
            .is_ok_and(|health| health["launchReady"] == true)
    })
    .await;
    backend
}

async fn items(client: &Client, id: &str) -> Vec<Value> {
    client
        .call("sessions.conversation", json!({"sessionId":id}))
        .await
        .ok()
        .and_then(|v| v["items"].as_array().cloned())
        .unwrap_or_default()
}

fn received(root: &Path, id: &str) -> Vec<Value> {
    std::fs::read_to_string(root.join(format!("received-{id}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

async fn run(root: PathBuf) {
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    // As the hub names it: a Mac's temporary folder is behind a link.
    let project = std::fs::canonicalize(project).unwrap();
    // A repository, so a launch can take a worktree.
    std::fs::write(project.join("README"), "fixture\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "README"],
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::create_dir(root.join("config")).unwrap();
    Config::open(root.join("config/config.yaml"))
        .save(
            json!({
                "agents":{"binaries":{"claude":root.join("bin/claude")},"childFullAccess":true},
                "claude":{"transport":"stream","defaultModel":"sonnet"}}),
            true,
        )
        .unwrap();
    let backend = start(&root).await;
    let address = backend.handle().ready().await.unwrap().unwrap();
    let client = Client::connect_remote(&format!("ws://{address}/bus"), "fixture-owner")
        .await
        .unwrap();

    let receipt = client
        .call(
            "launch.spawn",
            json!({"cwd":project,"provider":"claude","transport":"stream","message":"hello"}),
        )
        .await
        .unwrap();
    let id = receipt["sessionId"].as_str().unwrap().to_owned();
    until("first reply", async || {
        items(&client, &id)
            .await
            .iter()
            .any(|i| i["kind"] == "assistant_text" && i["text"] == "done")
    })
    .await;
    let spawned: Value =
        serde_json::from_slice(&std::fs::read(root.join(format!("argv-{id}.json"))).unwrap())
            .unwrap();
    assert!(
        spawned["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("--replay-user-messages")),
        "{spawned}"
    );
    assert_eq!(spawned["checkpointing"], "true");

    // The user item names its message by the uuid the CLI received, once; the
    // reasoning is its own item, once.
    let conversation = items(&client, &id).await;
    let users: Vec<&Value> = conversation
        .iter()
        .filter(|i| i["kind"] == "user_message")
        .collect();
    assert_eq!(users.len(), 1, "{conversation:?}");
    // Only the kinds that were asked for, filtered by the engine.
    let page = client
        .call(
            "sessions.conversation",
            json!({"sessionId":id,"kinds":["user_message","board"],"limit":1}),
        )
        .await
        .unwrap();
    assert_eq!(page["kinds"], json!(["user_message", "board"]), "{page}");
    assert_eq!(page["items"], json!([users[0]]), "{page}");
    let uuid = users[0]["uuid"]
        .as_str()
        .expect("user item uuid")
        .to_owned();
    assert_eq!(received(&root, &id)[0]["uuid"], json!(uuid));
    let reasoning: Vec<&Value> = conversation
        .iter()
        .filter(|i| i["kind"] == "reasoning")
        .collect();
    assert_eq!(reasoning.len(), 1, "{conversation:?}");
    assert_eq!(reasoning[0]["text"], "Weighing the request.");
    assert!(
        reasoning[0]["item_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // Compact: the CLI receives `/compact <instructions>` and the boundary
    // lands on the conversation and the row.
    let compacted = client
        .call(
            "sessions.compact",
            json!({"sessionId":id,"instructions":"keep the API notes"}),
        )
        .await
        .unwrap();
    assert_eq!(compacted["ok"], true, "{compacted}");
    until("compaction boundary", async || {
        items(&client, &id).await.iter().any(|i| {
            i["kind"] == "compaction" && i["trigger"] == "manual" && i["pre_tokens"] == 25000
        })
    })
    .await;
    assert!(
        received(&root, &id)
            .iter()
            .any(|row| row["message"] == "/compact keep the API notes")
    );
    // The boundary lands in the transcript before the status that ends the
    // compaction reaches the snapshot.
    until("compaction ends", async || {
        client
            .call("sessions.snapshot", json!({"sessionId":id}))
            .await
            .unwrap()["compacting"]
            != true
    })
    .await;

    // Rewind files: the CLI's own verdict comes back either way.
    let preview = client
        .call(
            "sessions.rewindFiles",
            json!({"sessionId":id,"userMessageId":uuid,"preview":true}),
        )
        .await
        .unwrap();
    assert_eq!(
        preview["result"]["filesChanged"],
        json!(["a.txt"]),
        "{preview}"
    );
    let refused = client
        .call(
            "sessions.rewindFiles",
            json!({"sessionId":id,"userMessageId":uuid}),
        )
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("No file checkpoint"),
        "{refused}"
    );
    let rewinds: Vec<Value> = received(&root, &id)
        .into_iter()
        .filter_map(|row| row.get("rewind").cloned())
        .collect();
    assert_eq!(rewinds.len(), 2);
    assert_eq!(rewinds[0]["user_message_id"], json!(uuid));
    assert_eq!(rewinds[0]["dry_run"], true);

    // Claude does not revert turns; malformed calls never reach the engine.
    let revert = client
        .call(
            "sessions.revert",
            json!({"sessionId":id,"userMessageId":uuid}),
        )
        .await
        .unwrap_err();
    assert!(revert.to_string().contains("rewindFiles"), "{revert}");
    for (method, bad) in [
        ("sessions.rewindFiles", json!({"sessionId":id})),
        ("sessions.revert", json!({"sessionId":id})),
        (
            "sessions.rewindFiles",
            json!({"sessionId":id,"userMessageId":"../x"}),
        ),
    ] {
        assert!(client.call(method, bad).await.is_err(), "{method}");
    }

    // Fork from before the second message: a NEW session resumes the source
    // with --fork-session at the entry before that message, pinned to its
    // own id, and shows only the history before the message.
    client
        .call(
            "sessions.sendMessage",
            json!({"sessionId":id,"text":"second"}),
        )
        .await
        .unwrap();
    let mut second = String::new();
    until("second turn", async || {
        let conversation = items(&client, &id).await;
        let replied = conversation
            .iter()
            .filter(|i| i["kind"] == "assistant_text" && i["text"] == "done")
            .count()
            >= 2;
        if let Some(user) = conversation
            .iter()
            .find(|i| i["kind"] == "user_message" && i["text"] == "second")
        {
            second = user["uuid"].as_str().unwrap_or_default().to_owned();
        }
        replied && !second.is_empty()
    })
    .await;
    let forked = client
        .call(
            "launch.fork",
            json!({"sessionId":id,"atMessageId":second,"label":"forked"}),
        )
        .await
        .unwrap();
    let fork_id = forked["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(fork_id, id);
    until("fork started", async || {
        root.join(format!("argv-{fork_id}.json")).exists()
    })
    .await;
    let spawned: Value =
        serde_json::from_slice(&std::fs::read(root.join(format!("argv-{fork_id}.json"))).unwrap())
            .unwrap();
    let argv: Vec<&str> = spawned["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let joined = argv.join(" ");
    // The entry just before "second" in the source chain: the `/compact`
    // message (a compaction turn has no assistant row in the fake).
    let sent: Vec<Value> = received(&root, &id)
        .into_iter()
        .filter(|row| row.get("message").is_some())
        .collect();
    let at = sent
        .iter()
        .position(|row| row["message"] == "second")
        .unwrap();
    assert_eq!(sent[at - 1]["message"], "/compact keep the API notes");
    let before = sent[at - 1]["uuid"].as_str().unwrap().to_owned();
    assert!(
        joined.contains(&format!(
            "--resume {id} --fork-session --session-id {fork_id} --resume-session-at {before}"
        )),
        "{joined}"
    );
    let seeded = items(&client, &fork_id).await;
    assert!(
        seeded
            .iter()
            .any(|i| i["kind"] == "assistant_text" && i["text"] == "done"),
        "{seeded:?}"
    );
    assert!(
        !seeded.iter().any(|i| i["text"] == "second"),
        "the forked-away message is not shown: {seeded:?}"
    );
    let row = client
        .call("sessions.snapshot", json!({"sessionId":fork_id}))
        .await
        .unwrap();
    assert_eq!(row["label"], "forked", "{row}");
    // Unknown sources and malformed ids are refused before any launch.
    for bad in [
        json!({"sessionId":"never-launched"}),
        json!({"sessionId":"../x"}),
        json!({"sessionId":id,"atMessageId":"a b"}),
        json!({}),
    ] {
        assert!(
            client.call("launch.fork", bad.clone()).await.is_err(),
            "{bad}"
        );
    }

    turn_checkpoints(&client, &project, &id).await;
    files_of_an_old_chat(&client, &root, &project).await;

    // A fork is never more permissive than its source.
    // (a) A plan-mode source in a worktree: plan-mode fork, run in the same
    //     worktree, routed and recorded against the source's PROJECT.
    let planned = client
        .call(
            "launch.spawn",
            json!({"cwd":project,"provider":"claude","transport":"stream",
                   "permissionMode":"plan","worktree":true,"message":"plan it"}),
        )
        .await
        .unwrap();
    let planned_id = planned["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(planned["worktree"]["allocated"], true, "{planned}");
    let worktree = planned["worktree"]["executionCwd"]
        .as_str()
        .unwrap()
        .to_owned();
    let fork = spawn_and_fork(&client, &root, &planned_id).await;
    assert!(
        fork.argv.contains("--permission-mode plan"),
        "{}",
        fork.argv
    );
    let journal = launch(&root, &fork.id);
    assert_eq!(journal["cwd"], json!(worktree));
    assert_eq!(
        journal["metadata"]["projectCwd"],
        launch(&root, &planned_id)["metadata"]["projectCwd"]
    );
    assert_ne!(journal["metadata"]["projectCwd"], json!(worktree));
    assert_eq!(journal["metadata"]["settings"]["permissionMode"], "plan");

    // (b) A bypass source, and (c) a child of a local session (which
    //     childFullAccess grants full access): their forks are not bypassed.
    for source in [
        json!({"cwd":project,"provider":"claude","transport":"stream",
               "skipPermissions":true,"message":"bypassed"}),
        json!({"cwd":project,"provider":"claude","transport":"stream",
               "parentSessionId":id,"message":"child"}),
    ] {
        let receipt = client.call("launch.spawn", source.clone()).await.unwrap();
        let source_id = receipt["sessionId"].as_str().unwrap().to_owned();
        let source_argv = argv_of(&root, &source_id).await;
        assert!(
            source_argv.contains("--dangerously-skip-permissions"),
            "the source itself is bypassed: {source_argv}"
        );
        let fork = spawn_and_fork(&client, &root, &source_id).await;
        assert!(
            !fork.argv.contains("--dangerously-skip-permissions"),
            "{}",
            fork.argv
        );
        assert!(
            fork.argv.contains("--permission-mode default"),
            "{}",
            fork.argv
        );
        assert_eq!(
            launch(&root, &fork.id)["metadata"]["settings"]["bypassAvailable"],
            false
        );
    }

    // A message the engine refuses carries a typed refusal through the bus,
    // which a client acts on instead of the wording: `gone` for a session
    // the engine does not hold (one it let go a week after it stopped),
    // `ended` for one that stopped (ended on purpose, so not resumed here).
    let code = |error: &anyhow::Error| {
        workspacer_kernel::Refusal::of(error.as_ref()).map(|refusal| refusal.code.clone())
    };
    let gone = client
        .call(
            "sessions.sendMessage",
            json!({"sessionId":"never-held-0001","text":"hello"}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        code(&gone).as_deref(),
        Some(workspacer_kernel::refusal::GONE),
        "{gone:#}"
    );
    client
        .call(
            "sessions.signal",
            json!({"sessionId":id,"signal":"SIGTERM"}),
        )
        .await
        .unwrap();
    until("the session ended", async || {
        client
            .call("sessions.snapshots", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["sessionId"] == json!(id) && row["mode"] == "stopped")
    })
    .await;
    let ended = client
        .call(
            "sessions.sendMessage",
            json!({"sessionId":id,"text":"once more"}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        code(&ended).as_deref(),
        Some(workspacer_kernel::refusal::ENDED),
        "{ended:#}"
    );
    // (Its driver gone, or its row stopped: 410 or 409, `ended` either way.)
    assert!(
        ended
            .to_string()
            .starts_with("message delivery rejected: daemon returned 4"),
        "the engine's words still read the same: {ended}"
    );
    drop(client);
    backend.shutdown().await.unwrap();
}

/// A chat that Claude alone wrote down has no items for files: its saved tool
/// calls say what was changed in it.
async fn files_of_an_old_chat(client: &Client, root: &Path, project: &Path) {
    let call = async |method: &str, params: Value| client.call(method, params).await.unwrap();
    let id = "0197a1b2-0000-7000-8000-00000000000a";
    let path = |name: &str| json!(project.join(name));
    let used = |id: &str, name: &str, input: Value| {
        let call = json!({"type":"tool_use","id":id,"name":name,"input":input});
        json!({"type":"assistant","message":{"id":id,"role":"assistant","content":[call]}})
    };
    let gave = |id: &str, text: &str, failed: bool| {
        let gave = json!({"type":"tool_result","tool_use_id":id,"content":text,"is_error":failed});
        json!({"type":"user","message":{"role":"user","content":[gave]}})
    };
    let edit = json!({"file_path":path("no.md"),"old_string":"a","new_string":"b"});
    let rows = [
        json!({"type":"user","message":{"role":"user","content":"write about herons"}}),
        used(
            "t1",
            "Write",
            json!({"file_path":path("herons.md"),"content":"grey"}),
        ),
        gave("t1", "File created successfully", false),
        used("t2", "Edit", edit),
        gave("t2", "String to replace not found", true),
        used("t3", "Read", json!({"file_path":path("read.md")})),
        gave("t3", "text", false),
    ];
    let rows = { rows.into_iter().enumerate() }.map(|(nth, mut row)| {
        row["uuid"] = json!(format!("row-{nth}"));
        row["parentUuid"] = json!(nth.checked_sub(1).map(|nth| format!("row-{nth}")));
        row["sessionId"] = json!(id);
        row["cwd"] = json!(project);
        row["timestamp"] = json!(format!("2026-10-07T10:00:0{nth}Z"));
        format!("{row}\n")
    });
    let folder = claudemon::session::transcript::project_dir_name(&project.to_string_lossy());
    let files = root.join("home/.claude/projects").join(folder.unwrap());
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join(format!("{id}.jsonl")), rows.collect::<String>()).unwrap();
    let copy = call(
        "launch.continueOutside",
        json!({"provider":"claude","id":id}),
    )
    .await;
    until("the old chat's file is listed", async || {
        let named = json!({"sessionId":copy["sessionId"]});
        let changed = call("sessions.changedFiles", named).await;
        let files = changed["files"].as_array().unwrap();
        if let Some(file) = files.first() {
            assert_eq!(files.len(), 1, "{changed}");
            assert_eq!(file["path"], path("herons.md"), "{changed}");
            assert_eq!(file["change"], "added", "{changed}");
            assert_eq!(file["via"], "tool", "{changed}");
        }
        !files.is_empty()
    })
    .await;
}

/// Turn checkpoints through the bus and the embedded engine: a turn that
/// writes a file is listed with its count, `sessions.turnDiff` shows it, and
/// `sessions.restoreCheckpoint` previews by default, applies, and undoes.
async fn turn_checkpoints(client: &Client, project: &Path, id: &str) {
    // An earlier turn's capture still running past `start_late` would have the
    // engine skip this turn's start snapshot, and the turn with it.
    until("earlier checkpoints settled", async || {
        client
            .call("sessions.checkpoints", json!({"sessionId":id}))
            .await
            .is_ok_and(|list| list["working"] == false)
    })
    .await;
    client
        .call(
            "sessions.sendMessage",
            json!({"sessionId":id,"text":"write notes.txt"}),
        )
        .await
        .unwrap();
    let mut turn = 0;
    until("turn checkpoint recorded", async || {
        let list = client
            .call("sessions.checkpoints", json!({"sessionId":id}))
            .await
            .unwrap();
        if list["working"] != false {
            return false;
        }
        match list["turns"]
            .as_array()
            .and_then(|turns| turns.iter().max_by_key(|t| t["turn"].as_u64()))
        {
            Some(last) if last["files"].as_u64() >= Some(1) => {
                turn = last["turn"].as_u64().unwrap();
                true
            }
            _ => false,
        }
    })
    .await;
    let diff = client
        .call("sessions.turnDiff", json!({"sessionId":id,"turn":turn}))
        .await
        .unwrap();
    assert!(
        diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "notes.txt"),
        "{diff}"
    );
    assert!(
        diff["patch"]
            .as_str()
            .unwrap()
            .contains("+written by the agent"),
        "{diff}"
    );
    // No tool call named the file: the folder did.
    until("the file is in the chat", async || {
        let changed = client
            .call("sessions.changedFiles", json!({"sessionId":id}))
            .await
            .unwrap();
        let mut files = changed["files"].as_array().unwrap().iter();
        files.any(|file| {
            file["path"] == json!(project.join("notes.txt"))
                && (&file["change"], &file["via"]) == (&json!("added"), &json!("folder"))
        })
    })
    .await;
    let notes = project.join("notes.txt");
    let preview = client
        .call(
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"turn":turn}),
        )
        .await
        .unwrap();
    assert_eq!(preview["applied"], false, "previews by default: {preview}");
    assert!(
        preview["delete"]
            .as_array()
            .unwrap()
            .contains(&json!("notes.txt")),
        "{preview}"
    );
    assert!(notes.exists());
    let tree = preview["previewTree"].as_str().unwrap().to_owned();
    std::fs::write(project.join("later.txt"), "written after the preview\n").unwrap();
    let stale = client
        .call(
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"turn":turn,"preview":false,"previewTree":tree}),
        )
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("since the preview"), "{stale}");
    assert!(notes.exists(), "a stale confirm changes nothing");
    std::fs::remove_file(project.join("later.txt")).unwrap();
    let preview = client
        .call(
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"turn":turn}),
        )
        .await
        .unwrap();
    let applied = client
        .call(
            "sessions.restoreCheckpoint",
            json!({
                "sessionId":id,"turn":turn,"preview":false,
                "previewTree":preview["previewTree"]
            }),
        )
        .await
        .unwrap();
    assert_eq!(applied["applied"], true, "{applied}");
    assert!(!notes.exists(), "the turn's new file is gone");
    let undo = applied["undo"].as_str().unwrap().to_owned();
    let preview = client
        .call(
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"undo":undo}),
        )
        .await
        .unwrap();
    client
        .call(
            "sessions.restoreCheckpoint",
            json!({
                "sessionId":id,"undo":undo,"preview":false,
                "previewTree":preview["previewTree"]
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap(),
        "written by the agent\n",
        "Undo put it back"
    );
    let missing = client
        .call("sessions.turnDiff", json!({"sessionId":id,"turn":9999}))
        .await
        .unwrap_err();
    assert!(
        !missing.to_string().contains("daemon returned"),
        "{missing}"
    );
    for (method, bad) in [
        ("sessions.turnDiff", json!({"sessionId":id})),
        ("sessions.turnDiff", json!({"sessionId":id,"turn":-1})),
        ("sessions.turnDiff", json!({"sessionId":"../x","turn":1})),
        ("sessions.restoreCheckpoint", json!({"sessionId":id})),
        (
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"turn":turn,"undo":undo}),
        ),
        (
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"undo":"../x"}),
        ),
        (
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"turn":turn,"preview":"no"}),
        ),
        (
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"turn":turn,"preview":false}),
        ),
        (
            "sessions.restoreCheckpoint",
            json!({"sessionId":id,"turn":turn,"preview":false,"previewTree":"../x"}),
        ),
        ("sessions.checkpoints", json!({"sessionId":"a/b"})),
    ] {
        assert!(
            client.call(method, bad.clone()).await.is_err(),
            "{method} {bad}"
        );
    }
    assert!(notes.exists(), "no refused call touched the work tree");
}

struct Forked {
    id: String,
    argv: String,
}

async fn argv_of(root: &Path, id: &str) -> String {
    let file = root.join(format!("argv-{id}.json"));
    until("launch argv", async || file.exists()).await;
    let spawned: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    spawned["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Wait for `source`'s first reply, fork the whole conversation, and return
/// the fork's id and launch argv.
async fn spawn_and_fork(client: &Client, root: &Path, source: &str) -> Forked {
    until("source reply", async || {
        items(client, source)
            .await
            .iter()
            .any(|i| i["kind"] == "assistant_text" && i["text"] == "done")
    })
    .await;
    let forked = client
        .call("launch.fork", json!({"sessionId":source}))
        .await
        .unwrap();
    let id = forked["sessionId"].as_str().unwrap().to_owned();
    let argv = argv_of(root, &id).await;
    Forked { id, argv }
}

/// One session's record in the hub's launch journal.
fn launch(root: &Path, id: &str) -> Value {
    let journal: Value =
        serde_json::from_slice(&std::fs::read(root.join("data/agent-launches.json")).unwrap())
            .unwrap();
    journal
        .get(id)
        .or_else(|| journal.get("rows").and_then(|rows| rows.get(id)))
        .cloned()
        .unwrap_or_else(|| panic!("no launch record for {id}: {journal}"))
}
