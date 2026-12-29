use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use workspacer_hub::{Hub, Options};

#[tokio::test]
async fn health_hides_topology_and_websocket_checks_credentials_host_and_origin() {
    let mut options = Options::default().handler("fixture.echo", |_, p| async move { Ok(p) });
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "fixture-secret".into();
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let http = reqwest::Client::new();
    let public = http
        .get(format!("http://{address}/health"))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(public, json!({"status":"ok"}));
    let private = http
        .get(format!("http://{address}/health"))
        .bearer_auth("fixture-secret")
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(
        private["methodNames"],
        json!([
            "browser.act",
            "browser.close",
            "browser.decideSite",
            "browser.end",
            "browser.evaluate",
            "browser.forgetSite",
            "browser.input",
            "browser.list",
            "browser.logs",
            "browser.navigate",
            "browser.open",
            "browser.pick",
            "browser.screenshot",
            "browser.snapshot",
            "browser.unwatch",
            "browser.watch",
            "federation.addPeer",
            "federation.peerConfig",
            "federation.peers",
            "federation.removePeer",
            "federation.resumePeer",
            "files.upload",
            "fixture.echo",
            "fleet.dispatchTargets",
            "fleet.quiescence",
            "machine.power",
            "machine.stop",
            "plugins.tools",
            "remote.pairingCode",
            "remote.pairingInfo",
            "remote.setSharing",
            "remote.setSiteApprovals",
            "remote.setTicketApprovals",
            "remote.tailscaleInfo",
            "remote.tailscaleServe",
            "remote.tokenGetOrCreate",
            "remote.tokenRevoke",
            "remote.tokensList"
        ])
    );
    for (token, origin, host, status) in [
        ("bad", None, None, 401),
        (
            "fixture-secret",
            Some("https://attacker.example"),
            None,
            403,
        ),
        ("fixture-secret", Some("null"), None, 403),
        ("fixture-secret", None, Some("rebound.example"), 403),
    ] {
        let mut request = format!("ws://{address}/bus?token={token}")
            .into_client_request()
            .unwrap();
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert("origin", origin.parse().unwrap());
        }
        if let Some(host) = host {
            request.headers_mut().insert("host", host.parse().unwrap());
        }
        let error = tokio_tungstenite::connect_async(request).await.unwrap_err();
        match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                assert_eq!(response.status().as_u16(), status)
            }
            other => panic!("unexpected {other}"),
        }
    }
    for credential in ["Bearer wrong", "Basic invalid"] {
        let mut request = format!("ws://{address}/bus?token=fixture-secret")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", credential.parse().unwrap());
        assert!(tokio_tungstenite::connect_async(request).await.is_err());
    }
    let mut request = format!("ws://{address}/bus?token=fixture-secret")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", "http://localhost:3000".parse().unwrap());
    let (mut client, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    client.close(None).await.unwrap();
    hub.shutdown().unwrap();
}

#[tokio::test]
async fn actual_proxy_authorities_preserve_explicit_ports_and_host_pin_every_hub_route() {
    let root = tempfile::tempdir().unwrap();
    let mut options = Options::default();
    options.plugins_dir = Some(root.path().join("plugins"));
    options.plugin_examples_dir = Some(root.path().join("empty-examples"));
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "fixture-owner".into();
    options.trusted_hosts = vec!["node.ts.net".into()];
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let registry: serde_json::Value =
        serde_json::from_str(include_str!("../../../contracts/http-route-registry.json")).unwrap();
    let routes: Vec<_> = registry["routes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|route| route["server"] == "hub")
        .collect();
    assert!(routes.len() >= 30);
    for required in ["/bus", "/health", "/plugins"] {
        assert!(routes.iter().any(|route| route["pattern"] == required));
    }
    for route in routes {
        let pattern = route["pattern"].as_str().unwrap();
        let probe = pattern
            .split('/')
            .map(|part| {
                if part.starts_with(':') || part.starts_with('*') {
                    "fixture"
                } else {
                    part
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        for verb in route["verbs"].as_object().unwrap().keys() {
            let method = reqwest::Method::from_bytes(verb.as_bytes()).unwrap();
            for (host, blocked) in [("evil.example:443", true), ("node.ts.net:443", false)] {
                let response = http
                    .request(method.clone(), format!("http://{address}{probe}"))
                    .header("host", host)
                    .bearer_auth("fixture-owner")
                    .json(&json!({"url":"unsupported-fixture://invalid","id":"missing-fixture","pluginId":"missing-fixture"}))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(
                    response.status() == reqwest::StatusCode::FORBIDDEN,
                    blocked,
                    "{verb} {pattern} via {host}: {}",
                    response.status()
                );
            }
        }
    }
    for (host, origin, allowed) in [
        ("node.ts.net:443", "https://node.ts.net:443", true),
        ("node.ts.net:80", "http://node.ts.net:80", true),
        ("node.ts.net", "https://node.ts.net:443", false),
        ("node.ts.net:443", "https://node.ts.net", false),
        ("node.ts.net:443", "http://127.1", false),
        ("node.ts.net:443", "https://foreign.test:443", false),
        ("node.ts.net:443", "null", false),
    ] {
        let mut request = format!("ws://{address}/bus?token=fixture-owner")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert("host", host.parse().unwrap());
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        match tokio_tungstenite::connect_async(request).await {
            Ok((mut socket, _)) => {
                assert!(allowed, "{host} {origin}");
                socket.close(None).await.unwrap();
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert!(!allowed, "{host} {origin}: {}", response.status());
                assert_eq!(response.status().as_u16(), 403);
            }
            Err(error) => panic!("{host} {origin}: {error}"),
        }
    }
    hub.shutdown().unwrap();
}

#[tokio::test]
async fn server_mode_says_it_sleeps_and_serves_quiesce_status_to_operators_only() {
    let mut options = Options::default();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "fixture-secret".into();
    options.server_mode = Some(workspacer_hub::services::topology::idle_host::Config::default());
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let http = reqwest::Client::new();
    let public = http
        .get(format!("http://{address}/health"))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(public, json!({"status":"ok","sleepsWhenIdle":true}));
    let status = |token: Option<&'static str>| {
        let mut request = http.get(format!("http://{address}/debug/quiesce-status"));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        request.send()
    };
    assert_eq!(status(None).await.unwrap().status(), 401);
    assert_eq!(status(Some("bad")).await.unwrap().status(), 401);
    let body = status(Some("fixture-secret"))
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(body["serverMode"], true);
    assert_eq!(body["phase"], "ACTIVE", "a fresh host starts awake");
    assert_eq!(body["settings"]["idleGraceSeconds"], 120);
    assert_eq!(body["settings"]["sessionIdleMinutes"], 5);
    assert!(body["sockets"].is_object());
    hub.shutdown().unwrap();

    // Off by default: no field, no page.
    let mut options = Options::default();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "fixture-secret".into();
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    let off = http
        .get(format!("http://{address}/debug/quiesce-status"))
        .bearer_auth("fixture-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(off.status(), 404);
    hub.shutdown().unwrap();
}
