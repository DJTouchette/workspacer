//! An agent proposes a change to Jira with its session's token; only the
//! server's owner decides; Jira then gets exactly what the owner saw, once.
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use workspacer_hub::{
    Hub, Options,
    auth::{self, Scope},
    client::Client,
};

type Posts = Arc<Mutex<Vec<(String, Value)>>>;

/// A Jira Server with PROJ-7 that takes any comment, recording it.
async fn jira() -> (String, Posts) {
    let posts = Posts::default();
    let log = posts.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let log = log.clone();
        async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
            let path = parts.uri.path().to_owned();
            let answer = if parts.method == "POST" {
                let body = serde_json::from_slice(&bytes).unwrap();
                log.lock().unwrap().push((path, body));
                json!({"id": "77"})
            } else if path.ends_with("/issue/PROJ-7") {
                json!({"key": "PROJ-7", "fields": {"summary": "Login fails", "status": {"name": "To Do"}}})
            } else {
                json!({})
            };
            axum::Json(answer)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (site, posts)
}

struct World {
    hub: Hub,
    bus: String,
    mcp: String,
    tokens: std::path::PathBuf,
    config: std::path::PathBuf,
    posts: Posts,
    _dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let (site, posts) = jira().await;
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let token_file = config.join("jira-token");
        std::fs::write(&token_file, "jira-secret\n").unwrap();
        let settings = json!({"tickets": {"jira": {
            "site": site, "tokenFile": token_file, "api": "server"}}});
        std::fs::write(
            config.join("config.yaml"),
            serde_yaml::to_string(&settings).unwrap(),
        )
        .unwrap();
        let tokens = dir.path().join("tokens.json");
        let mut options = Options::default();
        options.token = "ticket-owner".into();
        options.scoped_tokens = Some(tokens.clone());
        options.listen = Some("127.0.0.1:0".parse().unwrap());
        options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
        options.data_dir = Some(dir.path().join("hub"));
        options.config_dir = Some(config.clone());
        let hub = Hub::start(options).unwrap();
        let address = hub.ready().await.unwrap().unwrap();
        let status = hub.handle().status().borrow().clone();
        let workspacer_hub::Status::Ready {
            mcp_address: Some(mcp),
            ..
        } = status
        else {
            panic!("no facade: {status:?}");
        };
        Self {
            hub,
            bus: format!("ws://{address}/bus"),
            mcp: format!("http://{mcp}/mcp"),
            tokens,
            config,
            posts,
            _dir: dir,
        }
    }

    /// As services/launch/session_facade.rs mints one for each agent.
    fn session(&self, id: &str) -> String {
        let label = format!("session:{id}");
        let record = auth::mint(&self.tokens, Scope::Operator, &label).unwrap();
        auth::update_records(&self.tokens, |records| {
            let row = records.last_mut().unwrap();
            row.metadata.insert("plugins".into(), json!(["*"]));
            row.metadata.insert("role".into(), json!("manager"));
            Ok(())
        })
        .unwrap();
        record.token
    }

    async fn client(&self, token: &str) -> Client {
        Client::connect_remote(&self.bus, token).await.unwrap()
    }

    /// One MCP tool call as `token`: its answer, or its error's text.
    async fn tool(&self, token: &str, name: &str, arguments: Value) -> Result<Value, String> {
        let answer: Value = reqwest::Client::new()
            .post(&self.mcp)
            .bearer_auth(token)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": name, "arguments": arguments}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if answer["result"]["isError"] == true || answer.get("error").is_some() {
            return Err(answer.to_string());
        }
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        Ok(serde_json::from_str(text).unwrap())
    }
}

fn comment(body: &str) -> Value {
    json!({"change": "comment", "key": "PROJ-7", "body": body, "reason": "The fix is in"})
}

#[tokio::test]
async fn an_agent_proposes_the_owner_approves_and_jira_gets_it_once() {
    let world = World::new().await;
    let worker = world.session("worker");
    let other = world.session("other");
    let text = "Fixed in #12.\n\nPlease *retest*.";
    let proposed = world
        .tool(&worker, "propose_ticket_change", comment(text))
        .await
        .unwrap();
    assert_eq!(proposed["state"], "pending");
    assert!(
        proposed["note"]
            .as_str()
            .unwrap()
            .contains("Nothing has changed")
    );
    let id = proposed["id"].as_str().unwrap();
    assert!(world.posts.lock().unwrap().is_empty());

    // Another session neither sees it nor takes it back.
    let theirs = world.tool(&other, "ticket_proposals", json!({})).await;
    assert_eq!(theirs.unwrap(), json!({"proposals": []}));
    let taken = world
        .tool(&other, "ticket_proposals", json!({"withdraw": id}))
        .await
        .unwrap_err();
    assert!(taken.contains("you have no proposal"), "{taken}");
    let mine = world.tool(&worker, "ticket_proposals", json!({})).await;
    assert_eq!(mine.unwrap()["proposals"][0]["id"], id);

    let owner = world.client("ticket-owner").await;
    let all = owner.call("tickets.proposals", json!({})).await.unwrap();
    let shown = &all["proposals"][0];
    assert_eq!(shown["session"]["id"], "worker");
    assert_eq!(shown["reason"], "The fix is in");
    assert_eq!(
        shown["write"],
        json!({"op": "comment", "key": "PROJ-7", "body": text})
    );
    let approve = json!({"id": id, "revision": shown["revision"]});
    let (one, two) = tokio::join!(
        owner.call("tickets.approveProposal", approve.clone()),
        owner.call("tickets.approveProposal", approve.clone())
    );
    assert!(one.is_ok() && two.is_ok());
    let after = owner.call("tickets.approveProposal", approve).await;
    assert_eq!(after.unwrap()["state"], "applied");
    assert_eq!(
        *world.posts.lock().unwrap(),
        [(
            "/rest/api/2/issue/PROJ-7/comment".to_owned(),
            json!({"body": "Fixed in #12.\n\nPlease _retest_."})
        )]
    );
    let mine = world.tool(&worker, "ticket_proposals", json!({})).await;
    let mine = mine.unwrap();
    assert_eq!(mine["proposals"][0]["state"], "applied");
    assert_eq!(mine["proposals"][0]["ticket"], "PROJ-7");
    let stored = std::fs::read_to_string(world.config.join("ticket-proposals.json")).unwrap();
    assert!(stored.contains(id) && !stored.contains("jira-secret"));
    world.hub.shutdown().unwrap();
}

#[tokio::test]
async fn nobody_but_the_owner_decides_and_nobody_proposes_as_another() {
    let world = World::new().await;
    let worker = world.session("worker");
    let session = world.client(&worker).await;
    // Whatever the agent claims, the proposal is its own.
    let mut forged = comment("hi");
    forged["callerSessionId"] = json!("someone-else");
    let made = session.call("tickets.propose", forged).await.unwrap();
    let owner = world.client("ticket-owner").await;
    let shown = owner.call("tickets.proposals", json!({})).await.unwrap();
    let shown = shown["proposals"][0].clone();
    assert_eq!(shown["session"]["id"], "worker");

    let (id, revision) = (&made["id"], &shown["revision"]);
    let decisions = [
        ("tickets.proposals", json!({})),
        (
            "tickets.approveProposal",
            json!({"id": id, "revision": revision}),
        ),
        (
            "tickets.editProposal",
            json!({"id": id, "revision": revision, "write": shown["write"]}),
        ),
        ("tickets.rejectProposal", json!({"id": id})),
        ("tickets.resolveProposal", json!({"id": id, "done": true})),
    ];
    let mut refused = vec![
        ("the session that asked".to_owned(), worker),
        ("another session".to_owned(), world.session("other")),
        ("plugin".to_owned(), "plugin-token".to_owned()),
    ];
    world
        .hub
        .handle()
        .register_plugin("plugin-token".into(), "acme".into(), vec!["*".into()])
        .await
        .unwrap();
    for scope in [Scope::Operator, Scope::Triage, Scope::View, Scope::Provider] {
        let name = scope.name().to_owned();
        let token = auth::mint(&world.tokens, scope, "device").unwrap().token;
        refused.push((name, token));
    }
    for (name, token) in &refused {
        let client = world.client(token).await;
        for (method, params) in &decisions {
            let error = client.call(method, params.clone()).await.unwrap_err();
            assert!(
                error.to_string().contains("owner-only methods"),
                "{name} {method}: {error}"
            );
        }
        if name.contains("session") {
            continue;
        }
        // Not a session: it can neither propose nor claim to be one.
        let mut call = comment("x");
        call["callerSessionId"] = json!("worker");
        assert!(
            client.call("tickets.propose", call).await.is_err(),
            "{name}"
        );
        for method in ["tickets.ownProposals", "tickets.withdrawProposal"] {
            let claim = json!({"callerSessionId": "worker", "id": id});
            let claim = if method.starts_with("tickets.own") {
                json!({"callerSessionId": "worker"})
            } else {
                claim
            };
            assert!(client.call(method, claim).await.is_err(), "{name} {method}");
        }
    }
    // The owner's own calls are strict, too.
    for (method, params) in [
        ("tickets.approveProposal", json!({"id": id})),
        (
            "tickets.approveProposal",
            json!({"id": id, "revision": "0"}),
        ),
        ("tickets.resolveProposal", json!({"id": id, "done": "yes"})),
        ("tickets.rejectProposal", json!({"id": id, "why": "x"})),
        ("tickets.propose", comment("as nobody")),
    ] {
        let answer = owner.call(method, params).await;
        assert!(answer.is_err(), "{method}: {answer:?}");
    }
    let still = owner.call("tickets.proposals", json!({})).await.unwrap();
    assert_eq!(still["proposals"], json!([shown]));
    let rejected = owner
        .call("tickets.rejectProposal", json!({"id": id, "reason": "No"}))
        .await
        .unwrap();
    assert_eq!(rejected["state"], "rejected");
    assert!(world.posts.lock().unwrap().is_empty());
    world.hub.shutdown().unwrap();
}
