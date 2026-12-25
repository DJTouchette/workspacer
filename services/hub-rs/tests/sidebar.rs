//! The hub's sidebar over the real bus: one list for every client, kept up by
//! `sidebar.changed`, with the view, the first tidy's answer and the cleared
//! children shared between them and kept across a restart.
use serde_json::{Value, json};
use std::time::Duration;
use workspacer_hub::{Hub, Options, client::Client, protocol::Event};

fn options(dir: &std::path::Path) -> Options {
    let mut options = Options::default();
    options.data_dir = Some(dir.join("hub"));
    options.config_dir = Some(dir.join("config"));
    options.handler("sessions.snapshots", |_, _| async { Ok(json!([])) })
}

fn row(id: &str, parent: Option<&str>, mode: &str) -> Value {
    let mut row = json!({"sessionId":id,"mode":mode,"status":"active","cwd":"/w/shop",
        "label":id,"provider":"claude","toolCalls":3});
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

/// Read the sidebar until `ready` holds of it.
async fn sidebar(client: &Client, ready: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..200 {
        last = client.call("sidebar.get", json!({})).await.unwrap();
        if ready(&last) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the sidebar never got there: {last}");
}

#[tokio::test]
async fn one_sidebar_for_every_client() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let (client, other) = (
        Client::connect(&handle).await.unwrap(),
        Client::connect(&handle).await.unwrap(),
    );
    let mut events = client.events();
    client
        .topics(["sidebar.changed".into(), "sidebar.settingsChanged".into()].into())
        .await
        .unwrap();
    sidebar(&client, |doc| doc["loading"] != true).await;

    for row in [
        row("lead", None, "responding"),
        row("kid", Some("lead"), "input"),
    ] {
        let event = Event::new("sessions.snapshot", "brain", row);
        handle.publish_wait(event).await.unwrap();
    }
    let doc = sidebar(&client, |doc| doc["rows"].get("kid").is_some()).await;
    assert_eq!(doc["view"], "status");
    assert_eq!(doc["sections"][0]["id"], "working");
    assert_eq!(
        doc["sections"][0]["lineages"][0]["rows"],
        json!([{"id":"lead","depth":0},{"id":"kid","depth":1}])
    );
    assert_eq!(doc["rows"]["kid"]["clear"], "session:kid");
    assert_eq!(doc["menuItems"]["archive"]["label"], "Archive");
    // Whoever holds this version is told so, not sent it again.
    let known = json!({"known": doc["version"]});
    let same = client.call("sidebar.get", known).await.unwrap();
    assert_eq!(same, json!({"version": doc["version"], "same": true}));

    // One client clears the finished child and picks a view; both see it.
    let keys = json!({"keys":["session:kid"]});
    other.call("sidebar.clear", keys).await.unwrap();
    let set = json!({"view":"triage"});
    other.call("sidebar.set", set).await.unwrap();
    let seen = tokio::time::timeout(Duration::from_secs(5), async {
        let mut settings = Value::Null;
        loop {
            let event = events.recv().await.unwrap();
            let data = event.data.unwrap_or_default();
            match event.topic.as_str() {
                "sidebar.settingsChanged" => settings = data,
                "sidebar.changed"
                    if data["view"] == "triage" && data["total"] == 1 && !settings.is_null() =>
                {
                    return (data, settings);
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(seen.0["base"].as_i64() < seen.0["version"].as_i64());
    let doc = sidebar(&client, |doc| doc["view"] == "triage").await;
    assert!(doc["rows"].get("kid").is_none(), "{doc}");
    // An older client's own choice does not replace one already made.
    let late = json!({"view":"status","ifUnset":true});
    client.call("sidebar.set", late).await.unwrap();
    let settings = client.call("sidebar.settings", json!({})).await.unwrap();
    assert_eq!(settings["view"], "triage");
    assert!(settings["cleared"].get("session:kid").is_some());

    // The child works again: it comes back, and stays back.
    let mut busy = row("kid", Some("lead"), "responding");
    busy["toolCalls"] = json!(4);
    let event = Event::new("sessions.snapshot", "brain", busy);
    handle.publish_wait(event).await.unwrap();
    sidebar(&client, |doc| doc["rows"].get("kid").is_some()).await;
    let settings = client.call("sidebar.settings", json!({})).await.unwrap();
    assert!(settings["cleared"].get("session:kid").is_none());

    // Another client's bad write is refused, and says why.
    let wrong = json!({"view":"sideways"});
    assert!(other.call("sidebar.set", wrong).await.is_err());

    drop((client, other));
    shutdown(hub).await;
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    let settings = client.call("sidebar.settings", json!({})).await.unwrap();
    assert_eq!(settings["view"], "triage", "kept across a restart");
    drop(client);
    shutdown(hub).await;
}
