//! A Triage device's message to a session that runs with its permission checks
//! off is refused by the hub, wherever the session is, unless the owner
//! allowed it when pairing (`services::sessions::full_access`).
use super::*;
use crate::{auth, client::Client, federation::Peer, pairing};

const SEND: &str = workspacer_kernel::methods::SESSIONS_SEND_MESSAGE;
const SNAPSHOT: &str = workspacer_kernel::methods::SESSIONS_SNAPSHOT;

/// The methods that hand a session words, with params that do.
fn messages(session: &str) -> Vec<(&'static str, Value)> {
    vec![
        (SEND, json!({"sessionId":session,"text":"run it"})),
        (
            "sessions.queueAdd",
            json!({"sessionId":session,"text":"run it"}),
        ),
        (
            "sessions.queueUpdate",
            json!({"sessionId":session,"id":"q","text":"run it"}),
        ),
        (
            "sessions.queueSendNow",
            json!({"sessionId":session,"id":"q"}),
        ),
        ("sessions.queueResume", json!({"sessionId":session})),
        ("sessions.continueAtReset", json!({"sessionId":session})),
        ("sessions.endAndResume", json!({"sessionId":session})),
        (
            "sessions.approve",
            json!({"sessionId":session,"decision":"no","reason":"run it"}),
        ),
    ]
}
/// What a Triage device may still do to it.
fn controls(session: &str) -> Vec<(&'static str, Value)> {
    vec![
        (
            "sessions.signal",
            json!({"sessionId":session,"signal":"interrupt"}),
        ),
        (
            "sessions.approve",
            json!({"sessionId":session,"decision":"yes"}),
        ),
        (
            "sessions.approveSame",
            json!({"items":[{"sessionId":session,"requestId":"r"}]}),
        ),
        ("sessions.queueClear", json!({"sessionId":session})),
    ]
}
fn answering(mut options: Options) -> Options {
    for (method, _) in messages("").into_iter().chain(controls("")) {
        if !options.registrar.contains(method) {
            options = options.handler(method, |_, _| async { Ok(json!("reached")) });
        }
    }
    options
}
fn paired(tokens: &std::path::Path, scope: auth::Scope, drives_full_access: bool) -> String {
    let grant = pairing::Grant {
        scope,
        drives_full_access,
    };
    let (code, _) = pairing::mint(tokens, grant).unwrap();
    pairing::pair(tokens, &code).unwrap().unwrap().0
}
fn refused(answer: Result<Value>, method: &str) {
    let error = answer.unwrap_err().to_string();
    assert!(
        error.starts_with("This ") && error.contains("paired with Triage"),
        "{method}: {error}"
    );
}

#[tokio::test]
async fn a_triage_device_reaches_only_sessions_that_ask_unless_allowed_at_pairing() {
    let directory = tempfile::tempdir().unwrap();
    let tokens = directory.path().join("tokens.json");
    let mut options = answering(Options::default());
    options.scoped_tokens = Some(tokens.clone());
    options.token = "owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    {
        let mut rows = options.session_snapshots.write().unwrap();
        for (id, mut row) in [
            ("asks", json!({"livePermissionMode":"default"})),
            ("free", json!({"livePermissionMode":"bypassPermissions"})),
            ("codex", json!({"settings":{"permissionMode":"yolo"}})),
            (
                "juno",
                json!({"lookout":true,"settings":{"permissionMode":"default"}}),
            ),
            ("silent", json!({})),
        ] {
            row["sessionId"] = id.into();
            rows.insert(id.into(), row);
        }
    }
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let connect = async |token: &str| {
        Client::connect_remote(&format!("ws://{address}/bus"), token)
            .await
            .unwrap()
    };
    let phone = connect(&paired(&tokens, auth::Scope::Triage, false)).await;
    let allowed = connect(&paired(&tokens, auth::Scope::Triage, true)).await;
    let full = connect(&paired(&tokens, auth::Scope::Operator, false)).await;
    // The assistant starts its next conversation with full access whatever
    // this one runs with; one the hub knows nothing of is refused too.
    for session in ["free", "codex", "juno", "silent", "unlisted"] {
        for (method, params) in messages(session) {
            refused(phone.call(method, params.clone()).await, method);
            for client in [&allowed, &full] {
                assert_eq!(
                    client.call(method, params.clone()).await.unwrap(),
                    "reached"
                );
            }
        }
        for (method, params) in controls(session) {
            assert_eq!(phone.call(method, params).await.unwrap(), "reached");
        }
    }
    for (method, params) in messages("asks") {
        assert_eq!(phone.call(method, params).await.unwrap(), "reached");
    }
    // A link shared before pairing codes, and the device session traded for
    // it, are Triage devices too.
    let link = auth::mint(&tokens, auth::Scope::Triage, "Remote Control: triage").unwrap();
    let (traded, _) = auth::mint_session(&tokens, auth::Scope::Triage, &link.id()).unwrap();
    for token in [&link.token, &traded] {
        refused(
            connect(token)
                .await
                .call(SEND, json!({"sessionId":"free","text":"x"}))
                .await,
            SEND,
        );
    }
    hub.shutdown().unwrap();
}

#[tokio::test]
async fn a_linked_hubs_session_is_held_to_it_by_the_hub_the_phone_is_on() {
    // The far hub sees only the link, an owner's credential: it lets all of
    // these through, so what refuses is the near one.
    let mut far = answering(Options::default()).handler(SNAPSHOT, |_, params| async move {
        match params["sessionId"].as_str() {
            Some("free") => Ok(json!({"livePermissionMode":"bypassPermissions"})),
            Some("asks") => Ok(json!({"livePermissionMode":"default"})),
            Some("silent") => Ok(json!({})),
            _ => Err(anyhow!("unknown session")),
        }
    });
    far.token = "far".into();
    far.listen = Some("127.0.0.1:0".parse().unwrap());
    let far = Hub::start(far).unwrap();
    let far_address = far.ready().await.unwrap().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let tokens = directory.path().join("tokens.json");
    let near = Hub::start(Options {
        scoped_tokens: Some(tokens.clone()),
        token: "near".into(),
        listen: Some("127.0.0.1:0".parse().unwrap()),
        federation_peers: vec![Peer {
            name: "far".into(),
            url: format!("ws://{far_address}/bus"),
            token: "far".into(),
            dispatch: false,
        }],
        ..Options::default()
    })
    .unwrap();
    let address = near.ready().await.unwrap().unwrap();
    let connect = async |allowed: bool| {
        let token = paired(&tokens, auth::Scope::Triage, allowed);
        Client::connect_remote(&format!("ws://{address}/bus"), &token)
            .await
            .unwrap()
    };
    let (phone, allowed) = (connect(false).await, connect(true).await);
    let link = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let links = phone.call("federation.peers", Value::Null).await.unwrap();
            if links[0]["connected"] == true {
                return links[0].clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(link["version"], crate::version::current());
    let at = |method: &str| format!("hub:far/{method}");
    for (method, params) in messages("free") {
        refused(phone.call(&at(method), params.clone()).await, method);
        assert_eq!(allowed.call(&at(method), params).await.unwrap(), "reached");
    }
    refused(
        phone
            .call(&at(SEND), json!({"sessionId":"silent","text":"x"}))
            .await,
        SEND,
    );
    // It answered nothing about this one, so nothing is sent.
    let gone = json!({"sessionId":"gone","text":"x"});
    assert!(phone.call(&at(SEND), gone).await.is_err());
    for (method, params) in messages("asks").into_iter().chain(controls("free")) {
        assert_eq!(phone.call(&at(method), params).await.unwrap(), "reached");
    }
    near.shutdown().unwrap();
    far.shutdown().unwrap();
}

/// A hub-only control plane lists no sessions: the Node that runs them is told
/// whether the caller may, and refuses for it.
#[tokio::test]
async fn a_node_is_told_and_one_that_would_not_be_is_not_asked() {
    let directory = tempfile::tempdir().unwrap();
    let tokens = directory.path().join("tokens.json");
    let central = Hub::start(Options {
        control_plane_only: true,
        scoped_tokens: Some(tokens.clone()),
        token: "central".into(),
        listen: Some("127.0.0.1:0".parse().unwrap()),
        ..Options::default()
    })
    .unwrap();
    let address = central.ready().await.unwrap().unwrap();
    let connect = async |allowed: bool| {
        let token = paired(&tokens, auth::Scope::Triage, allowed);
        Client::connect_remote(&format!("ws://{address}/bus"), &token)
            .await
            .unwrap()
    };
    let (phone, allowed) = (connect(false).await, connect(true).await);
    let provide = async |wants_caller_context: bool| {
        let mut provider = central.handle().connect().await.unwrap();
        provider.recv().await.unwrap();
        provider
            .send(Frame {
                methods: vec![SEND.into(), "sessions.signal".into()],
                wants_caller_context,
                ..Frame::op("register")
            })
            .unwrap();
        assert_eq!(provider.recv().await.unwrap().methods.len(), 2);
        provider
    };
    let message = json!({"sessionId":"free","text":"x"});
    let old = provide(false).await;
    refused(phone.call(SEND, message.clone()).await, SEND);
    drop(old);
    let mut node = provide(true).await;
    let mut proofs = Vec::new();
    for (client, method) in [
        (&phone, SEND),
        (&allowed, SEND),
        (&phone, "sessions.signal"),
    ] {
        let calling = tokio::spawn({
            let (client, message) = (client.clone(), message.clone());
            async move { client.call(method, message).await }
        });
        let asked = node.recv().await.unwrap();
        node.send(Frame {
            id: asked.id,
            result: Some(Value::Null),
            ..Frame::op("result")
        })
        .unwrap();
        calling.await.unwrap().unwrap();
        proofs.push(asked.provider_caller.unwrap());
    }
    let said: Vec<_> = proofs.iter().map(|p| p.drives_full_access).collect();
    assert_eq!(said, [Some(false), Some(true), None]);

    // The Node: no session of that name here, so what it was told decides.
    let worker = Hub::start(answering(Options::default())).unwrap();
    worker.ready().await.unwrap();
    let relayed = async |proof: &crate::protocol::ProviderCaller| {
        let scope = crate::provider_relay::Scope::Full;
        let connection = worker
            .handle()
            .connect_provider_caller(proof.clone(), scope)
            .await
            .unwrap();
        Client::from_connection(connection)
            .call(SEND, message.clone())
            .await
    };
    refused(relayed(&proofs[0]).await, SEND);
    assert_eq!(relayed(&proofs[1]).await.unwrap(), "reached");
    // An upstream from before it says nothing, which allows nothing.
    refused(relayed(&proofs[2]).await, SEND);
    // Only Triage can be said to hold it.
    let mut forged = proofs[1].clone();
    forged.scope = "operator".into();
    assert!(Identity::from_provider_caller(forged).is_err());
    worker.shutdown().unwrap();
    central.shutdown().unwrap();
}
