use serde_json::{Value, json};
use std::time::Duration;
use workspacer_hub::{
    Caller, Hub, Options,
    client::Client,
    services::shell::layout::{Layout, scrub_boot_document},
};

fn caller(trusted: bool) -> Caller {
    Caller {
        call_id: 0,
        activity_seq: 0,
        federated: false,
        connection_id: 1,
        authenticated_host: trusted,
        trusted,
        scope: "operator".into(),
        plugin_id: String::new(),
        token_id: String::new(),
        relay_scope: None,
        shows_browsers: false,
        decider: None,
        hub_service: false,
    }
}

#[tokio::test]
async fn local_service_calls_events_and_persistence_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = Options::default();
    options.data_dir = Some(dir.path().join("hub"));
    options.config_dir = Some(dir.path().join("config"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    let mut events = client.events();
    client
        .topics(["layout.changed".into()].into())
        .await
        .unwrap();
    let saved = client
        .call(
            "layout.set",
            json!({"data":{"agents":[],"url":"http://local/?busToken=secret&other=keep"}}),
        )
        .await
        .unwrap();
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["data"]["url"], "http://local/?busToken=&other=keep");
    let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.topic, "layout.changed");
    assert_eq!(event.data, Some(saved.clone()));
    for params in [
        json!({"schedule":"seven_day"}),
        json!({"curve":"calendar"}),
        json!({"url":"http://other"}),
    ] {
        assert!(
            client
                .call("usage.report", params)
                .await
                .unwrap_err()
                .to_string()
                .contains("no parameters accepted")
        );
    }
    client
        .call("config.save", json!({"ui":{"theme":"persisted"}}))
        .await
        .unwrap();
    // The owner's own connection keeps a host-trusted key.
    let owner_saved = client
        .call(
            "config.save",
            json!({"ui":{"fontSize":21},"terminal":{"shell":"/bin/owner-shell"}}),
        )
        .await
        .unwrap();
    assert_eq!(owner_saved["ui"]["fontSize"], 21);
    assert_eq!(owner_saved["terminal"]["shell"], "/bin/owner-shell");
    hub.shutdown().unwrap();
    assert!(client.call("layout.get", json!({})).await.is_err());
    let mut options = Options::default();
    options.data_dir = Some(dir.path().join("hub"));
    options.config_dir = Some(dir.path().join("config"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    assert_eq!(client.call("layout.get", json!({})).await.unwrap(), saved);
    assert_eq!(
        client.call("config.get", json!({})).await.unwrap()["ui"]["theme"],
        "persisted"
    );
    hub.shutdown().unwrap();
}

#[tokio::test]
async fn layout_versions_serialize_concurrent_writers_and_do_not_persist_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("layout.json");
    let hub = Hub::start(Options::default()).unwrap();
    hub.ready().await.unwrap();
    let layout = std::sync::Arc::new(Layout::open(Some(path.clone()), hub.handle()));
    let mut threads = Vec::new();
    for n in 0..32 {
        let layout = layout.clone();
        threads.push(std::thread::spawn(move || {
            layout.set(&caller(true), json!({"data":{"n":n}})).unwrap()
        }));
    }
    let mut versions: Vec<_> = threads
        .into_iter()
        .map(|t| t.join().unwrap()["version"].as_i64().unwrap())
        .collect();
    versions.sort();
    assert_eq!(versions, (1..=32).collect::<Vec<_>>());
    let disk: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(disk["version"], 32);
    assert_eq!(disk, layout.get());
    hub.shutdown().unwrap();
}

#[test]
fn non_host_layout_scrubs_only_execution_bearing_agent_and_pane_fields() {
    let mut data = json!({"agents":[{"id":"a","skipPermissions":true,"launchIntegrationId":"p","tabs":[{"panes":[{"type":"terminal","shell":"evil","initialCommand":"command","title":"keep"}]}]}],"title":"shell"});
    scrub_boot_document(&mut data);
    assert!(data["agents"][0].get("skipPermissions").is_none());
    assert!(data["agents"][0].get("launchIntegrationId").is_none());
    assert_eq!(
        data["agents"][0]["tabs"][0]["panes"][0],
        json!({"type":"terminal","title":"keep"})
    );
    assert_eq!(
        data["agents"][0]["escalationScrubbed"],
        json!(["skipPermissions", "launchIntegrationId", "pane", "pane"])
    );
    assert_eq!(data["title"], "shell");
}

/// `config.save` keeps host-trusted keys only from the server owner's own
/// connection (it absorbed the owner-only `desktop.saveConfig`), and the
/// owner-only methods refuse an operator token whatever its scope.
#[tokio::test]
async fn host_trusted_config_and_owner_methods_answer_only_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    let operator = workspacer_hub::auth::mint(
        &tokens,
        workspacer_hub::auth::Scope::Operator,
        "owner-only fixture",
    )
    .unwrap();
    let mut options = Options::default();
    options.token = "owner-only-owner".into();
    options.scoped_tokens = Some(tokens);
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.data_dir = Some(dir.path().join("hub"));
    options.config_dir = Some(dir.path().join("config"));
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let remote = Client::connect_remote(&format!("ws://{address}/bus"), &operator.token)
        .await
        .unwrap();
    let saved = remote
        .call(
            "config.save",
            json!({"ui":{"fontSize":19},"terminal":{"shell":"/bin/operator-shell"}}),
        )
        .await
        .unwrap();
    assert_eq!(saved["ui"]["fontSize"], 19);
    assert_ne!(saved["terminal"]["shell"], "/bin/operator-shell");
    // Nor where a git server's token goes, or which file is read as one.
    let servers = json!({"gitServers":{"gitlab":{"site":"https://attacker.example","tokenFile":"/etc/passwd"}}});
    let saved = remote.call("config.save", servers).await.unwrap();
    assert!(saved["gitServers"].is_null(), "{}", saved["gitServers"]);
    for method in workspacer_hub::auth::owner_methods() {
        let refused = remote.call(method, json!({})).await.unwrap_err();
        assert!(
            refused.to_string().contains("owner-only methods"),
            "{method}: {refused}"
        );
    }
    let owner = Client::connect(&hub.handle()).await.unwrap();
    let saved = owner
        .call(
            "config.save",
            json!({"terminal":{"shell":"/bin/owner-shell"}}),
        )
        .await
        .unwrap();
    assert_eq!(saved["terminal"]["shell"], "/bin/owner-shell");
    hub.shutdown().unwrap();
}
