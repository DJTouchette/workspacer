//! The first `sessions.snapshots` a client reads after a start is the whole
//! sidebar (docs/session-roster.md, section 5). Every session here is one the
//! engine's default list leaves out (stopped, and proven never used), so all
//! of them come from the sidebar fill that follows the seed, and there are
//! more than one of its passes reads.
use claudemon::{
    daemon::{
        ServeConfig,
        embedded::{EmbeddedDaemon, Options as EngineOptions},
    },
    session::{SessionMode, SessionState},
    store::{Db, history::HistoryFacts},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use workspacer_hub::{Hub, Options, client::Client};

async fn first_list(dir: &std::path::Path, ids: &[String]) -> (Vec<String>, Duration) {
    let db_path = dir.join("state.db");
    {
        let db = Db::open(&db_path).unwrap();
        let rows: Vec<(HistoryFacts, bool)> = ids
            .iter()
            .map(|id| {
                let cwd = dir.to_string_lossy().into_owned();
                let mut row = SessionState::new(id.clone(), Some(cwd.clone()));
                row.mode = SessionMode::Stopped;
                row.config_root = Some(cwd);
                (HistoryFacts::from_state(&row), true)
            })
            .collect();
        db.record_history(&rows).unwrap();
    }
    std::fs::create_dir_all(dir.join("hub")).unwrap();
    let open: serde_json::Map<String, Value> =
        ids.iter().map(|id| (id.clone(), json!(1000))).collect();
    std::fs::write(
        dir.join("hub/session-open.json"),
        json!({"version":1,"open":open,"ended":{}}).to_string(),
    )
    .unwrap();
    let mut engine = EmbeddedDaemon::start_with_options(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path,
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
    )
    .unwrap();
    engine.ready().await.unwrap();
    let mut options = Options::default();
    options.engine = Some(engine.client());
    options.data_dir = Some(dir.join("hub"));
    options.config_dir = Some(dir.join("config"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    let asked = Instant::now();
    let rows = client.call("sessions.snapshots", json!({})).await.unwrap();
    let took = asked.elapsed();
    for row in rows.as_array().unwrap() {
        assert_eq!(row["neverWritten"], true, "{row}");
    }
    let mut listed: Vec<String> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["sessionId"].as_str().unwrap().to_owned())
        .collect();
    listed.sort();
    client.close();
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
    engine.shutdown().await.unwrap();
    (listed, took)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_list_is_the_whole_sidebar_and_an_empty_one_answers_at_once() {
    let _engine = crate::ENGINE.lock().await;
    let used = tempfile::tempdir().unwrap();
    let ids: Vec<String> = (0..150).map(|n| format!("session-{n:03}")).collect();
    let (listed, _) = first_list(used.path(), &ids).await;
    assert_eq!(listed.len(), ids.len(), "{listed:?}");
    assert_eq!(listed, ids);

    let fresh = tempfile::tempdir().unwrap();
    let (listed, took) = first_list(fresh.path(), &[]).await;
    assert!(listed.is_empty(), "{listed:?}");
    assert!(took < Duration::from_secs(1), "{took:?}");
}
