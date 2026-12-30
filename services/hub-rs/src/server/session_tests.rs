//! Browser pairing end to end over a real listener: the code exchange, the
//! session cookie, the cookie-authenticated bus, legacy `?token=` links,
//! what reaches the log, and the TLS listener.
use super::*;
use crate::{Hub, Options, auth::Scope};
use futures_util::StreamExt;
use std::sync::Arc;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

pub(super) const HOST_TOKEN: &str = "owner-key-0123456789";
const PLUGIN_TOKEN: &str = "plugin-key-0123456789";

pub(super) struct Running {
    pub(super) hub: Hub,
    server: tokio::task::JoinHandle<anyhow::Result<()>>,
    pub(super) port: u16,
    pub(super) tokens: std::path::PathBuf,
    _root: tempfile::TempDir,
}
impl Running {
    pub(super) async fn start(legacy: LegacyLinks, tls: Option<tls::Identity>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let tokens = root.path().join("tokens.json");
        let mut options = Options::default();
        options.token = HOST_TOKEN.into();
        options.scoped_tokens = Some(tokens.clone());
        let options = options.plugin_token(PLUGIN_TOKEN, "probe", vec![]);
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let listen = Listen {
            token: HOST_TOKEN.into(),
            scoped_tokens: Some(tokens.clone()),
            legacy,
            tls,
            behind_proxy: false,
            idle: None,
        };
        let handle = hub.handle();
        let server = tokio::spawn(async move {
            serve(
                listener,
                handle,
                listen,
                None,
                policy::TrustedHosts::default(),
            )
            .await
        });
        Self {
            hub,
            server,
            port,
            tokens,
            _root: root,
        }
    }
    pub(super) fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    pub(super) fn origin(&self) -> String {
        self.base()
    }
    pub(super) async fn stop(self) {
        self.server.abort();
        let _ = self.server.await;
        self.hub.shutdown().unwrap();
    }
}

pub(super) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// The session secret a `Set-Cookie` carries.
fn cookie_secret(set_cookie: &str) -> String {
    set_cookie
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned()
}

/// Dial `/bus` with these headers; the hello frame's scope, or the refusal.
pub(super) async fn dial(url: &str, headers: &[(&str, &str)]) -> Result<String, u16> {
    let mut request = url.into_client_request().unwrap();
    for (name, value) in headers {
        request.headers_mut().insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok((mut socket, _)) => {
            let hello = loop {
                match socket.next().await {
                    Some(Ok(tungstenite::Message::Text(text))) => {
                        let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
                        if frame["op"] == "hello" {
                            break frame;
                        }
                    }
                    other => panic!("no hello: {other:?}"),
                }
            };
            let _ = socket.close(None).await;
            Ok(hello["scope"].as_str().unwrap_or_default().to_owned())
        }
        Err(tungstenite::Error::Http(response)) => Err(response.status().as_u16()),
        Err(error) => panic!("{error}"),
    }
}

async fn redeem(
    client: &reqwest::Client,
    running: &Running,
    code: &str,
    headers: &[(&str, &str)],
) -> reqwest::Response {
    let mut request = client
        .post(format!("{}/auth/pair", running.base()))
        .json(&serde_json::json!({ "code": code }));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send().await.unwrap()
}

fn assert_never_logged(secrets: &[&str]) {
    let logged = session::LOGGED.lock().unwrap();
    for line in logged.iter() {
        for secret in secrets {
            assert!(
                !line.contains(secret),
                "a credential reached the log: {line}"
            );
        }
    }
}

#[tokio::test]
async fn a_pairing_code_buys_one_strict_cookie_session_once_and_failures_are_rate_limited() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let client = client();
    let origin = running.origin();
    let same = [("origin", origin.as_str())];

    let (code, _) = crate::pairing::mint(&running.tokens, Scope::Triage).unwrap();
    let paired = redeem(&client, &running, &code, &same).await;
    assert_eq!(paired.status(), 200);
    assert_eq!(paired.headers()["cache-control"], "no-store");
    let set_cookie = paired.headers()["set-cookie"].to_str().unwrap().to_owned();
    // HttpOnly (no script reads it), SameSite=Strict, the whole hub, 30 days.
    assert!(set_cookie.starts_with("wks-session="), "{set_cookie}");
    for flag in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=2592000"] {
        assert!(set_cookie.contains(flag), "{flag}: {set_cookie}");
    }
    assert!(
        !set_cookie.contains("Secure"),
        "plain HTTP cannot keep a Secure cookie"
    );
    assert!(!set_cookie.contains("Domain"), "{set_cookie}");
    let secret = cookie_secret(&set_cookie);
    let body: serde_json::Value = paired.json().await.unwrap();
    assert_eq!(body["paired"], true);
    assert_eq!(body["scope"], "triage");
    assert!(
        !body.to_string().contains(&secret),
        "the body never echoes it"
    );
    // Stored only as its hash, with an expiry about thirty days out.
    let stored = std::fs::read_to_string(&running.tokens).unwrap();
    assert!(!stored.contains(&secret));
    let record = crate::auth::find(&crate::auth::load(&running.tokens).unwrap(), &secret)
        .cloned()
        .unwrap();
    assert!(record.is_session());
    let expires = chrono::DateTime::parse_from_rfc3339(&record.expires).unwrap();
    let days = (expires.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_days();
    assert!((29..=30).contains(&days), "{days}");

    // The browser asks whether it is paired with the cookie alone.
    let cookie = format!("wks-session={secret}");
    let status: serde_json::Value = client
        .get(format!("{}/auth/pair", running.base()))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["paired"], true);
    assert_eq!(status["scope"], "triage");
    let unpaired: serde_json::Value = client
        .get(format!("{}/auth/pair", running.base()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unpaired, serde_json::json!({"paired": false}));

    // Single use; a wrong code and an expired one are refused alike.
    assert_eq!(redeem(&client, &running, &code, &same).await.status(), 401);
    assert_eq!(
        redeem(&client, &running, "AAAAAAAAAAAAAAAAAAAAAAAA", &same)
            .await
            .status(),
        401
    );
    let (stale, _) = crate::pairing::mint(&running.tokens, Scope::Operator).unwrap();
    let codes = crate::pairing::codes_path(&running.tokens);
    let mut table: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&codes).unwrap()).unwrap();
    for row in table.as_array_mut().unwrap() {
        row["expires"] = "2020-01-01T00:00:00Z".into();
    }
    std::fs::write(&codes, serde_json::to_vec(&table).unwrap()).unwrap();
    assert_eq!(redeem(&client, &running, &stale, &same).await.status(), 401);
    // Malformed bodies are a 400, not a failed guess.
    assert_eq!(
        client
            .post(format!("{}/auth/pair", running.base()))
            .header("origin", &origin)
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Another origin, even another port on this machine, cannot redeem.
    let (fresh, _) = crate::pairing::mint(&running.tokens, Scope::Triage).unwrap();
    for foreign in ["https://evil.example", "http://127.0.0.1:1", "null"] {
        assert_eq!(
            redeem(&client, &running, &fresh, &[("origin", foreign)])
                .await
                .status(),
            403,
            "{foreign}"
        );
    }
    // Behind HTTPS (Tailscale Serve says so), the page's origin is https and
    // the cookie is Secure and __Host- prefixed. The http origin of the same
    // host and port is another origin there.
    let https_origin = origin.replacen("http://", "https://", 1);
    assert_eq!(
        redeem(
            &client,
            &running,
            &fresh,
            &[("origin", origin.as_str()), ("x-forwarded-proto", "https")],
        )
        .await
        .status(),
        403
    );
    let secure = redeem(
        &client,
        &running,
        &fresh,
        &[
            ("origin", https_origin.as_str()),
            ("x-forwarded-proto", "https"),
        ],
    )
    .await;
    assert_eq!(secure.status(), 200);
    let secure_cookie = secure.headers()["set-cookie"].to_str().unwrap();
    assert!(
        secure_cookie.starts_with("__Host-wks-session="),
        "{secure_cookie}"
    );
    assert!(secure_cookie.contains("; Secure;"), "{secure_cookie}");

    // Guessing is throttled: after ten failures a minute, even a valid
    // code waits, and the answer says how long.
    let (valid, _) = crate::pairing::mint(&running.tokens, Scope::View).unwrap();
    let mut limited = None;
    for _ in 0..12 {
        let response = redeem(&client, &running, "BBBBBBBBBBBBBBBBBBBBBBBB", &same).await;
        if response.status() == 429 {
            limited = Some(response);
            break;
        }
        assert_eq!(response.status(), 401);
    }
    let limited = limited.expect("repeated failures were never throttled");
    assert!(limited.headers().contains_key("retry-after"));
    assert_eq!(redeem(&client, &running, &valid, &same).await.status(), 429);
    // Per peer: another phone behind the same local proxy (Tailscale Serve
    // forwards its address) is not locked out by the first one's guesses.
    let (other, _) = crate::pairing::mint(&running.tokens, Scope::View).unwrap();
    for _ in 0..12 {
        redeem(
            &client,
            &running,
            "CCCCCCCCCCCCCCCCCCCCCCCC",
            &[
                ("origin", origin.as_str()),
                ("x-forwarded-for", "100.101.1.1"),
            ],
        )
        .await;
    }
    assert_eq!(
        redeem(
            &client,
            &running,
            &other,
            &[
                ("origin", origin.as_str()),
                ("x-forwarded-for", "100.101.1.2")
            ],
        )
        .await
        .status(),
        200
    );
    assert_never_logged(&[&code, &secret, &stale, &fresh, &valid, &other, HOST_TOKEN]);

    // A store that cannot be read right now is not a sign-out: the status
    // answers 503 and leaves the cookie alone. Once readable, the cookie
    // still works.
    let good = std::fs::read(&running.tokens).unwrap();
    std::fs::write(&running.tokens, b"{ not json").unwrap();
    let flaky = client
        .get(format!("{}/auth/pair", running.base()))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(flaky.status(), 503);
    assert!(flaky.headers().get("set-cookie").is_none());
    std::fs::write(&running.tokens, &good).unwrap();
    let back = client
        .get(format!("{}/auth/pair", running.base()))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert!(
        back.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .starts_with("wks-session=")
    );
    assert_eq!(
        back.json::<serde_json::Value>().await.unwrap()["paired"],
        true
    );
    // Definitively unknown: cleared.
    let gone = client
        .get(format!("{}/auth/pair", running.base()))
        .header("cookie", "wks-session=not-a-session")
        .send()
        .await
        .unwrap();
    assert!(
        gone.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    running.stop().await;
}

#[tokio::test]
async fn signing_out_revokes_the_session_and_clears_its_cookie_for_this_origin_only() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let client = client();
    let origin = running.origin();
    let same = [("origin", origin.as_str())];
    let pair = async || {
        let (code, _) = crate::pairing::mint(&running.tokens, Scope::Triage).unwrap();
        let paired = redeem(&client, &running, &code, &same).await;
        cookie_secret(paired.headers()["set-cookie"].to_str().unwrap())
    };
    let (secret, other) = (pair().await, pair().await);
    let live = |secret: &str| {
        crate::auth::find(&crate::auth::load(&running.tokens).unwrap(), secret).is_some()
    };
    let sign_out = async |origin: Option<&str>| {
        let mut request = client
            .delete(format!("{}/auth/pair", running.base()))
            .header("cookie", format!("wks-session={secret}"));
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        request.send().await.unwrap()
    };
    for foreign in [None, Some("http://evil.example")] {
        let refused = sign_out(foreign).await;
        assert_eq!(refused.status(), 403);
        assert!(!refused.headers().contains_key("set-cookie"));
    }
    assert!(live(&secret));

    let done = sign_out(Some(&origin)).await;
    assert_eq!(done.status(), 200);
    let cleared = done.headers()["set-cookie"].to_str().unwrap();
    assert!(
        cleared.starts_with("wks-session=;") && cleared.contains("Max-Age=0"),
        "{cleared}"
    );
    assert!(!live(&secret), "the session is gone from the store");
    assert!(live(&other), "another device's is not");
    // Again, with a cookie that is already nobody's.
    assert_eq!(sign_out(Some(&origin)).await.status(), 200);
    running.stop().await;
}

#[tokio::test]
async fn the_bus_takes_a_session_cookie_only_from_its_own_origin_and_headers_still_work() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let client = client();
    let origin = running.origin();
    let (code, _) = crate::pairing::mint(&running.tokens, Scope::Triage).unwrap();
    let paired = redeem(&client, &running, &code, &[("origin", origin.as_str())]).await;
    let secret = cookie_secret(paired.headers()["set-cookie"].to_str().unwrap());
    let cookie = format!("wks-session={secret}");
    let bus = format!("ws://127.0.0.1:{}/bus", running.port);

    assert_eq!(
        dial(&bus, &[("cookie", &cookie), ("origin", &origin)]).await,
        Ok("triage".into())
    );
    // Ambient authority needs proof of origin: none, a foreign one, or
    // another port on this very machine (the same "site") are all refused.
    for foreign in [
        None,
        Some("https://evil.example"),
        Some("http://127.0.0.1:1"),
    ] {
        let mut headers = vec![("cookie", cookie.as_str())];
        if let Some(foreign) = foreign {
            headers.push(("origin", foreign));
        }
        assert_eq!(dial(&bus, &headers).await, Err(403), "{foreign:?}");
    }
    // Only a device session rides in a cookie: not the host token, not a
    // long-lived scoped token, not garbage.
    let scoped =
        crate::auth::mint(&running.tokens, Scope::Operator, "Remote Control: operator").unwrap();
    for planted in [HOST_TOKEN, scoped.token.as_str(), "not-a-session"] {
        let planted = format!("wks-session={planted}");
        assert_eq!(
            dial(&bus, &[("cookie", &planted), ("origin", &origin)]).await,
            Err(401)
        );
    }
    // Native and TUI keep their bearer header; it outranks any cookie.
    assert_eq!(
        dial(&bus, &[("authorization", &format!("Bearer {HOST_TOKEN}"))]).await,
        Ok("operator".into())
    );
    assert_eq!(
        dial(
            &bus,
            &[
                ("authorization", &format!("Bearer {}", scoped.token)),
                ("cookie", &cookie)
            ]
        )
        .await,
        Ok("operator".into())
    );
    assert_eq!(
        dial(&bus, &[("authorization", "Bearer wrong")]).await,
        Err(401)
    );
    // Revoked (by id, as the list and CLI do): the cookie stops working.
    crate::auth::revoke(
        &running.tokens,
        &crate::auth::find(&crate::auth::load(&running.tokens).unwrap(), &secret)
            .unwrap()
            .id(),
    )
    .unwrap();
    assert_eq!(
        dial(&bus, &[("cookie", &cookie), ("origin", &origin)]).await,
        Err(401)
    );
    // The page gate: an operator session cookie opens /remote on a plain
    // navigation (no Origin), never from another site.
    let (code, _) = crate::pairing::mint(&running.tokens, Scope::Operator).unwrap();
    let paired = redeem(&client, &running, &code, &[("origin", origin.as_str())]).await;
    let operator = format!(
        "wks-session={}",
        cookie_secret(paired.headers()["set-cookie"].to_str().unwrap())
    );
    let remote = format!("{}/remote", running.base());
    let page = client
        .get(&remote)
        .header("cookie", &operator)
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.text().await.unwrap().contains("workspacer remote"));
    let cross = client
        .get(&remote)
        .header("cookie", &operator)
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), 401);
    assert!(cross.text().await.unwrap().contains("Pair this browser"));
    let triage = client
        .get(&remote)
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(triage.status(), 401);
    running.stop().await;
}

#[tokio::test]
async fn legacy_token_links_move_to_a_clean_url_and_obey_the_flag() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let client = client();
    let view = crate::auth::mint(&running.tokens, Scope::View, "Remote Control: view").unwrap();
    for (path, clean) in [
        ("/m", "/m?agent=a1"),
        ("/m-next", "/m-next/?agent=a1"),
        ("/m-next/", "/m-next/?agent=a1"),
        ("/remote", "/remote?agent=a1"),
    ] {
        let moved = client
            .get(format!(
                "{}{path}?token={}&agent=a1",
                running.base(),
                view.token
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(moved.status(), 303, "{path}");
        assert_eq!(moved.headers()["location"], clean, "{path}");
        assert_eq!(moved.headers()["cache-control"], "no-store");
        // Accepted: the link becomes a device session of the link's scope,
        // which dies with the link.
        let set_cookie = moved.headers()["set-cookie"].to_str().unwrap();
        let secret = cookie_secret(set_cookie);
        let session = crate::auth::find(&crate::auth::load(&running.tokens).unwrap(), &secret)
            .cloned()
            .unwrap();
        assert_eq!(session.scope, "view");
        assert_eq!(session.parent, view.id());
    }
    // A prefetch or a subresource fetch of an old link is redirected but
    // buys no session: only a person opening the page does.
    let before = crate::auth::load(&running.tokens).unwrap().len();
    for (name, value) in [("sec-purpose", "prefetch"), ("sec-fetch-mode", "no-cors")] {
        let moved = client
            .get(format!("{}/m?token={}", running.base(), view.token))
            .header(name, value)
            .send()
            .await
            .unwrap();
        assert_eq!(moved.status(), 303, "{name}");
        assert!(moved.headers().get("set-cookie").is_none(), "{name}");
    }
    assert_eq!(crate::auth::load(&running.tokens).unwrap().len(), before);
    // The old phone client's bus URL keeps working, with a warning.
    let bus = format!("ws://127.0.0.1:{}/bus?token={HOST_TOKEN}", running.port);
    assert_eq!(dial(&bus, &[]).await, Ok("operator".into()));
    crate::auth::revoke(&running.tokens, &view.token).unwrap();
    assert!(
        crate::auth::load(&running.tokens).unwrap().is_empty(),
        "revoking a link revokes the sessions it bought"
    );
    running.stop().await;

    let running = Running::start(LegacyLinks::Reject, None).await;
    let view = crate::auth::mint(&running.tokens, Scope::View, "Remote Control: view").unwrap();
    let moved = client
        .get(format!("{}/m?token={}", running.base(), view.token))
        .send()
        .await
        .unwrap();
    assert_eq!(moved.status(), 303);
    assert_eq!(moved.headers()["location"], "/m");
    assert!(moved.headers().get("set-cookie").is_none());
    let bus = format!("ws://127.0.0.1:{}/bus?token={HOST_TOKEN}", running.port);
    assert_eq!(dial(&bus, &[]).await, Err(401));
    // A plugin sidecar or webview dials with its own process token in the
    // query. It was never in a link, so the flag does not refuse it.
    let bus = format!("ws://127.0.0.1:{}/bus?token={PLUGIN_TOKEN}", running.port);
    assert!(
        dial(&bus, &[]).await.is_ok(),
        "a plugin's query token still dials"
    );
    // A header is not a URL: native and TUI are unaffected by the flag.
    let bus = format!("ws://127.0.0.1:{}/bus", running.port);
    assert_eq!(
        dial(&bus, &[("authorization", &format!("Bearer {HOST_TOKEN}"))]).await,
        Ok("operator".into())
    );
    let logged = session::LOGGED.lock().unwrap().join("\n");
    assert!(logged.contains("?token="), "the deprecation is logged");
    drop(logged);
    assert_never_logged(&[HOST_TOKEN, &view.token, PLUGIN_TOKEN]);
    running.stop().await;
}

#[tokio::test]
async fn the_tls_listener_serves_https_and_wss_and_plain_http_only_to_this_machine() {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls");
    let identity = tls::load(
        std::path::Path::new(&format!("{fixtures}/cert.pem")),
        std::path::Path::new(&format!("{fixtures}/key.pem")),
    )
    .unwrap();
    assert_eq!(identity.fingerprint.split(':').count(), 32);
    let running = Running::start(LegacyLinks::Accept, Some(identity)).await;
    let pem = std::fs::read(format!("{fixtures}/cert.pem")).unwrap();
    let https = reqwest::Client::builder()
        .no_proxy()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("https://127.0.0.1:{}", running.port);
    let shell = https.get(format!("{base}/m")).send().await.unwrap();
    assert_eq!(shell.status(), 200);
    // Over our own TLS, the cookie is Secure and __Host- even with no hint.
    let (code, _) = crate::pairing::mint(&running.tokens, Scope::Triage).unwrap();
    let paired = https
        .post(format!("{base}/auth/pair"))
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(paired.status(), 200);
    let set_cookie = paired.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(set_cookie.starts_with("__Host-wks-session=") && set_cookie.contains("; Secure;"));

    // WSS with the browser's cookie and origin, as the phone dials it.
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    for cert in rustls_pemfile_certs(&pem) {
        roots.add(cert).unwrap();
    }
    let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let config = Arc::new(config);
    let mut request = format!("wss://127.0.0.1:{}/bus", running.port)
        .into_client_request()
        .unwrap();
    let cookie = format!("__Host-wks-session={}", cookie_secret(&set_cookie));
    request
        .headers_mut()
        .insert("cookie", cookie.parse().unwrap());
    request
        .headers_mut()
        .insert("origin", base.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async_tls_with_config(
        request,
        None,
        false,
        Some(tokio_tungstenite::Connector::Rustls(config.clone())),
    )
    .await
    .unwrap();
    let hello = socket.next().await.unwrap().unwrap();
    assert!(hello.to_text().unwrap().contains("\"triage\""));
    let _ = socket.close(None).await;
    // The same host and port over plain http is another origin: a page
    // anyone on the path could write. Its handshake is refused.
    let mut request = format!("wss://127.0.0.1:{}/bus", running.port)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("cookie", cookie.parse().unwrap());
    request.headers_mut().insert(
        "origin",
        format!("http://127.0.0.1:{}", running.port)
            .parse()
            .unwrap(),
    );
    match tokio_tungstenite::connect_async_tls_with_config(
        request,
        None,
        false,
        Some(tokio_tungstenite::Connector::Rustls(config.clone())),
    )
    .await
    {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 403),
        other => panic!("an http origin dialled a TLS hub: {:?}", other.map(|_| ())),
    }

    // Plain HTTP on the same port still serves this machine (plugin
    // sidecars, the TUI, the CLI on ws://127.0.0.1)…
    let plain = client()
        .get(format!("http://127.0.0.1:{}/m", running.port))
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), 200);
    let bus = format!("ws://127.0.0.1:{}/bus", running.port);
    assert_eq!(
        dial(&bus, &[("authorization", &format!("Bearer {HOST_TOKEN}"))]).await,
        Ok("operator".into())
    );
    // …and an untrusted certificate is refused by a client that checks.
    let strict = reqwest::Client::builder()
        .no_proxy()
        .use_rustls_tls()
        .build()
        .unwrap();
    assert!(strict.get(format!("{base}/m")).send().await.is_err());
    running.stop().await;
}

fn rustls_pemfile_certs(
    pem: &[u8],
) -> Vec<tokio_rustls::rustls::pki_types::CertificateDer<'static>> {
    use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject};
    CertificateDer::pem_slice_iter(pem)
        .collect::<Result<_, _>>()
        .unwrap()
}

fn headers(pairs: &[(&str, &str)]) -> axum::http::HeaderMap {
    let mut map = axum::http::HeaderMap::new();
    for (name, value) in pairs {
        map.append(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    map
}

#[test]
fn same_origin_binds_scheme_host_and_port_to_the_request() {
    let plain = |origin: &str, host: &str| {
        session::same_origin(&headers(&[("origin", origin), ("host", host)]), false)
    };
    assert!(plain("http://node", "node"));
    assert!(plain("http://node:80", "node"));
    assert!(plain("http://127.0.0.1:7895", "127.0.0.1:7895"));
    // A plain-HTTP hub is not reached by an https page of the same name.
    assert!(!plain("https://node", "node"));
    assert!(!plain("https://node:80", "node:80"));
    // On TLS (ours, or a proxy that says so) only the https origin matches,
    // with Host's missing port read as 443, never the origin's own default.
    let tls = |origin: &str, host: &str| {
        session::same_origin(&headers(&[("origin", origin), ("host", host)]), true)
    };
    assert!(tls("https://node", "node"));
    assert!(tls("https://node:443", "node"));
    assert!(tls("https://node:8443", "node:8443"));
    assert!(!tls("http://node", "node"));
    assert!(!tls("http://node:443", "node:443"));
    assert!(!tls("http://node:80", "node"));
    let proxied = |origin: &str| {
        session::same_origin(
            &headers(&[
                ("origin", origin),
                ("host", "node.tail.ts.net"),
                ("x-forwarded-proto", "https"),
            ]),
            false,
        )
    };
    assert!(proxied("https://node.tail.ts.net"));
    assert!(!proxied("http://node.tail.ts.net"));
    // Opaque, missing, foreign, or not an origin at all.
    assert!(!plain("null", "node"));
    assert!(!tls("null", "node"));
    assert!(!session::same_origin(&headers(&[("host", "node")]), false));
    assert!(!session::same_origin(&headers(&[("host", "node")]), true));
    assert!(!plain("http://other", "node"));
    assert!(!plain("http://node:81", "node"));
    assert!(!plain("ws://node", "node"));
    assert!(!plain("http://user@node", "node"));
    assert!(!plain("http://node/path", "node"));
    // The page gate: a navigation sends no Origin, but one that does must
    // match, scheme included.
    assert!(session::navigation(&headers(&[("host", "node")]), true));
    assert!(!session::navigation(
        &headers(&[("host", "node"), ("origin", "http://node")]),
        true
    ));
    assert!(!session::navigation(
        &headers(&[("host", "node"), ("sec-fetch-site", "cross-site")]),
        true
    ));
}

#[test]
fn pairing_attempts_are_counted_per_peer() {
    let lan: std::net::IpAddr = "192.168.1.9".parse().unwrap();
    let local: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let key = |peer, pairs: &[(&str, &str)], proxied| {
        session::peer_key(Some(peer), &headers(pairs), proxied)
    };
    // Off this machine, with no proxy declared: the socket address,
    // whatever a header claims.
    assert_eq!(
        key(
            lan,
            &[("x-forwarded-for", "1.2.3.4"), ("fly-client-ip", "5.6.7.8")],
            false
        ),
        "192.168.1.9"
    );
    // Through a local proxy: the address it appended last.
    assert_eq!(
        key(local, &[("x-forwarded-for", "9.9.9.9, 100.101.1.1")], false),
        "via-proxy:100.101.1.1"
    );
    assert_eq!(key(local, &[], false), "local");
    assert_eq!(key(local, &[("x-forwarded-for", "junk")], false), "local");
    // Behind a remote TLS proxy (Railway's edge is not loopback): the last
    // X-Forwarded-For hop, else the proxy.
    let edge: std::net::IpAddr = "172.16.5.1".parse().unwrap();
    assert_eq!(
        key(edge, &[("x-forwarded-for", "1.1.1.1, 203.0.113.8")], true),
        "via-proxy:203.0.113.8"
    );
    assert_eq!(
        key(edge, &[("x-forwarded-for", "junk")], true),
        "172.16.5.1"
    );
    // So two internet clients behind the same edge do not share a bucket…
    assert_ne!(
        key(edge, &[("x-forwarded-for", "203.0.113.7")], true),
        key(edge, &[("x-forwarded-for", "203.0.113.9")], true)
    );
    // …and one client cannot buy itself new buckets with a header the proxy
    // passes on unread.
    for forged in ["198.51.100.1", "198.51.100.2"] {
        assert_eq!(
            key(
                edge,
                &[
                    ("fly-client-ip", forged),
                    ("x-forwarded-for", "203.0.113.7")
                ],
                true
            ),
            "via-proxy:203.0.113.7"
        );
    }
}

#[test]
fn ipv6_peers_are_counted_by_their_64() {
    let key = |peer: &str, pairs: &[(&str, &str)], proxied| {
        session::peer_key(Some(peer.parse().unwrap()), &headers(pairs), proxied)
    };
    // Cycling addresses inside one /64 stays in one bucket…
    assert_eq!(key("2001:db8:1:2::1", &[], false), "2001:db8:1:2::/64");
    assert_eq!(
        key("2001:db8:1:2:ffff:ffff:ffff:ffff", &[], false),
        "2001:db8:1:2::/64"
    );
    // …another /64 is another client…
    assert_ne!(
        key("2001:db8:1:3::1", &[], false),
        key("2001:db8:1:2::1", &[], false)
    );
    // …and the rule holds for forwarded addresses too.
    assert_eq!(
        key("::1", &[("x-forwarded-for", "2001:db8:1:2::abcd")], false),
        "via-proxy:2001:db8:1:2::/64"
    );
    assert_eq!(
        key(
            "2001:db8::9",
            &[("x-forwarded-for", "2001:db8:aa:bb:1:2:3:4")],
            true
        ),
        "via-proxy:2001:db8:aa:bb::/64"
    );
    // An IPv4-mapped address is IPv4.
    assert_eq!(key("::ffff:192.0.2.1", &[], false), "192.0.2.1");
    // So a whole /64 shares one per-peer limit.
    let limiter = crate::pairing::Limiter::default();
    for n in 0..20u16 {
        let peer = key(&format!("2001:db8:1:2::{n:x}"), &[], false);
        limiter.fail(&peer);
    }
    assert!(
        limiter
            .check(&key("2001:db8:1:2::ffff", &[], false))
            .is_err()
    );
    assert!(limiter.check(&key("2001:db8:1:3::1", &[], false)).is_ok());
}

#[test]
fn the_last_forwarded_proto_names_the_request_scheme() {
    let https =
        |value: &str| session::request_https(&headers(&[("x-forwarded-proto", value)]), false);
    assert!(https("https"));
    // A proxy that appends leaves the client's claim first: the nearest
    // proxy, last, decides.
    assert!(https("http, https"));
    assert!(!https("https, http"));
    assert!(https(" HTTPS "));
    assert!(!https("http"));
    assert!(!session::request_https(&headers(&[]), false));
    assert!(session::request_https(&headers(&[]), true));
}

#[test]
fn an_unreadable_config_refuses_legacy_links() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        LegacyLinks::configured(Some(dir.path())),
        LegacyLinks::Accept
    );
    assert_eq!(LegacyLinks::configured(None), LegacyLinks::Accept);
    std::fs::write(dir.path().join("config.yaml"), "remote: {}\n").unwrap();
    assert_eq!(
        LegacyLinks::configured(Some(dir.path())),
        LegacyLinks::Accept
    );
    std::fs::write(
        dir.path().join("config.yaml"),
        "remote:\n  legacyTokenLinks: reject\n",
    )
    .unwrap();
    assert_eq!(
        LegacyLinks::configured(Some(dir.path())),
        LegacyLinks::Reject
    );
    for broken in [
        "remote: [unclosed\n",
        "remote:\n  legacyTokenLinks: maybe\n",
    ] {
        std::fs::write(dir.path().join("config.yaml"), broken).unwrap();
        assert_eq!(
            LegacyLinks::configured(Some(dir.path())),
            LegacyLinks::Reject,
            "{broken}"
        );
    }
}
