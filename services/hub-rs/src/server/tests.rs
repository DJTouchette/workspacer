use super::*;
use crate::{Hub, Options};
use std::net::IpAddr;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
#[tokio::test]
async fn browser_assets_preserve_public_shell_and_operator_entry_split() {
    let root = tempfile::tempdir().unwrap();
    let tokens = root.path().join("tokens.json");
    let view = crate::auth::mint(&tokens, crate::auth::Scope::View, "viewer").unwrap();
    let operator = crate::auth::mint(&tokens, crate::auth::Scope::Operator, "operator").unwrap();
    let mut options = Options::default();
    options.token = "owner-key".into();
    options.scoped_tokens = Some(tokens.clone());
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = hub.handle();
    let server = tokio::spawn(async move {
        serve(
            listener,
            handle,
            Listen::plain("owner-key", Some(tokens)),
            None,
            policy::TrustedHosts::default(),
        )
        .await
    });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");
    let mobile = client.get(format!("{base}/m")).send().await.unwrap();
    assert_eq!(mobile.status(), 200);
    assert!(mobile.text().await.unwrap().contains("push.subscribe"));
    // /m-next is usually reached over a tailnet: text goes out gzipped, and
    // an unchanged file revalidates as a bodyless 304.
    let store = format!("{base}/m-next/app.bundle.js");
    let module = client.get(&store).send().await.unwrap();
    let etag = module.headers()["etag"].to_str().unwrap().to_owned();
    assert!(module.headers().get("content-encoding").is_none());
    assert_eq!(module.headers()["cache-control"], "no-cache");
    let plain = module.text().await.unwrap();
    let packed = client
        .get(&store)
        .header("accept-encoding", "br;q=1, gzip;q=0.8")
        .send()
        .await
        .unwrap();
    assert_eq!(packed.headers()["content-encoding"], "gzip");
    assert_eq!(packed.headers()["vary"], "accept-encoding");
    assert_eq!(packed.headers()["etag"], etag.as_str());
    let bytes = packed.bytes().await.unwrap();
    assert!(bytes.len() * 2 < plain.len());
    let mut unpacked = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&bytes[..]), &mut unpacked)
        .unwrap();
    assert_eq!(unpacked, plain);
    let refused = client
        .get(&store)
        .header("accept-encoding", "gzip;q=0")
        .send()
        .await
        .unwrap();
    assert!(refused.headers().get("content-encoding").is_none());
    let unchanged = client
        .get(&store)
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(unchanged.status(), 304);
    assert_eq!(unchanged.headers()["etag"], etag.as_str());
    assert!(unchanged.bytes().await.unwrap().is_empty());
    let font = client
        .get(format!("{base}/m-next/fonts/Inter-Variable.woff2"))
        .header("accept-encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert!(font.headers().get("content-encoding").is_none());
    let shell = client
        .get(format!("{base}/m-next/"))
        .header("accept-encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert!(shell.headers().contains_key("content-security-policy"));
    let mut index = String::new();
    std::io::Read::read_to_string(
        &mut flate2::read::GzDecoder::new(&shell.bytes().await.unwrap()[..]),
        &mut index,
    )
    .unwrap();
    assert!(index.contains("src=\"./app.bundle.js\""));
    // The older pages and the terminal emulator go out the same way.
    for path in ["/m", "/xterm.js", "/remote"] {
        let get = || {
            client
                .get(format!("{base}{path}"))
                .bearer_auth(&operator.token)
        };
        let plain = get().send().await.unwrap();
        assert!(plain.headers().get("content-encoding").is_none());
        let plain = plain.bytes().await.unwrap();
        let packed = get()
            .header("accept-encoding", "gzip")
            .send()
            .await
            .unwrap();
        assert_eq!(packed.headers()["content-encoding"], "gzip", "{path}");
        assert_eq!(packed.headers()["vary"], "accept-encoding");
        let etag = packed.headers()["etag"].to_str().unwrap().to_owned();
        let mut unpacked = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::GzDecoder::new(&packed.bytes().await.unwrap()[..]),
            &mut unpacked,
        )
        .unwrap();
        assert_eq!(unpacked, plain);
        let held = get().header("if-none-match", etag).send().await.unwrap();
        assert_eq!(held.status(), 304);
        assert!(held.bytes().await.unwrap().is_empty());
    }
    // Not for someone it is refused to: the pairing page, never a 304.
    let refused = client
        .get(format!("{base}/remote"))
        .header("if-none-match", "\"0\"")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 401);
    let worker = client.get(format!("{base}/sw.js")).send().await.unwrap();
    assert_eq!(worker.headers()["service-worker-allowed"], "/");
    assert_eq!(worker.headers()["cache-control"], "no-cache");
    for path in ["/remote"] {
        assert_eq!(
            client
                .get(format!("{base}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            client
                .get(format!("{base}{path}"))
                .bearer_auth(&view.token)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            client
                .get(format!("{base}{path}"))
                .bearer_auth(&operator.token)
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            client
                .get(format!("{base}{path}?token=owner-key"))
                .header("authorization", "not-bearer")
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    // The full web client (/app) was removed with the Electron app.
    for path in ["/app", "/app/", "/app/index.html"] {
        assert_eq!(
            client
                .get(format!("{base}{path}"))
                .bearer_auth(&operator.token)
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    assert_eq!(
        client
            .get(format!("{base}/m"))
            .header("host", "rebound.example")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    server.abort();
    let _ = server.await;
    hub.shutdown().unwrap();
}
#[tokio::test]
async fn wildcard_listener_uses_actual_socket_for_rebinding_and_declared_proxy_exemption() {
    let mut options = Options::default();
    options.token = "owner-key".into();
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = hub.handle();
    let server = tokio::spawn(async move {
        serve(
            listener,
            handle,
            Listen::plain("owner-key", None),
            None,
            policy::TrustedHosts::parse(&["node.ts.net".into()]).unwrap(),
        )
        .await
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    assert_eq!(
        client
            .get(format!("{base}/m"))
            .header("host", "rebound.example")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .get(format!("{base}/m"))
            .header("host", "node.ts.net")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for (origin, allowed) in [
        ("https://node.ts.net", true),
        ("https://foreign.example", false),
        ("null", false),
    ] {
        let mut request = format!("ws://127.0.0.1:{port}/bus?token=owner-key")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("host", "node.ts.net".parse().unwrap());
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        let result = tokio_tungstenite::connect_async(request).await;
        assert_eq!(result.is_ok(), allowed, "{origin}");
        if let Ok((mut socket, _)) = result {
            let _ = socket.close(None).await;
        }
    }
    // Selecting a route does not send a UDP datagram. It gives us this machine's
    // actual non-loopback address, allowing the real accepted socket to be tested.
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    probe.connect("192.0.2.1:9").unwrap();
    let ip = probe.local_addr().unwrap().ip();
    assert!(matches!(ip, IpAddr::V4(_)) && !ip.is_loopback());
    assert_eq!(
        client
            .get(format!("http://{ip}:{port}/m"))
            .header("host", "lan.example")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let mut request = format!("ws://{ip}:{port}/bus?token=owner-key")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("host", "lan.example".parse().unwrap());
    request
        .headers_mut()
        .insert("origin", "http://lan.example".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let _ = socket.close(None).await;
    server.abort();
    let _ = server.await;
    hub.shutdown().unwrap();
}

/// A hub with one provider method, and its bus address.
async fn bus_fixture(reply: serde_json::Value) -> (Hub, String, tokio::task::JoinHandle<()>) {
    let mut options = Options::default();
    options.token = "fixture".into();
    let options = options.handler("fixture.big", move |_, _| {
        let reply = reply.clone();
        async move { Ok(reply) }
    });
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = hub.handle();
    let server = tokio::spawn(async move {
        let _ = serve(
            listener,
            handle,
            Listen::plain("fixture", None),
            None,
            policy::TrustedHosts::default(),
        )
        .await;
    });
    (hub, format!("ws://{address}/bus"), server)
}
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn dial(url: String) -> Socket {
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture".parse().unwrap());
    tokio_tungstenite::connect_async(request).await.unwrap().0
}
/// The next frame of `op`, and whether it came deflated.
async fn next(socket: &mut Socket, op: &str) -> (serde_json::Value, bool) {
    use tokio_tungstenite::tungstenite::Message;
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("a frame in time")
            .unwrap()
            .unwrap();
        let (text, packed) = match message {
            Message::Text(text) => (text, false),
            Message::Binary(bytes) => {
                let mut text = String::new();
                std::io::Read::read_to_string(
                    &mut flate2::read::DeflateDecoder::new(&bytes[..]),
                    &mut text,
                )
                .unwrap();
                (text, true)
            }
            _ => continue,
        };
        let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
        if frame["op"] == op {
            return (frame, packed);
        }
    }
}
async fn say(socket: &mut Socket, frame: serde_json::Value) {
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            frame.to_string(),
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_client_that_asks_gets_deflated_frames_and_fleet_rows_and_others_do_not() {
    let big = json!({"text":"transcript ".repeat(500)});
    let (hub, url, server) = bus_fixture(big.clone()).await;
    let mut plain = dial(url.clone()).await;
    let mut packed = dial(format!("{url}?z=deflate")).await;
    let mut phone = dial(format!("{url}?rows=fleet&z=deflate")).await;
    for socket in [&mut plain, &mut packed, &mut phone] {
        say(
            socket,
            json!({"op":"subscribe","topics":["sessions.snapshot"]}),
        )
        .await;
        next(socket, "subscribed").await;
        say(
            socket,
            json!({"op":"call","id":"1","method":"fixture.big","params":{}}),
        )
        .await;
    }
    for (socket, deflated) in [(&mut plain, false), (&mut packed, true), (&mut phone, true)] {
        let (frame, was) = next(socket, "result").await;
        assert_eq!((&frame["result"], was), (&big, deflated));
    }
    let row = json!({
        "sessionId":"a","mode":"idle","slashCommands":[{"name":"x"}],
        "statusLine":{"costUSD":1,"capabilities":{"skills":2,"inventory":{"skills":["s".repeat(2000)]}}},
    });
    hub.handle()
        .publish(crate::protocol::Event::new(
            "sessions.snapshot",
            "brain",
            row.clone(),
        ))
        .unwrap();
    for (socket, deflated) in [(&mut plain, false), (&mut packed, true)] {
        let (frame, was) = next(socket, "event").await;
        assert_eq!((&frame["event"]["data"], was), (&row, deflated));
    }
    // Slim enough to go as it is, and the same row the fleet list holds.
    let (frame, was) = next(&mut phone, "event").await;
    assert!(!was);
    assert_eq!(
        frame["event"]["data"],
        crate::services::sessions::service::fleet_list::fleet_view(row)
    );
    assert_eq!(frame["event"]["type"], "sessions.snapshot");
    server.abort();
    hub.shutdown().unwrap();
}

#[tokio::test]
async fn first_reads_in_the_dial_url_are_answered_unasked_and_nothing_else_is() {
    let (hub, url, server) = bus_fixture(json!({})).await;
    let dialled = |first: serde_json::Value| {
        let mut url = reqwest::Url::parse(&url).unwrap();
        url.query_pairs_mut()
            .append_pair("first", &first.to_string());
        dial(url.to_string())
    };
    let subscribe = json!({"op":"subscribe","topics":["fixture.*"]});
    let read = json!({"op":"call","id":"f1","method":"sessions.snapshots","params":{}});
    let mut socket = dialled(json!([subscribe, read])).await;
    // Said first, then the hello, then the answers, with nothing sent.
    let message = socket.next().await.unwrap().unwrap().into_text().unwrap();
    assert_eq!(message, r#"{"op":"first"}"#);
    next(&mut socket, "hello").await;
    next(&mut socket, "subscribed").await;
    // No provider here, but it was asked, and under the caller's own id.
    assert_eq!(next(&mut socket, "error").await.0["id"], "f1");
    // A URL may not do anything: one such frame and none of them is taken.
    for refused in [
        json!({"op":"call","id":"f2","method":"fixture.big","params":{}}),
        json!({"op":"publish","event":{"type":"fixture.x","data":{}}}),
    ] {
        let mut socket = dialled(json!([subscribe, refused])).await;
        next(&mut socket, "hello").await;
        assert!(
            tokio::time::timeout(Duration::from_millis(300), socket.next())
                .await
                .is_err()
        );
    }
    server.abort();
    hub.shutdown().unwrap();
}

#[tokio::test]
async fn a_call_is_taken_while_a_large_reply_is_still_being_written() {
    // Far more than the kernel buffers of an unread socket hold.
    let (hub, url, server) = bus_fixture(json!({"text":"x".repeat(12 << 20)})).await;
    let mut watcher = dial(url.clone()).await;
    say(
        &mut watcher,
        json!({"op":"subscribe","topics":["fixture.*"]}),
    )
    .await;
    next(&mut watcher, "subscribed").await;
    let mut slow = dial(url).await;
    next(&mut slow, "hello").await;
    say(
        &mut slow,
        json!({"op":"call","id":"1","method":"fixture.big","params":{}}),
    )
    .await;
    // `slow` reads nothing, so its reply cannot finish leaving the hub.
    tokio::time::sleep(Duration::from_millis(500)).await;
    say(
        &mut slow,
        json!({"op":"publish","event":{"type":"fixture.approved","data":{}}}),
    )
    .await;
    let (frame, _) = tokio::time::timeout(Duration::from_secs(3), next(&mut watcher, "event"))
        .await
        .expect("the hub acts on a frame sent during the write");
    assert_eq!(frame["event"]["type"], "fixture.approved");
    // And the reply still arrives whole.
    let (reply, _) = next(&mut slow, "result").await;
    assert_eq!(reply["result"]["text"].as_str().unwrap().len(), 12 << 20);
    server.abort();
    hub.shutdown().unwrap();
}
