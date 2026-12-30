use super::*;
#[tokio::test]
async fn cancellation_is_caller_owned_and_broker_deadline_notifies_only_negotiated_provider() {
    for negotiated in [false, true] {
        let options = Options {
            call_timeout: Duration::from_millis(300),
            ..Options::default()
        };
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        let handle = hub.handle();
        let mut provider = handle.connect().await.unwrap();
        provider.recv().await.unwrap();
        provider
            .send(Frame {
                methods: vec!["fixture.wait".into()],
                wants_caller_context: negotiated,
                ..Frame::op("register")
            })
            .unwrap();
        provider.recv().await.unwrap();
        let mut caller = handle.connect().await.unwrap();
        caller.recv().await.unwrap();
        let mut stranger = handle.connect().await.unwrap();
        stranger.recv().await.unwrap();
        caller
            .send(Frame {
                id: "owned".into(),
                method: "fixture.wait".into(),
                ..Frame::op("call")
            })
            .unwrap();
        let first = provider.recv().await.unwrap();
        stranger
            .send(Frame {
                id: "owned".into(),
                provider_caller: Some(Identity::host("forgery").provider_caller(caller.id)),
                ..Frame::op("cancel")
            })
            .unwrap();
        // FIFO command admission guarantees the forgery is processed first.
        provider
            .send(Frame {
                id: first.id,
                result: Some(json!({"retained":true})),
                ..Frame::op("result")
            })
            .unwrap();
        assert_eq!(
            caller.recv().await.unwrap().result,
            Some(json!({"retained":true}))
        );
        caller
            .send(Frame {
                id: "expires".into(),
                method: "fixture.wait".into(),
                ..Frame::op("call")
            })
            .unwrap();
        let second = provider.recv().await.unwrap();
        let expired = tokio::time::timeout(Duration::from_secs(2), caller.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(expired.error.contains("timed out"));
        if negotiated {
            let canceled = provider.recv().await.unwrap();
            assert_eq!(canceled.op, "cancel");
            assert_eq!(canceled.id, second.id);
            assert_eq!(canceled.caller_context_version, 1);
        } else {
            assert!(
                tokio::time::timeout(Duration::from_millis(40), provider.recv())
                    .await
                    .is_err()
            );
        }
        hub.shutdown().unwrap();
    }
}
#[tokio::test]
async fn negotiated_provider_observes_idle_caller_release() {
    let hub = Hub::start(Options::default()).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let mut provider = handle.connect().await.unwrap();
    provider.recv().await.unwrap();
    provider
        .send(Frame {
            methods: vec!["fixture.echo".into()],
            wants_caller_context: true,
            ..Frame::op("register")
        })
        .unwrap();
    provider.recv().await.unwrap();
    let mut caller = handle.connect().await.unwrap();
    caller.recv().await.unwrap();
    let id = caller.id;
    drop(caller);
    let closed = tokio::time::timeout(Duration::from_secs(2), provider.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed.op, "callerClosed");
    assert_eq!(closed.id, id.to_string());
    assert_eq!(closed.caller_context_version, 1);
    assert!(closed.provider_caller.is_none());
    hub.shutdown().unwrap();
}
#[tokio::test]
async fn negotiated_context_replaces_forgery_and_preserves_scope_and_lease_identity() {
    let directory = tempfile::tempdir().unwrap();
    let tokens = directory.path().join("tokens.json");
    let view = crate::auth::mint(&tokens, crate::auth::Scope::View, "viewer").unwrap();
    let operator =
        crate::auth::mint(&tokens, crate::auth::Scope::Operator, "session:manager").unwrap();
    let options = Options {
        token: "central-owner".into(),
        scoped_tokens: Some(tokens),
        control_plane_only: true,
        ..Options::default()
    };
    let central = Hub::start(options).unwrap();
    central.ready().await.unwrap();
    let handle = central.handle();
    let mut provider = handle.connect().await.unwrap();
    provider.recv().await.unwrap();
    provider
        .send(Frame {
            methods: vec!["config.get".into()],
            wants_caller_context: true,
            ..Frame::op("register")
        })
        .unwrap();
    assert_eq!(provider.recv().await.unwrap().caller_context_version, 1);
    let mut viewer = handle
        .connect_authenticated(view.token.clone(), false)
        .await
        .unwrap();
    viewer.recv().await.unwrap();
    let fake = Identity::host("forged-owner").provider_caller(999);
    viewer
        .send(Frame {
            id: "view-call".into(),
            method: "config.get".into(),
            provider_caller: Some(fake),
            ..Frame::op("call")
        })
        .unwrap();
    let forwarded = provider.recv().await.unwrap();
    let proof = forwarded.provider_caller.unwrap();
    assert_eq!(proof.connection_id, viewer.id);
    assert_eq!(proof.scope, "view");
    assert!(!proof.authenticated_host);
    assert!(!proof.may_assert_session);
    assert_eq!(proof.token_id, crate::auth::fingerprint(&view.token));
    let downstream=Hub::start(Options::default().handler("config.get",|caller,_|async move{Ok(json!({"scope":caller.scope,"owner":caller.authenticated_host,"fingerprint":caller.token_id}))}).handler("desktop.fixture",|_,_|async{Ok(Value::Null)})).unwrap();
    downstream.ready().await.unwrap();
    let local = crate::client::Client::from_connection(
        downstream
            .handle()
            .connect_provider_caller(proof.clone(), crate::provider_relay::Scope::Full)
            .await
            .unwrap(),
    );
    assert_eq!(
        local.call("config.get", Value::Null).await.unwrap(),
        json!({"scope":"view","owner":false,"fingerprint":proof.token_id})
    );
    assert!(local.call("desktop.fixture", Value::Null).await.is_err());
    provider
        .send(Frame {
            id: forwarded.id,
            result: Some(json!({"ok":true})),
            ..Frame::op("result")
        })
        .unwrap();
    assert_eq!(viewer.recv().await.unwrap().id, "view-call");
    let mut facade = handle.connect_facade(operator.token.clone()).await.unwrap();
    facade.recv().await.unwrap();
    facade
        .send(Frame {
            id: "facade-call".into(),
            method: "config.get".into(),
            ..Frame::op("call")
        })
        .unwrap();
    let proof = provider.recv().await.unwrap().provider_caller.unwrap();
    assert_eq!(proof.scope, "operator");
    assert!(!proof.authenticated_host);
    assert!(proof.may_assert_session);
    let identity = Identity::from_provider_caller(proof.clone()).unwrap();
    assert!(identity.may_assert_session());
    assert!(!identity.authenticated_host());
    let sanitized = crate::admission::sanitize(
        &identity,
        "agents.dispatchReplay",
        json!({"dispatchId":"d","originKey":"forged"}),
    )
    .unwrap();
    assert_eq!(
        sanitized["originKey"],
        crate::auth::fingerprint(&operator.token)
    );
    local.close();
    downstream.shutdown().unwrap();
    central.shutdown().unwrap();
}
#[tokio::test]
async fn legacy_provider_frames_stay_unchanged_until_explicit_negotiation() {
    let hub = Hub::start(Options::default()).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let mut provider = handle.connect().await.unwrap();
    provider.recv().await.unwrap();
    provider
        .send(Frame {
            methods: vec!["fixture.echo".into()],
            ..Frame::op("register")
        })
        .unwrap();
    assert_eq!(provider.recv().await.unwrap().caller_context_version, 0);
    let mut caller = handle.connect().await.unwrap();
    caller.recv().await.unwrap();
    caller
        .send(Frame {
            id: "request".into(),
            method: "fixture.echo".into(),
            ..Frame::op("call")
        })
        .unwrap();
    let wire = serde_json::to_value(provider.recv().await.unwrap()).unwrap();
    assert!(wire.get("providerCaller").is_none());
    assert!(wire.get("callerContextVersion").is_none());
    assert!(wire.get("wantsCallerContext").is_none());
    hub.shutdown().unwrap();
}
#[tokio::test]
async fn a_relayed_ticket_decision_carries_the_device_the_central_hub_verified() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    let (secret, phone) =
        crate::auth::mint_session(&tokens, crate::auth::Scope::Operator, "").unwrap();
    let options = Options {
        token: "host".into(),
        scoped_tokens: Some(tokens.clone()),
        control_plane_only: true,
        ..Options::default()
    };
    let central = Hub::start(options).unwrap();
    central.ready().await.unwrap();
    let handle = central.handle();
    let mut provider = handle.connect().await.unwrap();
    provider.recv().await.unwrap();
    let method = workspacer_kernel::methods::TICKETS_PROPOSALS;
    provider
        .send(Frame {
            methods: vec![method.into(), "config.get".into()],
            wants_caller_context: true,
            ..Frame::op("register")
        })
        .unwrap();
    provider.recv().await.unwrap();
    let mut device = handle
        .connect_authenticated(secret.clone(), false)
        .await
        .unwrap();
    device.recv().await.unwrap();
    let call = |method: &str| Frame {
        id: "call".into(),
        method: method.into(),
        ..Frame::op("call")
    };
    // Without the right the call never leaves the central hub.
    device.send(call(method)).unwrap();
    assert_eq!(device.recv().await.unwrap().op, "error");
    let right = crate::auth::DecisionRight::Tickets;
    crate::auth::set_decider(&tokens, &phone.id(), right, true).unwrap();
    device.send(call(method)).unwrap();
    let decision = provider.recv().await.unwrap().provider_caller.unwrap();
    assert!(!decision.authenticated_host);
    assert!(decision.ticket_decider.starts_with("Device (paired "));
    // Any other call says nothing of it.
    device.send(call("config.get")).unwrap();
    let other = provider.recv().await.unwrap().provider_caller.unwrap();
    assert_eq!(other.ticket_decider, "");
    let frame = serde_json::to_value(&other).unwrap();
    assert!(frame.get("ticketDecider").is_none(), "{frame}");

    let node = Hub::start(Options::default().handler(method, |caller, _| async move {
        Ok(json!({"decider": caller.decider, "owner": caller.authenticated_host}))
    }))
    .unwrap();
    node.ready().await.unwrap();
    let scope = crate::provider_relay::Scope::Full;
    let there = node.handle();
    let connect = |proof| there.connect_provider_caller(proof, scope);
    let relayed = crate::client::Client::from_connection(connect(decision.clone()).await.unwrap());
    assert_eq!(
        relayed.call(method, Value::Null).await.unwrap(),
        json!({"decider": decision.ticket_decider, "owner": false})
    );
    let edit = workspacer_kernel::methods::TICKETS_EDIT_PROPOSAL;
    assert!(relayed.call(edit, Value::Null).await.is_err());
    let plain = crate::client::Client::from_connection(connect(other).await.unwrap());
    assert!(plain.call(method, Value::Null).await.is_err());
    // Nothing but an operator device can be said to hold it.
    for change in [
        |p: &mut crate::protocol::ProviderCaller| p.scope = "triage".into(),
        |p: &mut crate::protocol::ProviderCaller| p.federated = true,
        |p: &mut crate::protocol::ProviderCaller| p.may_assert_session = true,
        |p: &mut crate::protocol::ProviderCaller| p.token_id = String::new(),
        |p: &mut crate::protocol::ProviderCaller| p.ticket_decider = "a\nb".into(),
        |p: &mut crate::protocol::ProviderCaller| {
            p.plugin_id = "acme".into();
            p.scope = String::new();
        },
    ] {
        let mut proof = decision.clone();
        change(&mut proof);
        assert!(
            Identity::from_provider_caller(proof.clone()).is_err(),
            "{proof:?}"
        );
    }
    node.shutdown().unwrap();
    central.shutdown().unwrap();
}

/// Reviewing and finishing a pull request is the owner's, at their own
/// connection or on a device they paired with Full control: by its record as
/// it is stored now, and by no other credential that has operator scope.
#[tokio::test]
async fn only_a_paired_full_control_device_shares_the_owners_pull_request_writes() {
    use crate::{auth::Scope, client::Client};
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    let mut options = Options {
        token: "host".into(),
        scoped_tokens: Some(tokens.clone()),
        control_plane_only: true,
        listen: Some("127.0.0.1:0".parse().unwrap()),
        ..Options::default()
    };
    for method in crate::auth::PULL_REQUEST_WRITES {
        options = options.handler(method, move |caller, _| async move {
            let in_person =
                crate::services::workspace::pull_requests::in_person(&caller, method).is_ok();
            Ok(json!([caller.decider, in_person]))
        });
    }
    let hub = Hub::start(options).unwrap();
    let url = format!("ws://{}/bus", hub.ready().await.unwrap().unwrap());
    let connect = async |secret: &str| Client::connect_remote(&url, secret).await.unwrap();
    let methods = crate::auth::PULL_REQUEST_WRITES;

    let owner = connect("host").await;
    let (secret, phone) = crate::auth::mint_session(&tokens, Scope::Operator, "").unwrap();
    let device = connect(&secret).await;
    for method in methods {
        assert_eq!(
            owner.call(method, json!({})).await.unwrap(),
            json!([null, true])
        );
        let answer = device.call(method, json!({})).await.unwrap();
        assert!(answer[0].as_str().unwrap().starts_with("Device (paired "));
        assert_eq!(answer[1], true);
        // Not on another machine.
        assert!(
            device
                .call(&format!("hub:peer/{method}"), json!({}))
                .await
                .is_err()
        );
    }
    // It is not let into anything else of the owner's.
    for method in ["tickets.comment", "app.diagnose", "browser.decideSite"] {
        assert!(device.call(method, json!({})).await.is_err(), "{method}");
    }

    let refused = async |secret: &str, who: &str| {
        let client = connect(secret).await;
        for method in methods {
            let error = client
                .call(method, json!({}))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("owner-only"), "{who} {method}: {error}");
        }
    };
    for scope in [Scope::Triage, Scope::View] {
        let (secret, _) = crate::auth::mint_session(&tokens, scope, "").unwrap();
        refused(&secret, "a smaller pairing").await;
    }
    // Operator scope alone is what a session's own token has too.
    let agent = crate::auth::mint(&tokens, Scope::Operator, "session:worker").unwrap();
    refused(&agent.token, "a session").await;
    let shared = crate::auth::mint(&tokens, Scope::Operator, "ci").unwrap();
    refused(&shared.token, "a token").await;

    // Its record is read for each call: one made less counts at once.
    crate::auth::update_records(&tokens, |records| {
        let row = records.iter_mut().find(|r| r.id() == phone.id()).unwrap();
        row.facade_authority = true;
        Ok(())
    })
    .unwrap();
    assert!(device.call(methods[1], json!({})).await.is_err());
    hub.shutdown().unwrap();
}
