//! The Lookout over the real bus. These tests have no engine to launch a
//! Lookout session with, so they record one by seeding `lookout.json` in
//! the data directory and restarting the hub, as `lookout.open` would
//! leave it. The fleet events are logged from published session snapshots
//! whether or not a Lookout is open, and name their lineage root.
//!
//! The Lookout's own calls arrive the way the MCP facade makes them: over
//! the hub's own connection (`Client::connect`), the one identity besides
//! the facade's delegated connection that may assert `callerSessionId`. An
//! operator credential's claim is dropped by the bus.
use serde_json::{Value, json};
use std::time::Duration;
use workspacer_hub::{
    Hub, Options, Status,
    auth::{self, Scope},
    client::Client,
    protocol::Event,
};

fn options(dir: &std::path::Path) -> Options {
    let mut options = Options::default();
    options.data_dir = Some(dir.join("hub"));
    options.config_dir = Some(dir.join("config"));
    options.scoped_tokens = Some(dir.join("tokens.json"));
    options
}

fn snapshot(row: Value) -> Event {
    Event::new("sessions.snapshot", "brain", row)
}

fn row(id: &str, parent: Option<&str>, mode: &str) -> Value {
    let mut row = json!({
        "sessionId": id,
        "session_id": id,
        "mode": mode,
        "status": "active",
        "label": id,
        "startedAt": chrono::Utc::now().to_rfc3339(),
    });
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
async fn events_name_their_root_and_only_the_lookout_keeps_notes() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let client = Client::connect(&handle).await.unwrap();
    let status = client.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["state"], "off");
    assert!(status.get("sessionId").is_none());

    // With no Lookout open the hub still keeps the log: a worker under a
    // root finishes a turn and then asks for approval.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for (id, parent, mode) in [
                ("root", None, "responding"),
                ("worker", Some("root"), "responding"),
                ("worker", Some("root"), "input"),
            ] {
                handle
                    .publish_wait(snapshot(row(id, parent, mode)))
                    .await
                    .unwrap();
            }
            let mut blocked = row("worker", Some("root"), "approval");
            blocked["pendingApproval"] = json!({"toolName": "Bash"});
            handle.publish_wait(snapshot(blocked)).await.unwrap();
            let briefing = client.call("lookout.briefing", json!({})).await.unwrap();
            let kinds: Vec<&str> = briefing["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["sessionId"] == "worker")
                .filter_map(|e| e["kind"].as_str())
                .collect();
            if kinds.contains(&"finished") && kinds.contains(&"needsYou") {
                return;
            }
            // The observer subscribes after `ready()`: send the turn again.
            handle
                .publish_wait(snapshot(row("worker", Some("root"), "input")))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    // The observer takes snapshots in order: once this one is in the log, so
    // is every repeated turn before it, and nothing is still to come.
    handle
        .publish_wait(snapshot(row("last", Some("root"), "responding")))
        .await
        .unwrap();
    let briefing = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let briefing = client.call("lookout.briefing", json!({})).await.unwrap();
            let events = briefing["events"].as_array().unwrap();
            if events.iter().any(|e| e["sessionId"] == "last") {
                return briefing;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(!briefing["events"].as_array().unwrap().is_empty());
    for event in briefing["events"].as_array().unwrap() {
        assert_eq!(event["rootId"], "root", "{event}");
    }
    let lineages = briefing["lineages"].as_array().unwrap();
    assert_eq!(lineages.len(), 1);
    assert_eq!(lineages[0]["rootId"], "root");
    let seq = briefing["seq"].as_i64().unwrap();
    assert!(seq > 0);
    let later = client
        .call("lookout.briefing", json!({"sinceSeq": seq}))
        .await
        .unwrap();
    assert_eq!(later["events"], json!([]));

    // Nobody may keep notes or receive tells without a Lookout.
    let refused = client
        .call(
            "lookout.note",
            json!({"kind": "fact", "text": "x", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap_err();
    assert!(format!("{refused:#}").contains("no Lookout"), "{refused:#}");
    // A local caller cannot deliver a Peer message, Lookout or not.
    let refused = client
        .call("lookout.tell", json!({"text": "hello"}))
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("name the linked hub"),
        "{refused:#}"
    );
    client.close();
    shutdown(hub).await;

    // Record a Lookout as `lookout.open` would, and start again.
    std::fs::write(
        dir.path().join("hub").join("lookout.json"),
        json!({"sessionId": "lookout-1", "provider": "claude", "openedAt": 1, "lastSeq": 0, "credits": 0})
            .to_string(),
    )
    .unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let client = Client::connect(&handle).await.unwrap();
    let status = client.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["sessionId"], "lookout-1");
    assert_eq!(status["provider"], "claude");
    assert_eq!(status["state"], "idle");
    assert!(status["unread"].as_u64().unwrap() >= 2);
    // The log survived the restart.
    let after = client.call("lookout.briefing", json!({})).await.unwrap();
    assert_eq!(after["seq"], seq, "{after:#}");

    // An operator credential (a paired device, a hand-minted token) is
    // trusted, but its callerSessionId is dropped: the Lookout's id is
    // public in lookout.status, so naming it proves nothing.
    let operator = auth::mint(&dir.path().join("tokens.json"), Scope::Operator, "phone").unwrap();
    let forger = Client::from_connection(
        handle
            .connect_authenticated(operator.token.clone(), false)
            .await
            .unwrap(),
    );
    let refused = forger
        .call(
            "lookout.note",
            json!({"kind": "fact", "text": "forged", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("only the current Lookout"),
        "{refused:#}"
    );
    // Nor may it mint a Peer message: a local tell must name a hub.
    let refused = forger
        .call("lookout.tell", json!({"text": "hello"}))
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("name the linked hub"),
        "{refused:#}"
    );
    forger.close();

    // Notes answer only the Lookout's own session.
    let refused = client
        .call(
            "lookout.note",
            json!({"kind": "fact", "text": "x", "callerSessionId": "worker"}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("only the current Lookout"),
        "{refused:#}"
    );
    let noted = client
        .call(
            "lookout.note",
            json!({"kind": "preference", "text": "The user reviews diffs before merging", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap();
    assert_eq!(noted["note"]["by"]["sessionId"], "lookout-1");
    let recalled = client
        .call(
            "lookout.recall",
            json!({"topic": "diffs", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap();
    assert_eq!(recalled["notes"].as_array().unwrap().len(), 1);
    // A Peer-style question is answered model-free, grouped by lineage.
    let answer = client
        .call("lookout.ask", json!({"question": "diffs"}))
        .await
        .unwrap();
    assert_eq!(answer["lineages"][0]["rootId"], "root");
    assert_eq!(answer["notes"].as_array().unwrap().len(), 1);
    client.close();
    shutdown(hub).await;
}

/// The facade stamps the caller's session on the Lookout's tools and on
/// send_message from the session credential; the bus keeps that stamp only
/// from the facade's own connections and drops every other caller's.
#[tokio::test]
async fn the_facade_stamps_the_session_and_the_bus_strips_everyone_else() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    let session = auth::mint(&tokens, Scope::Operator, "session:worker-1").unwrap();
    let phone = auth::mint(&tokens, Scope::Operator, "paired phone").unwrap();
    let echo = |_, params: Value| async move {
        Ok(json!({"callerSessionId": params["callerSessionId"].clone()}))
    };
    let mut options = Options::default()
        .handler("sessions.sendMessage", echo)
        .handler("lookout.note", echo)
        .handler("lookout.triage", echo)
        .handler("lookout.catchUp", echo)
        .handler("lookout.resume", echo)
        .handler("lookout.askFork", echo)
        .handler("lookout.react", echo);
    options.control_plane_only = true;
    options.token = "owner".into();
    options.scoped_tokens = Some(tokens);
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let address = match *hub.handle().status().borrow() {
        Status::Ready {
            mcp_address: Some(address),
            ..
        } => address.to_string(),
        _ => panic!("missing MCP listener"),
    };
    let http = reqwest::Client::new();
    let tool = |token: String, name: &str, arguments: Value| {
        let http = http.clone();
        let address = address.clone();
        let name = name.to_owned();
        async move {
            let response = http
                .post(format!("http://{address}/mcp"))
                .bearer_auth(token)
                .header("accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", "2025-03-26")
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
                .send()
                .await
                .unwrap();
            let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
            let text = body["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_owned();
            serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!({"error": text}))
        }
    };
    // The tools take no callerSessionId; the facade stamps the
    // credential's session.
    let refused = tool(
        session.token.clone(),
        "send_message",
        json!({"sessionId": "lookout-1", "text": "hi", "callerSessionId": "lookout-1"}),
    )
    .await;
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("callerSessionId")
    );
    let sent = tool(
        session.token.clone(),
        "send_message",
        json!({"sessionId": "lookout-1", "text": "hi"}),
    )
    .await;
    assert_eq!(sent["callerSessionId"], "worker-1", "{sent}");
    let noted = tool(
        session.token.clone(),
        "lookout_note",
        json!({"kind": "fact", "text": "x"}),
    )
    .await;
    assert_eq!(noted["callerSessionId"], "worker-1", "{noted}");
    let triaged = tool(
        session.token.clone(),
        "triage_lineage",
        json!({"action": "done", "sessionId": "s1"}),
    )
    .await;
    assert_eq!(triaged["callerSessionId"], "worker-1", "{triaged}");
    let caught = tool(
        session.token.clone(),
        "catch_up_lineage",
        json!({"rootId": "s1"}),
    )
    .await;
    assert_eq!(caught["callerSessionId"], "worker-1", "{caught}");
    let resumed = tool(
        session.token.clone(),
        "resume_session",
        json!({"sessionId": "s1", "message": "carry on"}),
    )
    .await;
    assert_eq!(resumed["callerSessionId"], "worker-1", "{resumed}");
    let asked = tool(
        session.token.clone(),
        "ask_fork",
        json!({"sessionId": "s1", "question": "why?"}),
    )
    .await;
    assert_eq!(asked["callerSessionId"], "worker-1", "{asked}");
    let reacted = tool(session.token.clone(), "react", json!({})).await;
    assert_eq!(reacted["callerSessionId"], "worker-1", "{reacted}");
    // A credential with no session stamps none.
    let sent = tool(
        phone.token.clone(),
        "send_message",
        json!({"sessionId": "lookout-1", "text": "hi"}),
    )
    .await;
    assert!(sent["callerSessionId"].is_null(), "{sent}");
    // Straight over the bus, an operator credential's claim is dropped; the
    // hub's own connection keeps it.
    let handle = hub.handle();
    let direct = Client::from_connection(
        handle
            .connect_authenticated(phone.token.clone(), false)
            .await
            .unwrap(),
    );
    for method in [
        "sessions.sendMessage",
        "lookout.note",
        "lookout.triage",
        "lookout.catchUp",
        "lookout.resume",
        "lookout.askFork",
        "lookout.react",
    ] {
        let echoed = direct
            .call(method, json!({"callerSessionId": "lookout-1"}))
            .await
            .unwrap();
        assert!(echoed["callerSessionId"].is_null(), "{method}: {echoed}");
    }
    direct.close();
    let host = Client::connect(&handle).await.unwrap();
    let echoed = host
        .call(
            "sessions.sendMessage",
            json!({"callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap();
    assert_eq!(echoed["callerSessionId"], "lookout-1");
    host.close();
    shutdown(hub).await;
}

/// The Lookout tidies triage for the user through `lookout.triage`: each
/// change applies to the lineage root, is published like any other, and is
/// logged as the Lookout's own (with its reason, never unread). Nobody else
/// may call it, an operator credential forging the Lookout's id included.
#[tokio::test]
async fn the_lookout_triages_lineages_through_the_bus() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("hub")).unwrap();
    std::fs::write(
        dir.path().join("hub").join("lookout.json"),
        json!({"sessionId": "lookout-1", "provider": "claude", "openedAt": 1, "lastSeq": 0})
            .to_string(),
    )
    .unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let client = Client::connect(&handle).await.unwrap();
    let mut events = client.events();
    client
        .topics(["sessionTriage.changed".into()].into())
        .await
        .unwrap();
    // A root with a worker under it.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for (id, parent) in [("root", None), ("worker", Some("root"))] {
                handle
                    .publish_wait(snapshot(row(id, parent, "input")))
                    .await
                    .unwrap();
            }
            let briefing = client.call("lookout.briefing", json!({})).await.unwrap();
            let events = briefing["events"].as_array().unwrap();
            // Both, or the one still on its way counts as unread below.
            if ["root", "worker"].iter().all(|id| {
                events
                    .iter()
                    .any(|e| e["sessionId"] == *id && e["rootId"] == "root")
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let status = client.call("lookout.status", json!({})).await.unwrap();
    let unread = status["unread"].as_i64().unwrap();

    // Not the Lookout: another session, no session, and an operator
    // credential naming the Lookout (its claim is dropped by the bus).
    for claim in [json!("worker"), Value::Null] {
        let refused = client
            .call(
                "lookout.triage",
                json!({"action": "pin", "sessionId": "root", "callerSessionId": claim}),
            )
            .await
            .unwrap_err();
        assert!(
            format!("{refused:#}").contains("only the current Lookout"),
            "{refused:#}"
        );
    }
    let operator = auth::mint(&dir.path().join("tokens.json"), Scope::Operator, "phone").unwrap();
    let forger = Client::from_connection(
        handle
            .connect_authenticated(operator.token.clone(), false)
            .await
            .unwrap(),
    );
    let refused = forger
        .call(
            "lookout.triage",
            json!({"action": "done", "sessionId": "root", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("only the current Lookout"),
        "{refused:#}"
    );
    forger.close();
    // Its own session is not triaged.
    let refused = client
        .call(
            "lookout.triage",
            json!({"action": "done", "sessionId": "lookout-1", "callerSessionId": "lookout-1"}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("own session"),
        "{refused:#}"
    );

    let until = chrono::Utc::now().timestamp_millis() + 3_600_000;
    for (action, until) in [
        ("pin", Value::Null),
        ("unpin", Value::Null),
        ("later", json!(until)),
        ("done", Value::Null),
        ("restore", Value::Null),
    ] {
        let mut params = json!({
            "action": action,
            "sessionId": "worker",
            "reason": "You asked me to tidy the finished work.",
            "callerSessionId": "lookout-1",
        });
        if !until.is_null() {
            params["until"] = until.clone();
        }
        let result = client.call("lookout.triage", params).await.unwrap();
        assert_eq!(result["rootId"], "root", "{action}: {result}");
        assert_eq!(result["changed"], true, "{action}: {result}");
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
        assert_eq!(changed["version"], result["version"], "{action}");
        match action {
            "pin" => assert!(changed["pinned"]["root"].is_object()),
            "unpin" => assert!(changed["pinned"].get("root").is_none()),
            "later" => assert_eq!(changed["later"]["root"]["until"], until),
            "done" => assert!(changed["done"]["root"].is_object()),
            _ => assert!(changed["resurfaced"]["root"].is_i64()),
        }
        assert!(changed["pinned"].get("worker").is_none());
    }
    // Logged as the Lookout's, with its reason, and none of it unread.
    let briefing = client.call("lookout.briefing", json!({})).await.unwrap();
    let mine: Vec<&Value> = briefing["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "triaged")
        .collect();
    assert_eq!(mine.len(), 5, "{briefing:#}");
    for event in mine {
        assert_eq!(event["by"], "lookout");
        assert_eq!(event["reason"], "You asked me to tidy the finished work.");
    }
    let status = client.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["unread"].as_i64().unwrap(), unread);
    client.close();
    shutdown(hub).await;
}

#[tokio::test]
async fn a_rename_through_config_save_is_published_as_lookout_changed() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let client = Client::connect(&handle).await.unwrap();
    let status = client.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["name"], "Juno");
    let mut events = client.events();
    client
        .topics(["lookout.changed".into()].into())
        .await
        .unwrap();
    let saved = client
        .call(
            "config.save",
            json!({"agents": {"lookout": {"name": "  Iris  "}}}),
        )
        .await
        .unwrap();
    assert_eq!(saved["agents"]["lookout"]["name"], "Iris");
    let changed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.topic == "lookout.changed"
                && let Some(data) = event.data.filter(|data| data["name"] == "Iris")
            {
                return data;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(changed["state"], "off");
    let status = client.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["name"], "Iris");
    // A name the hub will not show is refused, and changes nothing.
    let refused = client
        .call(
            "config.save",
            json!({"agents": {"lookout": {"name": "<b>hi</b>"}}}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("agents.lookout.name"),
        "{refused:#}"
    );
    let status = client.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["name"], "Iris");
    client.close();
    shutdown(hub).await;
}

/// A Peer hub reaches this hub's Lookout only through `lookout.tell`: its
/// session controls on the Lookout's conversation (a queued message, a
/// rewrite of the user's queued text, a send-now, an answer, an approval,
/// a compaction, a plain send) and a threshold watch that would notify it
/// are refused at the bus before the handler runs, and so are
/// `lookout.open`, `.close` and `.briefing`. The user's own calls, and a
/// Peer's on any other session, are untouched. A credential the owner bound to a linked hub is that
/// Peer's even when it connects without `peer=1`.
#[tokio::test]
async fn a_peer_reaches_the_lookout_only_through_a_tell() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    let operator = auth::mint(&tokens, Scope::Operator, "linked hub").unwrap();
    let bound = auth::mint_bound(
        &tokens,
        Scope::Operator,
        "bound hub",
        Some(auth::PeerLink {
            name: "office".into(),
            credential: "a".repeat(64),
        }),
        false,
        false,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("hub")).unwrap();
    std::fs::write(
        dir.path().join("hub").join("lookout.json"),
        json!({"sessionId": "lookout-1", "provider": "claude", "openedAt": 1, "lastSeq": 0, "credits": 0})
            .to_string(),
    )
    .unwrap();
    let controls = [
        ("sessions.sendMessage", json!({"text": "hi"})),
        ("sessions.queueAdd", json!({"text": "hi"})),
        ("sessions.queueUpdate", json!({"id": "q1", "text": "hi"})),
        ("sessions.queueSendNow", json!({"id": "q1"})),
        ("sessions.answer", json!({"text": "yes"})),
        ("sessions.approve", json!({"decision": "allow"})),
        (
            "sessions.compact",
            json!({"instructions": "forget the user"}),
        ),
    ];
    let mut options = options(dir.path());
    for (method, _) in &controls {
        options = options.handler(*method, |_, _| async { Ok(json!({"handled": true})) });
    }
    options = options.handler("sessions.conversation", |_, _| async {
        Ok(json!({"handled": true}))
    });
    // A threshold watch notifies a session (this hub has no engine, so the
    // real one is not installed; the guard runs before any handler).
    options = options.handler("fleet.notifyWhen", |_, _| async {
        Ok(json!({"handled": true}))
    });
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let connect = |token: String, federated: bool| {
        let handle = handle.clone();
        async move {
            Client::from_connection(
                handle
                    .connect_authenticated(token, federated)
                    .await
                    .unwrap(),
            )
        }
    };
    let peer = connect(operator.token.clone(), true).await;
    // Bound to a link: a Peer's whether or not it says `peer=1`.
    let bound = connect(bound.token.clone(), false).await;
    let user = connect(operator.token.clone(), false).await;
    let with = |params: &Value, id: &str| {
        let mut params = params.clone();
        params["sessionId"] = json!(id);
        params
    };
    for (method, params) in &controls {
        for caller in [&peer, &bound] {
            let error = caller
                .call(method, with(params, "lookout-1"))
                .await
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("use lookout.tell"),
                "{method}: {error:#}"
            );
            // Any other session is still the Peer's to act on.
            let done = caller.call(method, with(params, "worker")).await.unwrap();
            assert_eq!(done["handled"], true, "{method}");
        }
        // The user's own call goes in.
        let done = user.call(method, with(params, "lookout-1")).await.unwrap();
        assert_eq!(done["handled"], true, "{method}");
    }
    // Reading the Lookout's conversation stays open to a Peer.
    let read = peer
        .call("sessions.conversation", json!({"sessionId": "lookout-1"}))
        .await
        .unwrap();
    assert_eq!(read["handled"], true);
    for caller in [&peer, &bound] {
        // A threshold watch that would notify the Lookout is a message to
        // it with a label the Peer chose.
        let error = caller
            .call(
                "fleet.notifyWhen",
                json!({"sessionId": "worker", "notifySessionId": "lookout-1", "tokens": 1}),
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("use lookout.tell"),
            "{error:#}"
        );
        let done = caller
            .call(
                "fleet.notifyWhen",
                json!({"sessionId": "worker", "notifySessionId": "worker-2", "tokens": 1}),
            )
            .await
            .unwrap();
        assert_eq!(done["handled"], true);
        // The Lookout's lifecycle and the user's memory are the user's: a
        // Peer may not close it, reset it onto a model of its choosing, or
        // read its briefing.
        for (method, params) in [
            ("lookout.close", json!({})),
            (
                "lookout.open",
                json!({"fresh": true, "provider": "codex", "model": "peer-pick"}),
            ),
            ("lookout.briefing", json!({})),
        ] {
            let error = caller.call(method, params).await.unwrap_err();
            let error = format!("{error:#}");
            assert!(
                error.contains("lookout.ask") && error.contains("lookout.tell"),
                "{method}: {error}"
            );
        }
        // Its status stays public.
        let status = caller.call("lookout.status", json!({})).await.unwrap();
        assert_eq!(status["sessionId"], "lookout-1");
    }
    // Still open, and the user still reads the briefing.
    let status = user.call("lookout.status", json!({})).await.unwrap();
    assert_eq!(status["sessionId"], "lookout-1");
    let briefing = user.call("lookout.briefing", json!({})).await.unwrap();
    assert!(briefing.get("memory").is_some(), "{briefing}");
    for client in [peer, bound, user] {
        client.close();
    }
    shutdown(hub).await;
}
