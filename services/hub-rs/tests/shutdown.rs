//! Separate integration-test process: a hub whose blocking work outlives its
//! shutdown refuses a replacement over the same files, and only that.
use std::{path::Path, sync::mpsc, time::Duration};
use workspacer_hub::{Hub, Options, protocol::Frame};

fn over(directory: &Path) -> Options {
    let mut options = Options::default();
    options.config_dir = Some(directory.to_owned());
    options
}

#[tokio::test]
async fn slow_blocking_work_holds_only_its_own_files_and_only_until_it_ends() {
    let (own, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (started, mut began) = tokio::sync::mpsc::channel(1);
    // The blocked call ends when the test says so, not after a guessed time.
    let (release, released) = mpsc::channel::<()>();
    let released = std::sync::Arc::new(std::sync::Mutex::new(released));
    let options = over(own.path()).handler("fixture.block", move |_, _| {
        let (started, released) = (started.clone(), released.clone());
        async move {
            tokio::task::spawn_blocking(move || {
                started.blocking_send(()).unwrap();
                let _ = released.lock().unwrap().recv();
                serde_json::json!(true)
            })
            .await
            .map_err(Into::into)
        }
    });
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let connection = hub.handle().connect().await.unwrap();
    connection
        .send(Frame {
            id: "one".into(),
            method: "fixture.block".into(),
            ..Frame::op("call")
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), began.recv())
        .await
        .unwrap();
    let error = hub.shutdown().unwrap_err().to_string();
    assert!(error.contains("cleanup limit"), "{error}");

    // The same directory, and one inside it, are still the old hub's.
    for held in [own.path().to_owned(), own.path().join("not-created-yet")] {
        let error = Hub::start(over(&held)).err().expect("refused").to_string();
        assert!(error.contains("same files"), "{error}");
    }
    // A hub that shares none of its files is unaffected.
    let unrelated = Hub::start(over(other.path())).unwrap();
    unrelated.ready().await.unwrap();
    unrelated.shutdown().unwrap();

    // Once the work has really ended, so has the refusal.
    release.send(()).unwrap();
    let replacement = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match Hub::start(over(own.path())) {
                Ok(hub) => break hub,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .unwrap();
    replacement.ready().await.unwrap();
    replacement.shutdown().unwrap();
}
