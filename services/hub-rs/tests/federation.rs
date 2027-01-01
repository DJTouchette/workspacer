use serde_json::json;
use std::{collections::BTreeSet, time::Duration};
use workspacer_hub::{
    Hub, Options,
    client::Client,
    federation::{Manager, Peer},
    protocol::Event,
};

#[tokio::test]
async fn router_checks_both_scopes_and_sanitizes_before_the_remote_hop() {
    use workspacer_hub::auth::{self, Scope};
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    let view = auth::mint(&tokens, Scope::View, "viewer").unwrap();
    let linked = auth::mint(&tokens, Scope::Operator, "linked peer").unwrap();
    let bound = auth::mint_bound(
        &tokens,
        Scope::Operator,
        "bound peer",
        Some(auth::PeerLink {
            name: "worker".into(),
            credential: "b".repeat(64),
        }),
        false,
        false,
    )
    .unwrap();
    let mut remote_options = Options::default()
        .handler("config.get", |caller, _| async move {
            Ok(json!({"host":caller.authenticated_host}))
        })
        .handler(
            "fleet.reportProgress",
            |_, params| async move { Ok(params) },
        );
    remote_options.listen = Some("127.0.0.1:0".parse().unwrap());
    remote_options.token = "link-fixture".into();
    let remote = Hub::start(remote_options).unwrap();
    let address = remote.ready().await.unwrap().unwrap();
    let mut options =
        Options::default().plugin_token("plugin-token", "fixture", vec!["fixture.*".into()]);
    options.scoped_tokens = Some(tokens);
    options.federation_peers = vec![Peer {
        name: "worker".into(),
        url: format!("ws://{address}/bus"),
        token: "link-fixture".into(),
        dispatch: false,
    }];
    let local = Hub::start(options).unwrap();
    local.ready().await.unwrap();
    let owner = Client::connect(&local.handle()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while owner.call("federation.peers", json!({})).await.unwrap()[0]["connected"] != true {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let viewer = Client::from_connection(
        local
            .handle()
            .connect_authenticated(view.token, false)
            .await
            .unwrap(),
    );
    assert_eq!(
        viewer
            .call("hub:worker/config.get", json!({}))
            .await
            .unwrap()["host"],
        false
    );
    assert!(
        viewer
            .call("hub:worker/config.save", json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("not authorized")
    );
    let result = viewer
        .call(
            "hub:worker/fleet.reportProgress",
            json!({"callerSessionId":"forged","message":"progress"}),
        )
        .await
        .unwrap();
    assert_eq!(result, json!({"message":"progress"}));
    let plugin = Client::from_connection(
        local
            .handle()
            .connect_authenticated("plugin-token".into(), false)
            .await
            .unwrap(),
    );
    assert!(
        plugin
            .call("hub:worker/config.get", json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("plugins may not")
    );
    assert!(
        owner
            .call("hub:worker/launch.spawn", json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("requires a configured execution service")
    );
    // The link reaches the worker hub as a Peer (the host credential,
    // federated): it may not name the reporting session there, so it cannot
    // report progress as one of that hub's workers.
    assert_eq!(
        owner
            .call(
                "hub:worker/fleet.reportProgress",
                json!({"callerSessionId":"worker-1","message":"progress"}),
            )
            .await
            .unwrap(),
        json!({"message":"progress"})
    );
    // Federation is one hop: a Peer hub (a federated identity, even an
    // operator) may not have this hub call another on its behalf, so it can
    // neither spend this hub's tell budget there nor pass on an ask.
    let peer = Client::from_connection(
        local
            .handle()
            .connect_authenticated(linked.token.clone(), true)
            .await
            .unwrap(),
    );
    for (method, params) in [
        ("hub:worker/lookout.tell", json!({"text":"hi","depth":0})),
        ("hub:worker/lookout.ask", json!({"question":"hi"})),
        ("hub:worker/config.get", json!({})),
    ] {
        let error = peer.call(method, params).await.unwrap_err().to_string();
        assert!(
            error.contains("may not relay federated calls"),
            "{method}: {error}"
        );
    }
    // Its own (unqualified) calls are untouched.
    assert!(peer.call("federation.peers", json!({})).await.is_ok());
    // A credential the owner bound to a link is that Peer's however it
    // connects: leaving out `peer=1` does not make it a local client.
    let bound = Client::from_connection(
        local
            .handle()
            .connect_authenticated(bound.token, false)
            .await
            .unwrap(),
    );
    let error = bound
        .call("hub:worker/config.get", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("may not relay federated calls"), "{error}");
    // The same (unbound) operator credential, connected locally, still
    // forwards: only a binding makes a credential a Peer's on its own.
    let operator = Client::from_connection(
        local
            .handle()
            .connect_authenticated(linked.token, false)
            .await
            .unwrap(),
    );
    assert_eq!(
        operator
            .call("hub:worker/config.get", json!({}))
            .await
            .unwrap()["host"],
        false
    );
    assert!(
        owner
            .call("hub:worker/hub:other/config.get", json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("invalid qualified")
    );
    local.shutdown().unwrap();
    remote.shutdown().unwrap();
}

async fn wait_state(manager: &Manager, connected: bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while manager.peers()[0].connected != connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn only_the_internal_federation_adapter_can_stamp_a_peer() {
    use workspacer_hub::protocol::Frame;
    let hub = Hub::start(Options::default()).unwrap();
    hub.ready().await.unwrap();
    let mut watcher = hub.handle().connect().await.unwrap();
    watcher.recv().await.unwrap();
    watcher
        .send(Frame {
            topics: vec!["sessions.*".into()],
            ..Frame::op("subscribe")
        })
        .unwrap();
    watcher.recv().await.unwrap();
    let mut publisher = hub.handle().connect().await.unwrap();
    publisher.recv().await.unwrap();
    let mut event = Event::new("sessions.updated", "fixture", json!({}));
    event.hub = "forged-peer".into();
    publisher
        .send(Frame {
            event: Some(event),
            ..Frame::op("publish")
        })
        .unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(2), watcher.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(frame.event.unwrap().hub.is_empty());
    let mut event = Event::new("sessions.updated", "fixture", json!({}));
    event.hub = "verified-peer".into();
    hub.handle().publish_wait(event).await.unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(2), watcher.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(frame.event.unwrap().hub, "verified-peer");
    hub.shutdown().unwrap();
}

#[test]
fn peer_files_preserve_credentials_and_fail_loudly_on_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.json");
    assert!(
        workspacer_hub::federation::load_peers(&path)
            .unwrap()
            .is_empty()
    );
    std::fs::write(
        &path,
        br#"[{"name":" worker ","url":" ws://localhost:7895/bus ","token":" padded-secret "}]"#,
    )
    .unwrap();
    let peers = workspacer_hub::federation::load_peers(&path).unwrap();
    assert_eq!(peers[0].name, "worker");
    assert_eq!(peers[0].token, " padded-secret ");
    assert!(!peers[0].dispatch);
    std::fs::write(&path, b"{broken").unwrap();
    assert!(workspacer_hub::federation::load_peers(&path).is_err());
    std::fs::write(
        &path,
        br#"[{"name":"x","url":"ws://localhost"},{"name":"x","url":"ws://localhost"}]"#,
    )
    .unwrap();
    assert!(workspacer_hub::federation::load_peers(&path).is_err());
}

#[tokio::test]
async fn two_hubs_forward_once_and_reconnect_without_replaying_calls() {
    let local = Hub::start(Options::default()).unwrap();
    local.ready().await.unwrap();
    let watcher = Client::connect(&local.handle()).await.unwrap();
    watcher
        .topics(BTreeSet::from(["sessions.*".into(), "layout.*".into()]))
        .await
        .unwrap();
    let mut events = watcher.events();
    let mut options =
        Options::default().handler("fixture.echo", |_, params| async move { Ok(params) });
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "federation-fixture".into();
    let remote = Hub::start(options).unwrap();
    let address = remote.ready().await.unwrap().unwrap();
    let mut manager = Manager::start(
        local.handle(),
        vec![Peer {
            name: "worker".into(),
            url: format!("ws://{address}/bus?peer=0"),
            token: "federation-fixture".into(),
            dispatch: false,
        }],
    )
    .unwrap();
    wait_state(&manager, true).await;
    assert!(!manager.dispatch_enabled("worker"));
    assert!(!manager.dispatch_enabled("unknown"));
    assert!(
        manager
            .forward("unknown", "fixture.echo", json!({}))
            .await
            .is_err()
    );
    assert_eq!(
        manager
            .forward("worker", "fixture.echo", json!("barrier"))
            .await
            .unwrap(),
        json!("barrier")
    );
    let mut already_forwarded = Event::new("sessions.updated", "fixture", json!({"id":"foreign"}));
    already_forwarded.hub = "third".into();
    remote
        .handle()
        .publish_wait(already_forwarded)
        .await
        .unwrap();
    remote
        .handle()
        .publish_wait(Event::new("layout.changed", "fixture", json!({})))
        .await
        .unwrap();
    remote
        .handle()
        .publish_wait(Event::new(
            "sessions.updated",
            "fixture",
            json!({"id":"owned","cwd":"/peer-only"}),
        ))
        .await
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.hub, "worker");
    assert_eq!(
        event.data.unwrap(),
        json!({"id":"owned","cwd":"/peer-only"})
    );
    assert!(!event.id.is_empty());
    // Selection, resolved limit and contradictory provider telemetry are
    // independent facts; the federation layer must not complete or reconcile
    // them. Equality is JSON semantics, not object-key/whitespace bytes.
    let owner_snapshot = json!({
        "sessionId":"remote-1","sparse":true,
        "requestedSelection":{"model":"opus","contextWindow":1000000},
        "resolvedContextWindow":1000000,
        "usage":{"contextTokens":356380,"contextLimit":1000000},
        "statusLine":{"contextWindowSize":200000,"contextUsedPct":178.19},
        "peer":{"sessionId":"remote-2","requestedSelection":{"model":"sonnet","contextWindow":null}}
    });
    remote
        .handle()
        .publish_wait(Event::new(
            "sessions.snapshot",
            "fixture",
            owner_snapshot.clone(),
        ))
        .await
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.hub, "worker");
    assert_eq!(event.data, Some(owner_snapshot));
    remote.shutdown().unwrap();
    wait_state(&manager, false).await;
    assert!(
        manager
            .forward("worker", "fixture.echo", json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("not submitted")
    );
    assert!(manager.peers()[0].last_seen > 0);
    let mut options =
        Options::default().handler("fixture.echo", |_, params| async move { Ok(params) });
    options.listen = Some(address);
    options.token = "federation-fixture".into();
    let replacement = Hub::start(options).unwrap();
    replacement.ready().await.unwrap();
    wait_state(&manager, true).await;
    manager
        .forward("worker", "fixture.echo", json!(null))
        .await
        .unwrap();
    replacement
        .handle()
        .publish_wait(Event::new(
            "sessions.updated",
            "fixture",
            json!({"id":"after-reconnect"}),
        ))
        .await
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.data.unwrap()["id"], "after-reconnect");
    manager.shutdown().await;
    assert!(!manager.peers()[0].connected);
    replacement.shutdown().unwrap();
    local.shutdown().unwrap();
}

/// Hub protocol (`protocol::HUB_PROTOCOL`): a federation link to a peer
/// whose hello states another protocol (here none: a build before the bus
/// renames) is refused with the reason on `federation.peers` and on a
/// qualified call, and this hub refuses an inbound link that asks for another
/// protocol or none.
#[tokio::test]
async fn peers_of_another_hub_protocol_are_refused_with_a_reason() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    use workspacer_hub::protocol::HUB_PROTOCOL;
    // An older peer: it accepts the link and greets without hubProtocol.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let old = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let hello = json!({"op":"hello","scope":"operator","methods":["*"]});
                let _ = socket.send(Message::Text(hello.to_string())).await;
                while socket.next().await.is_some_and(|m| m.is_ok()) {}
            });
        }
    });
    let mut options = Options::default();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "protocol-owner".into();
    options.federation_peers = vec![Peer {
        name: "old".into(),
        url: format!("ws://{old}/bus"),
        token: "old-token".into(),
        dispatch: true,
    }];
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let owner = Client::connect(&hub.handle()).await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let peers = owner.call("federation.peers", json!({})).await.unwrap();
            if let Some(error) = peers[0]["error"].as_str() {
                assert_eq!(peers[0]["connected"], false);
                return error.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        error,
        format!(
            "peer old runs an older Workspacer (hub protocol 1, this hub speaks {HUB_PROTOCOL}); update both hubs to the same release"
        )
    );
    let refused = owner
        .call("hub:old/sessions.snapshots", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("older Workspacer"), "{refused}");

    // Inbound: a link that states no protocol, or another one, is refused
    // with the reason; this build's protocol is accepted.
    for (query, accepted) in [
        ("peer=1".to_owned(), false),
        ("peer=1&hubProtocol=1".to_owned(), false),
        (format!("peer=1&hubProtocol={}", HUB_PROTOCOL + 1), false),
        (format!("peer=1&hubProtocol={HUB_PROTOCOL}"), true),
    ] {
        let mut request = format!("ws://{address}/bus?{query}")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", "Bearer protocol-owner".parse().unwrap());
        match tokio_tungstenite::connect_async(request).await {
            Ok((mut socket, _)) => {
                assert!(accepted, "{query} was accepted");
                let Some(Ok(Message::Text(hello))) = socket.next().await else {
                    panic!("no hello");
                };
                let hello: serde_json::Value = serde_json::from_str(&hello).unwrap();
                assert_eq!(hello["hubProtocol"], HUB_PROTOCOL);
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert!(!accepted, "{query} was refused");
                assert_eq!(response.status(), 409);
                let body = String::from_utf8(response.into_body().unwrap_or_default()).unwrap();
                assert!(
                    body.starts_with("a federation peer runs a")
                        && body.contains(&format!("this hub speaks {HUB_PROTOCOL}")),
                    "{body}"
                );
            }
            Err(error) => panic!("{query}: {error}"),
        }
    }
    owner.close();
    hub.shutdown().unwrap();
}

/// A link that cannot connect says why, in words that say what to do, and
/// never names its credential.
#[tokio::test]
async fn a_link_that_cannot_connect_says_why() {
    let mut options = Options::default();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "right".into();
    let far = Hub::start(options).unwrap();
    let address = far.ready().await.unwrap().unwrap();
    // A port that was just free: nothing listens there.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_address = closed.local_addr().unwrap();
    drop(closed);
    let peer = |name: &str, url: String| Peer {
        name: name.into(),
        url,
        token: "wrong-secret".into(),
        dispatch: false,
    };
    let mut options = Options::default();
    options.federation_peers = vec![
        peer("token", format!("ws://{address}/bus")),
        peer("closed", format!("ws://{closed_address}/bus")),
        peer("path", format!("ws://{address}/nothing-here")),
    ];
    let near = Hub::start(options).unwrap();
    near.ready().await.unwrap();
    let owner = Client::connect(&near.handle()).await.unwrap();
    let peers = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let peers = owner.call("federation.peers", json!({})).await.unwrap();
            let peers = peers.as_array().unwrap().clone();
            if peers.iter().all(|peer| peer["error"].is_string()) {
                return peers;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    for (name, reason) in [
        ("token", "refused this token"),
        ("closed", "nothing is listening"),
        ("path", "no Workspacer hub answers"),
    ] {
        let peer = peers.iter().find(|peer| peer["name"] == name).unwrap();
        let error = peer["error"].as_str().unwrap();
        assert!(error.contains(reason), "{name}: {error}");
        assert!(!error.contains("wrong-secret"), "{name}: {error}");
        assert_eq!(peer["connected"], false);
        let method = format!("hub:{name}/sessions.snapshots");
        let error = owner.call(&method, json!({})).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains(reason), "{name}: {error}");
    }
    owner.close();
    near.shutdown().unwrap();
    far.shutdown().unwrap();
}

/// Deleting a linked machine's session is that hub's work; the marks this hub
/// keeps under the session's qualified id go with it, and only once it is
/// deleted there.
#[tokio::test]
async fn deleting_a_linked_session_clears_this_hubs_marks_for_it() {
    let mut options = Options::default().handler("sessions.forget", |_, params| async move {
        anyhow::ensure!(
            params["sessionId"] == "gone",
            "This session is still running"
        );
        Ok(json!({"ok": true}))
    });
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "federation-fixture".into();
    let far = Hub::start(options).unwrap();
    let address = far.ready().await.unwrap().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut options = Options::default();
    options.data_dir = Some(data.path().into());
    options.federation_peers = vec![Peer {
        name: "studio".into(),
        url: format!("ws://{address}/bus"),
        token: "federation-fixture".into(),
        dispatch: false,
    }];
    let near = Hub::start(options).unwrap();
    near.ready().await.unwrap();
    let owner = Client::connect(&near.handle()).await.unwrap();
    for id in ["hub:studio/gone", "hub:studio/live"] {
        for method in ["sessionRead.mark", "sessionTriage.pin"] {
            let marked = owner.call(method, json!({"sessionId": id})).await;
            marked.unwrap_or_else(|error| panic!("{method} {id}: {error}"));
        }
    }
    // Its rows reach this hub's sidebar under their own id, its finished turns
    // under the one the clients list it by.
    let listed = async |id: &str| {
        let open = owner.call("sessionOpen.get", json!({})).await.unwrap();
        let unseen = owner.call("sessionSeen.get", json!({})).await.unwrap();
        (
            open["open"].get(id).is_some(),
            unseen["unseen"].get(format!("hub:studio/{id}")).is_some(),
        )
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        while listed("gone").await != (true, true) || listed("live").await != (true, true) {
            for (id, mode) in [
                ("gone", "responding"),
                ("live", "responding"),
                ("gone", "input"),
                ("live", "input"),
            ] {
                let row = json!({"sessionId": id, "session_id": id, "mode": mode});
                let event = Event::new("sessions.snapshot", "fixture", row);
                far.handle().publish_wait(event).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let unseen = owner.call("sessionSeen.get", json!({})).await.unwrap();
    assert!(unseen["unseen"].get("live").is_none(), "{unseen}");
    let forget = async |id: &str| {
        let params = json!({"sessionId": id});
        owner.call("hub:studio/sessions.forget", params).await
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        while forget("gone").await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(forget("live").await.is_err());
    let pinned = owner.call("sessionTriage.get", json!({})).await.unwrap();
    let pinned: Vec<&String> = pinned["pinned"].as_object().unwrap().keys().collect();
    assert_eq!(pinned, ["hub:studio/live"]);
    let read = async |id: &str| {
        let mark = owner.call("sessionRead.get", json!({"sessionId": id}));
        mark.await.unwrap()["at"].clone()
    };
    assert!(read("hub:studio/gone").await.is_null());
    assert!(read("hub:studio/live").await.is_number());
    assert_eq!(listed("gone").await, (false, false));
    assert_eq!(listed("live").await, (true, true));
    owner.close();
    near.shutdown().unwrap();
    far.shutdown().unwrap();
}
