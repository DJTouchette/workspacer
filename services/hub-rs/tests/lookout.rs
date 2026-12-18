//! The Lookout over the real bus. These tests have no engine to launch a
//! Lookout session with, so they record one by seeding `lookout.json` in
//! the data directory and restarting the hub, as `lookout.open` would
//! leave it. The fleet events are logged from published session snapshots
//! whether or not a Lookout is open, and name their lineage root.
use serde_json::{Value, json};
use std::time::Duration;
use workspacer_hub::{Hub, Options, client::Client, protocol::Event};

fn options(dir: &std::path::Path) -> Options {
    let mut options = Options::default();
    options.data_dir = Some(dir.join("hub"));
    options.config_dir = Some(dir.join("config"));
    options
}

fn snapshot(row: Value) -> Event {
    Event::new("sessions.snapshot", "brain", row)
}

fn row(id: &str, parent: Option<&str>, mode: &str) -> Value {
    let mut row = json!({
        "sessionId": id,
        "session_id": id,
        "mode": mode,
        "status": "active",
        "label": id,
        "startedAt": chrono::Utc::now().to_rfc3339(),
    });
    if let Some(parent) = parent {
        row["parentSessionId"] = json!(parent);
    }
    row
}

async fn shutdown(hub: Hub) {
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn events_name_their_root_and_only_the_lookout_keeps_notes() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let client = Client::connect(&handle).await.unwrap();
    let status = client.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["state"], "off");
    assert!(status.get("sessionId").is_none());

    // With no Lookout open the hub still keeps the log: a worker under a
    // root finishes a turn and then asks for approval.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for (id, parent, mode) in [
                ("root", None, "responding"),
                ("worker", Some("root"), "responding"),
                ("worker", Some("root"), "input"),
            ] {
                handle
                    .publish_wait(snapshot(row(id, parent, mode)))
                    .await
                    .unwrap();
            }
            let mut blocked = row("worker", Some("root"), "approval");
            blocked["pendingApproval"] = json!({"toolName": "Bash"});
            handle.publish_wait(snapshot(blocked)).await.unwrap();
            let briefing = client.call("lookout.briefing", json!({})).await.unwrap();
            let kinds: Vec<&str> = briefing["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["sessionId"] == "worker")
                .filter_map(|e| e["kind"].as_str())
                .collect();
            if kinds.contains(&"finished") && kinds.contains(&"needsYou") {
                return;
            }
            // The observer subscribes after `ready()`: send the turn again.
            handle
                .publish_wait(snapshot(row("worker", Some("root"), "input")))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    // Let the observer finish any repeated turn before reading the log.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let briefing = client.call("lookout.briefing", json!({})).await.unwrap();
    assert!(!briefing["events"].as_array().unwrap().is_empty());
    for event in briefing["events"].as_array().unwrap() {
        assert_eq!(event["rootId"], "root", "{event}");
    }
    let lineages = briefing["lineages"].as_array().unwrap();
    assert_eq!(lineages.len(), 1);
    assert_eq!(lineages[0]["rootId"], "root");
    let seq = briefing["seq"].as_i64().unwrap();
    assert!(seq > 0);
    let later = client
        .call("lookout.briefing", json!({"sinceSeq": seq}))
        .await
        .unwrap();
    assert_eq!(later["events"], json!([]));

    // Nobody may keep notes or receive tells without a Lookout.
    let refused = client
        .call(
            "lookout.note",
            json!({"kind": "fact", "text": "x", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap_err();
    assert!(format!("{refused:#}").contains("no Lookout"), "{refused:#}");
    let refused = client
        .call("lookout.tell", json!({"text": "hello"}))
        .await
        .unwrap_err();
    assert!(format!("{refused:#}").contains("no Lookout"), "{refused:#}");
    client.close();
    shutdown(hub).await;

    // Record a Lookout as `lookout.open` would, and start again.
    std::fs::write(
        dir.path().join("hub").join("lookout.json"),
        json!({"sessionId": "lookout-1", "provider": "claude", "openedAt": 1, "lastSeq": 0, "credits": 0})
            .to_string(),
    )
    .unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let client = Client::connect(&handle).await.unwrap();
    let status = client.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["sessionId"], "lookout-1");
    assert_eq!(status["provider"], "claude");
    assert_eq!(status["state"], "noticing");
    assert!(status["unread"].as_u64().unwrap() >= 2);
    // The log survived the restart.
    let after = client.call("lookout.briefing", json!({})).await.unwrap();
    assert_eq!(after["seq"], seq, "{after:#}");

    // Notes answer only the Lookout's own session.
    let refused = client
        .call(
            "lookout.note",
            json!({"kind": "fact", "text": "x", "callerSessionId": "worker"}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("only the current Lookout"),
        "{refused:#}"
    );
    let noted = client
        .call(
            "lookout.note",
            json!({"kind": "preference", "text": "The user reviews diffs before merging", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap();
    assert_eq!(noted["note"]["by"]["sessionId"], "lookout-1");
    let recalled = client
        .call(
            "lookout.recall",
            json!({"topic": "diffs", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap();
    assert_eq!(recalled["notes"].as_array().unwrap().len(), 1);
    // A Peer-style question is answered model-free, grouped by lineage.
    let answer = client
        .call("lookout.ask", json!({"question": "diffs"}))
        .await
        .unwrap();
    assert_eq!(answer["lineages"][0]["rootId"], "root");
    assert_eq!(answer["notes"].as_array().unwrap().len(), 1);
    client.close();
    shutdown(hub).await;
}
