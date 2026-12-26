//! Changing Jira, and having an agent told what changes on a ticket, is the
//! server owner's alone: a session's token has operator
//! scope, so the bus must refuse it (and a plugin, and a shared device)
//! before anything reaches Jira.
use claudemon::daemon::{
    ServeConfig,
    embedded::{EmbeddedDaemon, Options as EngineOptions},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use workspacer_hub::{
    Hub, Options,
    auth::{self, Scope},
    client::Client,
};

type Posts = Arc<Mutex<Vec<(String, Value)>>>;

/// A Jira Server that takes any comment, recording it.
async fn jira() -> (String, Posts) {
    let posts = Posts::default();
    let log = posts.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let log = log.clone();
        async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
            assert_eq!(parts.headers["authorization"], "Bearer jira-secret");
            if parts.method == "POST" {
                let body = serde_json::from_slice(&bytes).unwrap();
                log.lock().unwrap().push((parts.uri.path().into(), body));
            }
            (
                axum::http::StatusCode::CREATED,
                r#"{"id":"77","name":"ada"}"#,
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (site, posts)
}

fn calls() -> [(&'static str, Value); 4] {
    [
        (
            "tickets.comment",
            json!({"key": "PROJ-7", "body": "hi", "requestId": "request-1"}),
        ),
        (
            "tickets.transition",
            json!({"key": "PROJ-7", "transitionId": "21", "requestId": "request-2"}),
        ),
        (
            "tickets.create",
            json!({"project": "PROJ", "issueType": "1", "title": "t", "requestId": "request-3"}),
        ),
        (
            "sessions.setReferenceNotify",
            json!({"sessionId": "worker", "key": "PROJ-7", "notify": true}),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_owner_changes_jira() {
    let _engine = crate::ENGINE.lock().await;
    let (site, posts) = jira().await;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let token_file = config.join("jira-token");
    std::fs::write(&token_file, "jira-secret\n").unwrap();
    std::fs::write(
        config.join("config.yaml"),
        serde_yaml::to_string(&json!({"tickets": {"jira": {
            "site": site, "tokenFile": token_file, "api": "server"}}}))
        .unwrap(),
    )
    .unwrap();
    let tokens = dir.path().join("tokens.json");
    // As services/launch/session_facade.rs mints one for each agent.
    let session = {
        let mut record = auth::mint(&tokens, Scope::Operator, "session:worker").unwrap();
        auth::update_records(&tokens, |records| {
            let row = records.last_mut().unwrap();
            row.metadata.insert("plugins".into(), json!(["*"]));
            row.metadata.insert("role".into(), json!("manager"));
            record.metadata = row.metadata.clone();
            Ok(())
        })
        .unwrap();
        record.token
    };
    let mut refused = vec![("session token".to_owned(), session)];
    for scope in [Scope::Operator, Scope::Triage, Scope::View, Scope::Provider] {
        let name = scope.name().to_owned();
        refused.push((name, auth::mint(&tokens, scope, "device").unwrap().token));
    }
    // The session service answers only beside an engine.
    let mut engine = EmbeddedDaemon::start_with_options(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: dir.path().join("state.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
    )
    .unwrap();
    engine.ready().await.unwrap();
    let mut options = Options::default();
    options.engine = Some(engine.client());
    options.token = "ticket-owner".into();
    options.scoped_tokens = Some(tokens);
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.data_dir = Some(dir.path().join("hub"));
    options.config_dir = Some(config.clone());
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    hub.handle()
        .register_plugin("plugin-token".into(), "acme".into(), vec!["*".into()])
        .await
        .unwrap();
    refused.push(("plugin".into(), "plugin-token".into()));
    let bus = format!("ws://{address}/bus");
    for (name, token) in &refused {
        let client = Client::connect_remote(&bus, token).await.unwrap();
        for (method, params) in calls() {
            let error = client.call(method, params).await.unwrap_err().to_string();
            assert!(
                error.contains("owner-only methods"),
                "{name} {method}: {error}"
            );
        }
    }
    assert!(posts.lock().unwrap().is_empty());

    let local = Client::connect(&hub.handle()).await.unwrap();
    // A session's token may attach a ticket saying the user did, or take the
    // user's away and put it back; neither gets it updates.
    let agent = Client::connect_remote(&bus, &refused[0].1).await.unwrap();
    let attach = json!({"sessionId": "worker", "kind": "ticket", "key": "PROJ-7"});
    let updates = |reply: Value| reply["references"][0]["updates"].clone();
    for source in ["user", "agent"] {
        let mut params = attach.clone();
        params["source"] = json!(source);
        let reply = agent.call("sessions.attachReference", params).await;
        assert_eq!(updates(reply.unwrap()), "muted", "{source}");
    }
    let detach = |client: Client| {
        let params = attach.clone();
        async move {
            let reply = client.call("sessions.detachReference", params).await;
            assert_eq!(reply.unwrap()["removed"], true);
        }
    };
    detach(agent.clone()).await;
    let reply = local.call("sessions.attachReference", attach.clone()).await;
    assert_eq!(updates(reply.unwrap()), "on");
    detach(agent.clone()).await;
    let reply = agent.call("sessions.attachReference", attach.clone()).await;
    assert_eq!(updates(reply.unwrap()), "muted");
    let (method, params) = calls()[3].clone();
    let reply = local.call(method, params).await;
    assert_eq!(updates(reply.unwrap()), "on");

    // The owner's own connection, over the network and in process.
    let owner = Client::connect_remote(&bus, "ticket-owner").await.unwrap();
    let (method, params) = calls()[0].clone();
    let outcome = owner.call(method, params.clone()).await.unwrap();
    assert_eq!(outcome["outcome"], "done", "{outcome}");
    assert_eq!(outcome["commentId"], "77");
    // A second press of the same button, even from another window.
    assert_eq!(local.call(method, params).await.unwrap(), outcome);
    assert_eq!(
        *posts.lock().unwrap(),
        [(
            "/rest/api/2/issue/PROJ-7/comment".to_owned(),
            json!({"body": "hi"})
        )]
    );
    // A misspelled or mistyped field is an error, not a change without it.
    for params in [
        json!({"key": "PROJ-7", "body": "hi", "requestId": "request-9", "internal": true}),
        json!({"key": "PROJ-7", "body": 7, "requestId": "request-9"}),
        json!({"key": "PROJ-7", "body": "hi"}),
    ] {
        assert!(local.call(method, params).await.is_err());
    }
    assert_eq!(posts.lock().unwrap().len(), 1);
    let record = std::fs::read_to_string(config.join("ticket-writes.json")).unwrap();
    assert!(record.contains("/browse/PROJ-7") && record.contains("77"));
    assert!(!record.contains("jira-secret"));
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
    engine.shutdown().await.unwrap();
}
