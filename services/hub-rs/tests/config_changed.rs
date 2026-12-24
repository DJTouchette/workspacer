//! A save of the shared config reaches the hub's other clients as
//! `config.changed`: once per change, and without the config itself.
use serde_json::json;
use std::time::Duration;
use workspacer_hub::{Hub, Options, client::Client};

#[tokio::test]
async fn a_changed_config_is_announced_once_and_without_its_content() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = Options::default();
    options.data_dir = Some(dir.path().join("hub"));
    options.config_dir = Some(dir.path().join("config"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let watcher = Client::connect(&handle).await.unwrap();
    let mut events = watcher.events();
    watcher
        .topics(["config.changed".into()].into())
        .await
        .unwrap();
    let phone = Client::connect(&handle).await.unwrap();

    // Nobody has chosen Simplified chat yet: a device can tell, and keeps its own.
    let config = phone.call("config.get", json!({})).await.unwrap();
    assert!(config["ui"].get("simpleChat").is_none());

    // The second save changes nothing, so only two events follow.
    for on in [true, true, false] {
        let saved = phone
            .call("config.save", json!({"ui":{"simpleChat":on}}))
            .await
            .unwrap();
        assert_eq!(saved["ui"]["simpleChat"], on);
        assert_eq!(saved["ui"]["diffView"], config["ui"]["diffView"]);
    }
    for _ in 0..2 {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.topic, "config.changed");
        assert_eq!(event.data, Some(json!({})));
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), events.recv())
            .await
            .is_err()
    );
    let config = watcher.call("config.get", json!({})).await.unwrap();
    assert_eq!(config["ui"]["simpleChat"], false);
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}
