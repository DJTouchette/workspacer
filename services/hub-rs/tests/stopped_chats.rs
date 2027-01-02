#![cfg(unix)]
//! What a stopped session said, through the real bus and the embedded engine:
//! every read, find and handoff a running one has, and what it is picked up
//! with.
use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    panic::{AssertUnwindSafe, resume_unwind},
    path::Path,
    time::Duration,
};
use workspacer_hub::{Options, backend::Backend, client::Client, services::shell::config::Config};

/// Answers every prompt with one message, and edits a file when asked to.
const AGENT: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n' "$id" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-1"}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
      case "$line" in *'edit the walrus'*)
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"tool_call","toolCallId":"c1","title":"Edit walrus.txt","kind":"edit","status":"pending","rawInput":{"about":"tusks"}}}}\n'
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","content":[{"type":"diff","path":"%s/walrus.txt","oldText":"a","newText":"b"}]}}}\n' "$PWD" ;;
      esac
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"The walrus is fixed"}}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id" ;;
  esac
done
"#;

/// Answers with the number of the turn in its conversation.
const COPILOT: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  [ "$1" = --session-id ] && id=$2
  shift
done
[ -n "$id" ] || exit 1
mkdir -p "$COPILOT_HOME/session-state/$id"
echo >> "$COPILOT_HOME/session-state/$id/turns"
turn=$(grep -c '' "$COPILOT_HOME/session-state/$id/turns")
printf '{"type":"assistant.message_start","data":{"messageId":"m%s"}}\n' "$turn"
printf '{"type":"assistant.message","data":{"messageId":"m%s","content":"walrus number %s","outputTokens":5,"toolRequests":[]}}\n' "$turn" "$turn"
printf '{"type":"result","sessionId":"%s","exitCode":0,"usage":{}}\n' "$id"
"#;

async fn until(phase: &str, mut condition: impl AsyncFnMut() -> bool) {
    let met = async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(30), met)
        .await
        .is_err()
    {
        panic!("timed out: {phase}");
    }
}

/// The folders of a test, its `config`, and the agent `script` at `agent`.
fn folders(root: &Path, script: &str, config: Value) {
    for folder in ["home", "config", "project"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    let agent = root.join("agent");
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o700)).unwrap();
    Config::open(root.join("config/config.yaml"))
        .save(config, true)
        .unwrap();
}

async fn with_a_backend(root: &Path, check: impl AsyncFnOnce(&Backend)) {
    let mut options = Options::default();
    options.token = "owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.scoped_tokens = Some(root.join("config/tokens.json"));
    options.config_dir = Some(root.join("config"));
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
    // The engine is gone before the next test starts one, whatever fails here.
    let checked = async {
        until("the hub launches", async || {
            let health = backend.handle().health().await;
            health.is_ok_and(|health| health["launchReady"] == true)
        })
        .await;
        check(&backend).await;
    };
    let checked = AssertUnwindSafe(checked).catch_unwind().await;
    let stopped = backend.shutdown().await;
    if let Err(panic) = checked {
        resume_unwind(panic);
    }
    stopped.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_custom_agents_chat_is_read_found_and_handed_on() {
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let project = root.join("project");
    let walrus = json!({"id":"walrus","name":"Walrus","command":root.join("agent")});
    folders(&root, AGENT, json!({"acp":{"agents":[walrus]}}));
    let check = async |backend: &Backend| read_found_and_handed_on(backend, &project).await;
    with_a_backend(&root, check).await;
}

async fn read_found_and_handed_on(backend: &Backend, project: &Path) {
    let address = backend.handle().ready().await.unwrap().unwrap();
    let client = Client::connect_remote(&format!("ws://{address}/bus"), "owner")
        .await
        .unwrap();
    let call = async |method: &str, params: Value| client.call(method, params).await.unwrap();

    let started = call(
        "launch.spawn",
        json!({"cwd":project,"provider":"acp","acpAgent":"walrus","message":"fix the walrus"}),
    )
    .await;
    let id = started["sessionId"].as_str().unwrap();
    let named = json!({"sessionId":id});
    until("the agent answers", async || {
        let chat = call("sessions.conversation", named.clone()).await;
        chat.to_string().contains("The walrus is fixed")
    })
    .await;
    call(
        "sessions.signal",
        json!({"sessionId":id,"signal":"SIGTERM"}),
    )
    .await;
    until("it has stopped", async || {
        let row = client.call("sessions.snapshot", named.clone()).await;
        row.is_ok_and(|row| row["mode"] == "stopped" || row["status"] == "ended")
    })
    .await;

    let chat = call("sessions.conversation", named.clone()).await;
    assert!(chat.to_string().contains("The walrus is fixed"), "{chat}");
    let transcript = call("sessions.transcript", named.clone()).await;
    // The engine's own notice is told apart from what was said.
    let (notices, said): (Vec<_>, Vec<_>) = transcript["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["role"].as_str().unwrap(), &m["content"][0]))
        .partition(|(_, block)| block["notice"] == true);
    let said = said.iter().map(|(role, block)| (*role, &block["text"]));
    assert_eq!(
        said.collect::<Vec<_>>(),
        [
            ("user", &json!("fix the walrus")),
            ("assistant", &json!("The walrus is fixed")),
        ]
    );
    assert_eq!(notices.len(), 1, "{transcript}");
    let listed = call("sessions.forDirectory", json!({"cwd":project})).await;
    assert!(listed.to_string().contains(id), "{listed}");
    let found = call("sessions.search", json!({"query":"walrus is fixed"})).await;
    assert_eq!(found["results"][0]["session_id"], id, "{found}");
    // What the user asked, and what another agent did.
    let given = json!({"cwd":project,"provider":"acp","acpAgent":"walrus",
        "parentSessionId":id,"message":"count the herons"});
    let child = call("launch.spawn", given).await;
    for (query, of, kind) in [
        ("fix the walrus", id, "user"),
        (
            "count herons",
            child["sessionId"].as_str().unwrap(),
            "assistant",
        ),
    ] {
        until("it is found", async || {
            let found = call("sessions.search", json!({"query":query})).await;
            // The chat it was started from names it too.
            let mut hits = found["results"].as_array().unwrap().iter();
            let hit = hits.find(|hit| hit["session_id"] == of);
            if let Some(hit) = hit {
                let said = (&hit["kind"], &hit["opening"]);
                assert_eq!(said, (&json!(kind), &Value::Null), "{found}");
            }
            hit.is_some()
        })
        .await;
    }
    // Nothing here has a transcript an earlier chat could be read from.
    for method in ["sessions.chatImport", "sessions.importChats"] {
        let import = call(method, json!({})).await;
        assert_eq!(import["saved"], 0, "{import}");
        assert_eq!(import["summary"], "", "{import}");
    }
    let brief = call("launch.handoffBrief", named).await;
    let brief = std::fs::read_to_string(brief["path"].as_str().unwrap()).unwrap();
    assert!(brief.contains("The walrus is fixed"), "{brief}");

    // Claude's own files stay after a delete.
    let folder = claudemon::session::transcript::project_dir_name(&project.to_string_lossy());
    let files = { project.parent().unwrap() }
        .join("home/.claude/projects")
        .join(folder.unwrap());
    std::fs::create_dir_all(&files).unwrap();
    let asked = json!({"type":"user","message":{"content":"fix the walrus"}}).to_string();
    for id in [id, "from-a-terminal"] {
        std::fs::write(files.join(format!("{id}.jsonl")), &asked).unwrap();
    }
    call("sessions.forget", json!({"sessionId":id})).await;
    let listed = call("sessions.forDirectory", json!({"cwd":project})).await;
    assert!(listed.to_string().contains("from-a-terminal"), "{listed}");
    assert!(!listed.to_string().contains(id), "{listed}");

    which_files_it_changed(&client, project).await;
}

/// `sessions.changedFiles` of a running chat, and of the same one stopped.
async fn which_files_it_changed(client: &Client, project: &Path) {
    let call = async |method: &str, params: Value| client.call(method, params).await.unwrap();
    let started = call(
        "launch.spawn",
        json!({"cwd":project,"provider":"acp","acpAgent":"walrus","message":"edit the walrus"}),
    )
    .await;
    let id = &started["sessionId"];
    let named = json!({"sessionId":id});
    let is_listed = |changed: &Value| {
        let file = &changed["files"][0];
        assert!(changed["files"].as_array().unwrap().len() < 2, "{changed}");
        file["path"] == json!(project.join("walrus.txt"))
            && (&file["change"], &file["via"]) == (&json!("modified"), &json!("tool"))
    };
    until("the edit is listed", async || {
        is_listed(&call("sessions.changedFiles", named.clone()).await)
    })
    .await;
    let chat = call("sessions.conversation", named.clone()).await;
    for (part, count) in [
        (json!({"sinceSeq":0,"limit":5}), 1),
        (json!({"sinceSeq":chat["seq"]}), 0),
        (json!({"beforeSeq":1}), 0),
    ] {
        let mut of = part.clone();
        of["sessionId"] = id.clone();
        let changed = call("sessions.changedFiles", of).await;
        let files = changed["files"].as_array().unwrap();
        assert_eq!(files.len(), count, "{part}: {changed}");
    }
    call(
        "sessions.signal",
        json!({"sessionId":id,"signal":"SIGTERM"}),
    )
    .await;
    until("it has stopped", async || {
        let row = client.call("sessions.snapshot", named.clone()).await;
        row.is_ok_and(|row| row["mode"] == "stopped" || row["status"] == "ended")
    })
    .await;
    let changed = call("sessions.changedFiles", named).await;
    assert!(is_listed(&changed), "{changed}");

    for bad in [
        json!({}),
        json!({"sessionId":"../x"}),
        json!({"sessionId":id,"sinceSeq":-1}),
        json!({"sessionId":id,"limit":"many"}),
    ] {
        let reply = client.call("sessions.changedFiles", bad.clone()).await;
        assert!(reply.is_err(), "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_assistant_picks_up_a_stopped_copilot() {
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let binaries = json!({"copilot":root.join("agent")});
    folders(&root, COPILOT, json!({"agents":{"binaries":binaries}}));
    let own = json!({"id":"own","name":"Own","configDir":root.join("home/.copilot"),"provider":"copilot"});
    std::fs::write(
        root.join("config/claude-profiles.json"),
        json!({"profiles":[own]}).to_string(),
    )
    .unwrap();
    let check = async |backend: &Backend| is_picked_up(backend, &root).await;
    with_a_backend(&root, check).await;
}

async fn is_picked_up(backend: &Backend, root: &Path) {
    let client = Client::connect(&backend.handle()).await.unwrap();
    let call = async |method: &str, params: Value| client.call(method, params).await.unwrap();

    let started = call(
        "launch.spawn",
        json!({"cwd":root.join("project"),"provider":"copilot","profileId":"own","message":"fix the walrus"}),
    )
    .await;
    let id = started["sessionId"].as_str().unwrap();
    let answers = async |text: &str| {
        until(text, async || {
            let chat = call("sessions.conversation", json!({"sessionId":id})).await;
            let row = call("sessions.snapshot", json!({"sessionId":id})).await;
            chat.to_string().contains(text) && row["mode"] == "input"
        })
        .await;
    };
    answers("walrus number 1").await;
    call(
        "sessions.signal",
        json!({"sessionId":id,"signal":"SIGTERM"}),
    )
    .await;
    until("it has stopped", async || {
        let row = client
            .call("sessions.snapshot", json!({"sessionId":id}))
            .await;
        row.is_ok_and(|row| row["mode"] == "stopped" || row["status"] == "ended")
    })
    .await;

    let assistant = call("lookout.open", json!({"provider":"copilot"})).await;
    let resumed = client
        .call(
            "lookout.resume",
            json!({"callerSessionId":assistant["sessionId"],"sessionId":id,"message":"go on"}),
        )
        .await;
    assert!(resumed.is_ok(), "{resumed:?}");
    answers("walrus number 2").await;
}
