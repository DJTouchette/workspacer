//! The hub's shared "looked at up to" marks over the real bus: read before
//! they are moved, moved for every client with a `sessionRead.changed` event,
//! apart from the finished-turn marks, and kept over a restart.
use serde_json::{Value, json};
use std::time::Duration;
use workspacer_hub::{Hub, Options, client::Client};

fn options(dir: &std::path::Path) -> Options {
    let mut options = Options::default();
    options.data_dir = Some(dir.join("hub"));
    options.config_dir = Some(dir.join("config"));
    options
}

#[tokio::test]
async fn a_look_on_one_client_is_every_clients_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let app = Client::connect(&hub.handle()).await.unwrap();
    let phone = Client::connect(&hub.handle()).await.unwrap();
    let mut events = app.events();
    app.topics(["sessionRead.changed".into()].into())
        .await
        .unwrap();
    let a = json!({"sessionId":"a"});
    assert_eq!(
        app.call("sessionRead.get", a.clone()).await.unwrap(),
        json!({"sessionId":"a","at":null})
    );
    let mark = phone.call("sessionRead.mark", a.clone()).await.unwrap();
    assert!(mark["at"].as_i64().unwrap() > 0);
    let changed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.topic == "sessionRead.changed" {
                return event.data.unwrap();
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(changed, mark);
    assert_eq!(app.call("sessionRead.get", a.clone()).await.unwrap(), mark);
    assert_eq!(
        app.call("sessionSeen.get", json!({})).await.unwrap()["version"],
        0,
        "the finished-turn marks are their own"
    );
    assert!(app.call("sessionRead.mark", json!({})).await.is_err());
    drop((app, phone));
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let app = Client::connect(&hub.handle()).await.unwrap();
    let kept: Value = app.call("sessionRead.get", a).await.unwrap();
    assert_eq!(kept, mark);
    drop(app);
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}
