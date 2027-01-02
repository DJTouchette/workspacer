#![cfg(unix)]
//! How long chats are kept, through the real bus and the embedded engine: an
//! old chat goes to a backup and out of History, and comes back.
use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, path::Path, time::Duration};
use workspacer_hub::{Options, backend::Backend, client::Client, services::shell::config::Config};

/// Answers every prompt with one message.
const AGENT: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n' "$id" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-1"}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"The walrus is fixed"}}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id" ;;
  esac
done
"#;

async fn until(phase: &str, mut condition: impl AsyncFnMut() -> bool) {
    let met = async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(40), met)
        .await
        .is_err()
    {
        panic!("timed out: {phase}");
    }
}

async fn start(root: &Path) -> (Backend, Client) {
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
    until("the hub launches", async || {
        let health = backend.handle().health().await;
        health.is_ok_and(|health| health["launchReady"] == true)
    })
    .await;
    let address = backend.handle().ready().await.unwrap().unwrap();
    let client = Client::connect_remote(&format!("ws://{address}/bus"), "owner")
        .await
        .unwrap();
    (backend, client)
}

/// Run an agent for one turn, and stop it.
async fn talk(client: &Client, project: &Path) -> String {
    let launch = json!({"cwd":project,"provider":"acp","acpAgent":"walrus","message":"fix it"});
    let started = client.call("launch.spawn", launch).await.unwrap();
    let id = started["sessionId"].as_str().unwrap().to_owned();
    let named = json!({"sessionId":id});
    until("the agent answers", async || {
        let chat = client.call("sessions.conversation", named.clone()).await;
        chat.unwrap().to_string().contains("The walrus is fixed")
    })
    .await;
    let stop = json!({"sessionId":id,"signal":"SIGTERM"});
    client.call("sessions.signal", stop).await.unwrap();
    until("it has stopped", async || {
        let row = client.call("sessions.snapshot", named.clone()).await;
        row.is_ok_and(|row| row["mode"] == "stopped" || row["status"] == "ended")
    })
    .await;
    id
}

fn set_back(root: &Path, id: &str, days: i64) {
    let at = chrono::Utc::now().timestamp() - days * 24 * 60 * 60;
    for (db, sql, at) in [
        (
            "chats.db",
            "UPDATE chats SET created_at = ?2, updated_at = ?2 WHERE session_id = ?1",
            at * 1000,
        ),
        (
            "state.db",
            "UPDATE sessions SET created_at = ?2, last_event_at = ?2 WHERE id = ?1",
            at,
        ),
    ] {
        let conn = Connection::open(root.join(db)).unwrap();
        assert!(conn.execute(sql, params![id, at]).unwrap() > 0, "{db}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_chat_goes_to_a_backup_and_comes_back() {
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["home", "config", "project", "backups"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    let (project, backups) = (root.join("project"), root.join("backups"));
    let agent = root.join("agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = Config::open(root.join("config/config.yaml"));
    let agents = json!({"acp":{"agents":[{"id":"walrus","name":"Walrus","command":agent}]}});
    config.save(agents, true).unwrap();

    let (backend, client) = start(&root).await;
    let old = talk(&client, &project).await;
    let young = talk(&client, &project).await;
    let pinned_one = talk(&client, &project).await;
    drop(client);
    backend.shutdown().await.unwrap();
    for id in [&old, &pinned_one] {
        set_back(&root, id, 99);
    }

    let (backend, client) = start(&root).await;
    let call = async |method: &str, params: Value| client.call(method, params).await;
    let first = call("chats.retention", json!({})).await.unwrap();
    assert_eq!(
        (&first["keepDays"], &first["toolOutputDays"]),
        (&json!(0), &json!(90)),
        "{first}"
    );
    // Only the user's to change, and never by an edit of the file alone.
    let wish = json!({"keepDays":30,"toolOutputDays":0,"backupFolder":backups});
    let pinned = json!({"sessionId":pinned_one});
    call("sessionTriage.pin", pinned).await.unwrap();
    let due = async || call("chats.retentionPreview", wish.clone()).await;
    // Nothing is counted while earlier chats are looked for.
    until("it can be counted", async || match due().await {
        Ok(_) => true,
        Err(error) => {
            let error = error.to_string();
            assert!(error.starts_with("Earlier chats are still"), "{error}");
            false
        }
    })
    .await;
    let due = async || due().await.unwrap();
    until("the one that is pinned stays", async || {
        due().await["chats"] == 1
    })
    .await;
    let counts = due().await;
    assert_eq!(counts["saved"], 3, "{counts}");
    let mut change = wish.clone();
    (change["chats"], change["toolOutputs"]) = (json!(0), json!(0));
    let refused = call("chats.setRetention", change.clone()).await;
    assert!(refused.unwrap_err().to_string().contains("More would"));
    config.save(json!({"chats":wish}), true).unwrap();
    let edited = call("chats.retention", json!({})).await.unwrap();
    assert_eq!(edited["unconfirmed"], true, "{edited}");
    assert!(std::fs::read_dir(&backups).unwrap().next().is_none());

    change["chats"] = json!(1);
    let agreed = call("chats.setRetention", change).await.unwrap();
    assert_eq!(agreed["unconfirmed"], false, "{agreed}");
    let listed = async || {
        let here = json!({"cwd":project});
        call("sessions.forDirectory", here)
            .await
            .unwrap()
            .to_string()
    };
    until("the old one is gone", async || {
        !listed().await.contains(&old)
    })
    .await;
    let left = listed().await;
    assert!(
        left.contains(&young) && left.contains(&pinned_one),
        "{left}"
    );
    let found = call("sessions.search", json!({"query":"walrus is fixed"})).await;
    assert!(!found.unwrap().to_string().contains(&old));

    let file = std::fs::read_dir(&backups).unwrap().next().unwrap();
    let path = json!({"path":file.unwrap().path()});
    call("chats.importBackup", path).await.unwrap();
    until("it is back", async || listed().await.contains(&old)).await;
    let chat = call("sessions.conversation", json!({"sessionId":old})).await;
    assert!(chat.unwrap().to_string().contains("The walrus is fixed"));
    let mut told = Value::Null;
    until("it is told", async || {
        told = call("chats.retention", json!({})).await.unwrap();
        told["going"] == false && told["summary"].to_string().contains("1 chat added")
    })
    .await;
    assert!(
        told["summary"].to_string().contains("Last backup"),
        "{told}"
    );
    drop(client);
    backend.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_takes_the_saved_notes_to_another_computer() {
    let _engine = crate::ENGINE.lock().await;
    let (lost, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = |dir: &tempfile::TempDir| {
        let root = dir.path().canonicalize().unwrap();
        for folder in ["home", "config", "data", "backups"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        root
    };
    let (lost, new) = (root(&lost), root(&new));
    let note = json!({"id":"n1","key":"tone","text":"The walrus likes short answers",
        "at":1,"provider":"claude","sessionId":"s"});
    let notes = json!({"version":2,"notes":[note]}).to_string();
    std::fs::write(lost.join("data/project-memory.json"), notes).unwrap();

    let (backend, client) = start(&lost).await;
    let backups = lost.join("backups");
    let asked = json!({"folder":backups});
    // The engine may still be looking for earlier chats.
    until("it is backed up", async || {
        let _ = client.call("chats.backup", asked.clone()).await;
        let told = client.call("chats.retention", json!({})).await.unwrap();
        told["summary"].to_string().contains("1 note in")
    })
    .await;
    drop(client);
    backend.shutdown().await.unwrap();

    let files = std::fs::read_dir(&backups).unwrap().flatten();
    let file = files
        .map(|file| file.path())
        .find(|path| path.to_string_lossy().contains("workspacer-notes-"))
        .unwrap();
    let (backend, client) = start(&new).await;
    for told in ["1 note added", "0 notes added, 1 already here"] {
        let state = client
            .call("chats.importBackup", json!({"path":file}))
            .await;
        let state = state.unwrap();
        assert!(state["summary"].to_string().contains(told), "{state}");
        assert_eq!(state["going"], false);
        let list = client.call("memory.list", json!({})).await.unwrap();
        assert_eq!(list["user"].as_array().unwrap().len(), 1, "{list}");
        assert!(list.to_string().contains("walrus likes short"), "{list}");
    }
    drop(client);
    backend.shutdown().await.unwrap();
}
