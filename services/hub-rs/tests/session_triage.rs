//! The hub's shared triage over the real bus: pin, Later and Done are shared
//! by every client with a `sessionTriage.changed` event, a stale writer is
//! refused, a session that newly needs the user brings its lineage root back,
//! and the document survives a restart.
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
    let mut row = json!({"sessionId":id,"session_id":id,"mode":mode,"status":"active"});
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
async fn triage_is_shared_resurfaces_lineages_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let client = Client::connect(&handle).await.unwrap();
    let mut events = client.events();
    client
        .topics(["sessionTriage.changed".into()].into())
        .await
        .unwrap();
    assert_eq!(
        client.call("sessionTriage.get", json!({})).await.unwrap(),
        json!({"version":0,"linked":true,"pinned":{},"later":{},"done":{},"resurfaced":{}})
    );

    // One client pins and sets aside; the other sees it in the event.
    let other = Client::connect(&handle).await.unwrap();
    other
        .call("sessionTriage.pin", json!({"sessionId":"keep"}))
        .await
        .unwrap();
    let changed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.topic == "sessionTriage.changed" {
                return event.data.unwrap();
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(changed["pinned"]["keep"]["order"], 0);

    // A stale writer is refused and changes nothing.
    let stale = other
        .call(
            "sessionTriage.done",
            json!({"sessionId":"keep","ifVersion":0}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{stale:#}").contains("version conflict"),
        "{stale:#}"
    );
    assert!(
        other
            .call("sessionTriage.later", json!({"sessionId":"keep","until":1}))
            .await
            .is_err()
    );

    // A worker under a Later root asks for approval: the root comes back.
    let until = chrono::Utc::now().timestamp_millis() + 3_600_000;
    let doc = client
        .call(
            "sessionTriage.later",
            json!({"sessionId":"root","until":until}),
        )
        .await
        .unwrap();
    assert_eq!(doc["later"]["root"]["until"], until);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            handle
                .publish_wait(snapshot(row("root", None, "input")))
                .await
                .unwrap();
            handle
                .publish_wait(snapshot(row("worker", Some("root"), "responding")))
                .await
                .unwrap();
            let mut blocked = row("worker", Some("root"), "approval");
            blocked["pendingApproval"] = json!({"toolName":"Bash"});
            handle.publish_wait(snapshot(blocked)).await.unwrap();
            let doc = client.call("sessionTriage.get", json!({})).await.unwrap();
            if doc["later"].get("root").is_none() {
                assert!(doc["resurfaced"]["root"].is_i64());
                break;
            }
            // The observer subscribes after `ready()`: send the turn again.
            handle
                .publish_wait(snapshot(row("worker", Some("root"), "input")))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the root was brought back");

    // A Peer's republished row never touches local triage, even with the
    // same bare id.
    client
        .call("sessionTriage.done", json!({"sessionId":"shared"}))
        .await
        .unwrap();
    for mode in ["input", "responding"] {
        let mut event = snapshot(row("shared", None, mode));
        event.hub = "laptop".into();
        handle.publish_wait(event).await.unwrap();
    }
    let mut event = snapshot(row("shared", None, "approval"));
    event.hub = "laptop".into();
    event.data.as_mut().unwrap()["pendingApproval"] = json!({"toolName":"Bash"});
    handle.publish_wait(event).await.unwrap();
    // A paired worker's proxy rows ("@paired") are this hub's own children:
    // one asking for approval brings its Done root back.
    client
        .call("sessionTriage.done", json!({"sessionId":"owner"}))
        .await
        .unwrap();
    for mode in ["responding", "approval"] {
        let mut event = snapshot(row("proxy", Some("owner"), mode));
        event.hub = "@paired".into();
        if mode == "approval" {
            event.data.as_mut().unwrap()["pendingApproval"] =
                json!({"toolName":"Bash","requestId":"p1"});
        }
        handle.publish_wait(event).await.unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let doc = client.call("sessionTriage.get", json!({})).await.unwrap();
            if doc["done"].get("owner").is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the paired worker's approval brought its owner back");
    // Archiving drops a session's triage.
    client
        .call("sessionTriage.pin", json!({"sessionId":"gone"}))
        .await
        .unwrap();
    client
        .call(
            "sessionArchive.set",
            json!({"sessionId":"gone","archived":true}),
        )
        .await
        .unwrap();
    let doc = client.call("sessionTriage.get", json!({})).await.unwrap();
    assert!(doc["done"]["shared"].is_object(), "{doc}");
    assert!(doc["pinned"].get("gone").is_none(), "{doc}");

    // Done survives a restart.
    client
        .call("sessionTriage.done", json!({"sessionId":"finished"}))
        .await
        .unwrap();
    drop((client, other));
    shutdown(hub).await;
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    let doc = client.call("sessionTriage.get", json!({})).await.unwrap();
    assert!(doc["done"]["finished"]["at"].is_i64());
    assert_eq!(doc["pinned"]["keep"]["order"], 0);
    drop(client);
    shutdown(hub).await;
}

/// The first tidy: many lineages marked Done in one change (one event), each
/// id resolved to its root, what may not be hidden skipped with a reason,
/// and undone in one change.
#[tokio::test]
async fn done_many_and_restore_many_are_one_change_each() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let client = Client::connect(&handle).await.unwrap();
    let mut events = client.events();
    client
        .topics(["sessionTriage.changed".into()].into())
        .await
        .unwrap();
    let mut asking = row("asks-w", Some("asks"), "approval");
    asking["pendingApproval"] = json!({"toolName":"Bash"});
    let rows = [
        row("a", None, "input"),
        row("a-w", Some("a"), "input"),
        row("b", None, "input"),
        row("asks", None, "input"),
        asking,
    ];
    // Put triage where a subscription landing mid-pass leaves it: only the last
    // row known.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            handle
                .publish_wait(snapshot(rows[4].clone()))
                .await
                .unwrap();
            let probe = client
                .call("sessionTriage.doneMany", json!({"sessionIds":["asks-w"]}))
                .await
                .unwrap();
            if probe["skipped"][0]["reason"] == "needsYou" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("triage learned the last row");
    // The observer subscribes after `ready()`, possibly between two rows of one
    // pass, so knowing the last row says nothing of the earlier ones: publish
    // until every row is known. Nothing is set aside yet, so `restoreMany`
    // never changes the document.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            for row in &rows {
                handle.publish_wait(snapshot(row.clone())).await.unwrap();
            }
            let probe = client
                .call(
                    "sessionTriage.restoreMany",
                    json!({"sessionIds":["a","a-w","b","asks","asks-w"],"ifVersion":0}),
                )
                .await
                .unwrap();
            assert_eq!(probe["version"], 0, "{probe}");
            assert_eq!(probe["applied"], json!([]), "{probe}");
            let skipped = probe["skipped"].as_array().unwrap();
            assert_eq!(skipped.len(), 5, "{probe}");
            if skipped.iter().all(|s| s["reason"] != "unknown") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("triage learned the rows");
    let first = client
        .call(
            "sessionTriage.doneMany",
            json!({"sessionIds":["a-w","b","asks","nobody"],"ifVersion":0}),
        )
        .await
        .unwrap();
    assert_eq!(first["applied"], json!(["a", "b"]), "{first}");
    assert_eq!(first["version"], 1);
    assert!(first["done"]["a"].is_object() && first["done"]["b"].is_object());
    let skipped: Vec<(&str, &str)> = first["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["sessionId"].as_str().unwrap(),
                s["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(skipped, [("asks", "needsYou"), ("nobody", "unknown")]);
    let mut changed = 0;
    let _ = tokio::time::timeout(Duration::from_millis(300), async {
        while let Ok(event) = events.recv().await {
            if event.topic == "sessionTriage.changed" {
                changed += 1;
            }
        }
    })
    .await;
    assert_eq!(changed, 1, "one change, one event");
    // A stale writer is refused.
    let stale = client
        .call(
            "sessionTriage.restoreMany",
            json!({"sessionIds":["a"],"ifVersion":0}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{stale:#}").contains("version conflict"),
        "{stale:#}"
    );
    // Undo.
    let undone = client
        .call(
            "sessionTriage.restoreMany",
            json!({"sessionIds": first["applied"], "ifVersion": 1}),
        )
        .await
        .unwrap();
    assert_eq!(undone["applied"], json!(["a", "b"]));
    assert_eq!(undone["version"], 2);
    assert!(undone["done"].as_object().unwrap().is_empty());
    let mut changed = 0;
    let _ = tokio::time::timeout(Duration::from_millis(300), async {
        while let Ok(event) = events.recv().await {
            if event.topic == "sessionTriage.changed" {
                changed += 1;
            }
        }
    })
    .await;
    assert_eq!(changed, 1);
    drop(client);
    shutdown(hub).await;
}
