#![cfg(unix)]
//! What the hub does for a session is in its saved chat, as the engine keeps
//! and answers it: a board, a ticket, a pull request and the agents started
//! from it. The agents are custom (ACP) ones, so there are no model calls.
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

const AGENT: &str = r#"#!/bin/sh
while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n' "$id" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-1"}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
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
    let met = tokio::time::timeout(Duration::from_secs(30), met).await;
    assert!(met.is_ok(), "timed out: {phase}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_has_what_was_made_attached_and_started_from_it() {
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["home", "config", "project"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    let project = root.join("project");
    let agent = root.join("agent");
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = json!({
        "acp": {"agents": [{"id": "walrus", "name": "Walrus", "command": agent}]},
        "tickets": {"jira": {"site": "https://acme.atlassian.net", "projects": ["PROJ"]}},
    });
    Config::open(root.join("config/config.yaml"))
        .save(config, true)
        .unwrap();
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
    let checked = AssertUnwindSafe(check(&backend, &project))
        .catch_unwind()
        .await;
    let stopped = backend.shutdown().await;
    if let Err(panic) = checked {
        resume_unwind(panic);
    }
    stopped.unwrap();
}

async fn check(backend: &Backend, project: &Path) {
    until("the hub launches", async || {
        let health = backend.handle().health().await;
        health.is_ok_and(|health| health["launchReady"] == true)
    })
    .await;
    let address = backend.handle().ready().await.unwrap().unwrap();
    let client = Client::connect_remote(&format!("ws://{address}/bus"), "owner")
        .await
        .unwrap();
    let call = async |method: &str, params: Value| client.call(method, params).await.unwrap();
    let start = async |more: Value| {
        let mut params = json!({"cwd": project, "provider": "acp", "acpAgent": "walrus"});
        let more = more.as_object().unwrap().clone();
        params.as_object_mut().unwrap().extend(more);
        let started = client.call("launch.spawn", params).await;
        started.map(|started| started["sessionId"].as_str().unwrap().to_owned())
    };
    // The items the hub wrote, without when it did.
    let items = async |id: &str| -> Vec<Value> {
        let chat = call("sessions.conversation", json!({"sessionId": id})).await;
        let items = chat["items"].as_array().unwrap().iter();
        items
            .filter(|item| item["via"] == "hub")
            .map(|item| {
                let mut item = item.clone();
                let item_fields = item.as_object_mut().unwrap();
                assert!(item_fields.remove("timestamp").is_some());
                item_fields.remove("seq");
                item
            })
            .collect()
    };

    // A launch's tickets, one of which says only its key.
    let id = start(json!({"message": "fix the walrus", "references": [
        {"key": "PROJ-1"},
        {"url": "https://github.com/o/r/issues/2", "title": "It barks"},
        {"url": "https://docs.test/walrus"},
    ]}))
    .await
    .unwrap();
    until("the launch's tickets", async || items(&id).await.len() == 2).await;
    let mut tickets = items(&id).await;
    tickets.sort_by_key(|item| item["id"].as_str().unwrap().to_owned());
    assert_eq!(
        tickets,
        [
            json!({"kind": "ticket", "id": "acme.atlassian.net/PROJ-1", "key": "PROJ-1",
                "action": "attached", "by": {"who": "user"}, "via": "hub",
                "link": {"open": "url", "target": "https://acme.atlassian.net/browse/PROJ-1"}}),
            json!({"kind": "ticket", "id": "github.com/o/r#2", "key": "o/r#2",
                "title": "It barks", "action": "attached", "by": {"who": "user"}, "via": "hub",
                "link": {"open": "url", "target": "https://github.com/o/r/issues/2"}}),
        ]
    );

    let board = call(
        "boards.publish",
        json!({"callerSessionId": id, "title": "Load test", "kind": "report",
            "summary": "p95 by route", "html": "<p>Fast.</p>"}),
    )
    .await;
    // Twice, and one item of each.
    for _ in 0..2 {
        let ticket = "https://acme.atlassian.net/browse/PROJ-7";
        let pr = "https://git.corp.test/o/r/-/merge_requests/9";
        for (url, source) in [(ticket, "user"), (pr, "agent")] {
            let attach = json!({"sessionId": id, "url": url, "source": source, "title": "Fix"});
            call("sessions.attachReference", attach).await;
        }
    }
    // By the user, by its agent, and one that never started.
    let mine = start(json!({"parentSessionId": id, "label": "Mine"})).await;
    let theirs = json!({"parentSessionId": id, "dispatchOwnerSessionId": id,
        "message": "## Look at the tusks\nboth of them", "references": [{"key": "PROJ-1"}]});
    let (mine, theirs) = (mine.unwrap(), start(theirs).await.unwrap());
    let failed = json!({"parentSessionId": id, "label": "Failed", "acpAgent": "nobody"});
    assert!(start(failed).await.is_err());

    until("all of it", async || items(&id).await.len() == 7).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let found = items(&id).await;
    let of =
        |kind: &str| -> Vec<&Value> { found.iter().filter(|item| item["kind"] == kind).collect() };
    let page = board["id"].as_str().unwrap();
    assert_eq!(
        of("board"),
        [
            &json!({"kind": "board", "id": page, "title": "Load test", "summary": "p95 by route",
            "revision": 1, "link": {"open": "board", "target": page},
            "by": {"who": "agent"}, "via": "hub"})
        ]
    );
    assert_eq!(
        of("pull_request"),
        [
            &json!({"kind": "pull_request", "id": "git.corp.test/o/r#9", "repo": "o/r", "number": 9,
            "title": "Fix", "action": "attached", "by": {"who": "agent"}, "via": "hub",
            "link": {"open": "url", "target": "https://git.corp.test/o/r/-/merge_requests/9"}})
        ]
    );
    assert_eq!(of("ticket").len(), 3, "{found:?}");
    let agent = |id: &str, label: &str, who: &str| {
        json!({"kind": "agent", "id": id, "label": label, "provider": "acp",
            "link": {"open": "session", "target": id}, "by": {"who": who}, "via": "hub"})
    };
    assert_eq!(
        of("agent"),
        [
            &agent(&mine, "Mine", "user"),
            &agent(&theirs, "Look at the tusks", "agent")
        ]
    );
    // Its ticket is from the one that started it.
    until("the child's ticket", async || {
        items(&theirs).await.len() == 1
    })
    .await;
    assert_eq!(
        items(&theirs).await[0]["by"],
        json!({"who": "agent", "session": id})
    );

    // A session that goes on from another is not started from the chat.
    call("sessions.close", json!({"sessionId": mine})).await;
    until("it has stopped", async || {
        let row = client.call("sessions.snapshot", json!({"sessionId": mine}));
        let row = row.await;
        row.is_ok_and(|row| row["mode"] == "stopped" || row["status"] == "ended")
    })
    .await;
    let on = json!({"parentSessionId": id, "continuesFrom": mine, "message": "go on"});
    start(on).await.unwrap();
    // Nor is one that is resumed, whatever it names.
    let again = json!({"resumeSessionId": mine, "parentSessionId": id,
        "references": [{"key": "PROJ-3"}]});
    assert_eq!(start(again).await.unwrap(), mine);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(items(&id).await.len(), 7);
    assert!(items(&mine).await.is_empty());
}
