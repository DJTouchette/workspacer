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

/// Everything a decision takes, on the one proposal there is.
fn decisions(id: &Value, revision: &Value) -> [(&'static str, Value); 4] {
    [
        ("tickets.proposals", json!({})),
        (
            "tickets.approveProposal",
            json!({"id": id, "revision": revision}),
        ),
        ("tickets.rejectProposal", json!({"id": id})),
        ("tickets.resolveProposal", json!({"id": id, "done": true})),
    ]
}

impl World {
    /// A phone as `/auth/pair` makes one: its secret and its id.
    fn phone(&self, scope: Scope) -> (String, String) {
        let (secret, record) = auth::mint_session(&self.tokens, scope, "").unwrap();
        auth::note_device(&self.tokens, &record, "Mozilla/5.0 (iPhone; CPU iPhone OS)").unwrap();
        (secret, record.id())
    }

    /// Someone edits the stored record by hand.
    fn edit(&self, id: &str, change: impl FnOnce(&mut auth::Record)) {
        auth::update_records(&self.tokens, |records| {
            change(records.iter_mut().find(|r| r.id() == id).unwrap());
            Ok(())
        })
        .unwrap();
    }

    fn grant_by_hand(&self, id: &str) {
        self.edit(id, |record| {
            record
                .metadata
                .insert("approvesTickets".into(), json!(true));
        });
    }

    /// One pending proposal from the session `worker`: its id and revision.
    async fn proposal(&self, body: &str) -> (Value, Value) {
        let worker = self.session("worker");
        let made = self
            .tool(&worker, "propose_ticket_change", comment(body))
            .await
            .unwrap();
        let owner = self.client("ticket-owner").await;
        let all = owner.call("tickets.proposals", json!({})).await.unwrap();
        let shown = &all["proposals"][0];
        assert_eq!(shown["id"], made["id"]);
        (made["id"].clone(), shown["revision"].clone())
    }
}

#[tokio::test]
async fn a_paired_device_decides_only_while_the_owner_lets_it() {
    let world = World::new().await;
    let owner = world.client("ticket-owner").await;
    let (secret, id) = world.phone(Scope::Operator);
    let phone = world.client(&secret).await;
    let (first, revision) = world.proposal("one").await;

    // Off for a new device, which still hears that something waits.
    let status = phone.call("tickets.proposalStatus", json!({})).await;
    assert_eq!(
        status.unwrap(),
        json!({"waiting": 1, "sessions": {"worker": 1}, "mayDecide": false})
    );
    for (method, params) in decisions(&first, &revision) {
        let error = phone.call(method, params).await.unwrap_err();
        assert!(
            error.to_string().contains("owner-only"),
            "{method}: {error}"
        );
    }

    // On: the open connection may, at once.
    let grant = |enabled: bool| json!({"id": id, "enabled": enabled});
    let answer = owner.call("remote.setTicketApprovals", grant(true)).await;
    assert_eq!(answer.unwrap()["enabled"], true);
    let status = phone.call("tickets.proposalStatus", json!({})).await;
    assert_eq!(status.unwrap()["mayDecide"], true);
    let list = phone.call("tickets.proposals", json!({})).await.unwrap();
    assert_eq!(list["proposals"][0]["write"]["body"], "one");
    // Exactly what was shown, as for the owner.
    let stale = json!({"id": first, "revision": "0"});
    assert!(phone.call("tickets.approveProposal", stale).await.is_err());
    let approve = json!({"id": first, "revision": revision});
    let approved = phone
        .call("tickets.approveProposal", approve)
        .await
        .unwrap();
    assert_eq!(approved["state"], "applied");
    assert_eq!(approved["decidedBy"]["by"], "device");
    let name = approved["decidedBy"]["name"].as_str().unwrap();
    assert!(name.starts_with("iPhone (paired "), "{name}");
    assert_eq!(world.posts.lock().unwrap().len(), 1);

    // It covers deciding, and nothing else that is the owner's.
    let write = json!({"op": "comment", "key": "PROJ-7", "body": "mine"});
    for (method, params) in [
        (
            "tickets.editProposal",
            json!({"id": first, "revision": revision, "write": write}),
        ),
        (
            "tickets.comment",
            json!({"key": "PROJ-7", "body": "x", "requestId": "request-1"}),
        ),
        (
            "tickets.transition",
            json!({"key": "PROJ-7", "transitionId": "1", "requestId": "request-2"}),
        ),
        (
            "tickets.create",
            json!({"project": "PROJ", "issueType": "1", "title": "x", "requestId": "request-3"}),
        ),
        ("remote.setTicketApprovals", grant(true)),
        ("remote.tokensList", json!({})),
        ("hub:peer/tickets.approveProposal", json!({"id": first})),
    ] {
        let error = phone.call(method, params).await.unwrap_err().to_string();
        assert!(
            error.contains("owner") || error.contains("peer"),
            "{method}: {error}"
        );
    }

    // Off again: the same connection may not, at once.
    let (second, revision) = world.proposal("two").await;
    let answer = owner.call("remote.setTicketApprovals", grant(false)).await;
    assert_eq!(answer.unwrap()["enabled"], false);
    for (method, params) in decisions(&second, &revision) {
        assert!(phone.call(method, params).await.is_err(), "{method}");
    }
    // And unpaired while it had the right.
    owner
        .call("remote.setTicketApprovals", grant(true))
        .await
        .unwrap();
    assert!(phone.call("tickets.proposals", json!({})).await.is_ok());
    owner
        .call("remote.tokenRevoke", json!({"id": id}))
        .await
        .unwrap();
    for (method, params) in decisions(&second, &revision) {
        assert!(phone.call(method, params).await.is_err(), "{method}");
    }
    assert_eq!(world.posts.lock().unwrap().len(), 1);
    // The owner decides at the server, and the record says so.
    let rejected = owner
        .call("tickets.rejectProposal", json!({"id": second}))
        .await
        .unwrap();
    assert_eq!(rejected["decidedBy"], json!({"by": "computer"}));
    world.hub.shutdown().unwrap();
}

#[tokio::test]
async fn no_other_credential_decides_whatever_its_record_says() {
    let world = World::new().await;
    let owner = world.client("ticket-owner").await;
    let (id, revision) = world.proposal("x").await;
    let mut refused: Vec<(&str, String, String)> = Vec::new();

    for (name, scope) in [
        ("a triage phone", Scope::Triage),
        ("a view phone", Scope::View),
    ] {
        let (secret, device) = world.phone(scope);
        world.grant_by_hand(&device);
        refused.push((name, secret, device));
    }
    for (name, label, scope) in [
        ("a session's token", "session:worker", Scope::Operator),
        (
            "a shared pairing link",
            "Remote Control: operator",
            Scope::Operator,
        ),
        (
            "a link labelled as a device",
            "Remote Control: operator device",
            Scope::Operator,
        ),
        ("a plain operator token", "laptop", Scope::Operator),
        ("a provider", "Node: fly", Scope::Provider),
    ] {
        let record = auth::mint(&world.tokens, scope, label).unwrap();
        world.grant_by_hand(&record.id());
        refused.push((name, record.token.clone(), record.id()));
    }
    type Change = fn(&mut auth::Record);
    let changes: [(&str, Change); 7] = [
        ("a device relabelled as a session", |r| {
            r.label = "session:worker".into()
        }),
        ("a device relabelled as anything", |r| {
            r.label = "Remote Control: x".into()
        }),
        ("a device with a role", |r| {
            r.metadata.insert("role".into(), json!("manager"));
        }),
        ("a device with facade authority", |r| {
            r.facade_authority = true
        }),
        ("a device bound to a peer", |r| {
            r.metadata.insert(
                "peerLink".into(),
                json!({"name": "peer", "credential": "a".repeat(64)}),
            );
        }),
        ("a truthy word instead of true", |r| {
            r.metadata.insert("approvesTickets".into(), json!("true"));
        }),
        ("a number instead of true", |r| {
            r.metadata.insert("approvesTickets".into(), json!(1));
        }),
    ];
    for (name, change) in changes {
        let (secret, device) = world.phone(Scope::Operator);
        world.grant_by_hand(&device);
        world.edit(&device, change);
        refused.push((name, secret, device));
    }
    // A session started from a device that has the right gets its own token,
    // as every session does; so does a device paired again.
    let (holder, holder_id) = world.phone(Scope::Operator);
    let grant = json!({"id": holder_id, "enabled": true});
    owner
        .call("remote.setTicketApprovals", grant)
        .await
        .unwrap();
    let spawned = world.session("spawned-by-the-phone");
    refused.push(("a session its device started", spawned, String::new()));
    let (again, again_id) = world.phone(Scope::Operator);
    refused.push(("the same phone paired again", again, again_id.clone()));
    world
        .hub
        .handle()
        .register_plugin("plugin-token".into(), "acme".into(), vec!["*".into()])
        .await
        .unwrap();
    refused.push(("a plugin", "plugin-token".into(), String::new()));

    for (name, token, record) in &refused {
        let client = world.client(token).await;
        for (method, params) in decisions(&id, &revision) {
            let error = client.call(method, params).await.unwrap_err();
            assert!(
                error.to_string().contains("owner-only methods"),
                "{name} {method}: {error}"
            );
        }
        if let Ok(status) = client.call("tickets.proposalStatus", json!({})).await {
            assert_eq!(status["mayDecide"], false, "{name}");
            assert!(!status.to_string().contains("PROJ"), "{name}");
        }
        // Nor can any of them be given it, but the phone paired again.
        if !record.is_empty() && *record != again_id {
            let grant = json!({"id": record, "enabled": true});
            let answer = owner.call("remote.setTicketApprovals", grant).await;
            let word = name.contains("instead of true");
            assert_eq!(answer.is_ok(), word, "{name}: {answer:?}");
        }
        client.close();
    }
    // A peer hub's connection, even with the credential that has the right.
    let peer = format!("{}?peer=1", world.bus);
    if let Ok(peer) = Client::connect_remote(&peer, &holder).await {
        for (method, params) in decisions(&id, &revision) {
            assert!(peer.call(method, params).await.is_err(), "peer {method}");
        }
    }
    // Nobody grants it but the owner, the holder included.
    let grant = json!({"id": again_id, "enabled": true});
    let holder = world.client(&holder).await;
    assert!(holder.call("tickets.proposals", json!({})).await.is_ok());
    let error = holder.call("remote.setTicketApprovals", grant).await;
    assert!(error.is_err());
    for wrong in [
        json!({"id": again_id}),
        json!({"id": again_id, "enabled": "yes"}),
        json!({"id": "", "enabled": true}),
        json!({"id": "unknown", "enabled": true}),
        json!({"id": again_id, "enabled": true, "scope": "x"}),
    ] {
        let answer = owner.call("remote.setTicketApprovals", wrong.clone()).await;
        assert!(answer.is_err(), "{wrong}");
    }
    assert!(world.posts.lock().unwrap().is_empty());
    world.hub.shutdown().unwrap();
}

#[tokio::test]
async fn the_owner_sees_which_devices_may_decide_and_phones_hear_of_a_change() {
    let world = World::new().await;
    let owner = world.client("ticket-owner").await;
    let (_, full) = world.phone(Scope::Operator);
    let (triage_secret, triage) = world.phone(Scope::Triage);
    let phone = world.client(&triage_secret).await;
    let mut heard = phone.events();
    phone
        .topics(["tickets.proposalsChanged".to_owned()].into())
        .await
        .unwrap();
    // A record from before this right, with a value nobody wrote.
    world.edit(&triage, |r| {
        r.metadata.insert("approvesTickets".into(), json!(true));
    });
    let grant = json!({"id": full, "enabled": true});
    owner
        .call("remote.setTicketApprovals", grant)
        .await
        .unwrap();
    let change = tokio::time::timeout(std::time::Duration::from_secs(5), heard.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(change.topic, "tickets.proposalsChanged");
    let rows = owner.call("remote.tokensList", json!({})).await.unwrap();
    let row = |id: &str| {
        let rows = rows.as_array().unwrap();
        rows.iter().find(|r| r["id"] == id).unwrap().clone()
    };
    let (full, triage) = (row(&full), row(&triage));
    assert_eq!(
        (&full["approvesTickets"], &full["mayApproveTickets"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(
        (&triage["approvesTickets"], &triage["mayApproveTickets"]),
        (&json!(false), &json!(false))
    );
    assert!(full["deviceName"].as_str().unwrap().starts_with("iPhone"));
    world.hub.shutdown().unwrap();
}
