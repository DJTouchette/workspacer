//! A page of another origin, end to end over a real listener.
use super::super::session_tests::{HOST_TOKEN, Running, client, dial};
use super::*;
use crate::{auth::Scope, server::LegacyLinks};
use ring::{rand::SystemRandom, signature::KeyPair as _};

const PAGE: &str = "https://pc.tailnet.ts.net";

/// What the browser holds: the key it made, and what the hub calls it.
struct Phone {
    key: signature::EcdsaKeyPair,
    id: String,
}
fn new_key() -> signature::EcdsaKeyPair {
    let rng = SystemRandom::new();
    let kind = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
    let made = signature::EcdsaKeyPair::generate_pkcs8(kind, &rng).unwrap();
    signature::EcdsaKeyPair::from_pkcs8(kind, made.as_ref(), &rng).unwrap()
}
impl Phone {
    async fn pair(running: &Running, scope: Scope) -> Self {
        let key = new_key();
        let (code, _) = crate::pairing::mint(&running.tokens, scope).unwrap();
        let answer = ask_to_pair(running, &code, &key, Some(PAGE)).await;
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.headers()["access-control-allow-origin"], PAGE);
        assert!(
            !answer
                .headers()
                .contains_key("access-control-allow-credentials")
        );
        assert!(!answer.headers().contains_key("set-cookie"));
        let said: serde_json::Value = answer.json().await.unwrap();
        assert_eq!(said["scope"], scope.name());
        Self {
            key,
            id: said["id"].as_str().unwrap().to_owned(),
        }
    }
    async fn challenge(&self, running: &Running, page: &str) -> Result<String, u16> {
        let answer = client()
            .get(format!("{}/auth/device?id={}", running.base(), self.id))
            .header("origin", page)
            .send()
            .await
            .unwrap();
        if answer.status() != 200 {
            return Err(answer.status().as_u16());
        }
        let said: serde_json::Value = answer.json().await.unwrap();
        Ok(said["challenge"].as_str().unwrap().to_owned())
    }
    fn sign(&self, purpose: Purpose, page: &str, host: &str, challenge: &str) -> String {
        let text = statement(purpose, page, host, &self.id, challenge);
        let signed = self
            .key
            .sign(&SystemRandom::new(), text.as_bytes())
            .unwrap();
        URL_SAFE_NO_PAD.encode(signed.as_ref())
    }
    fn url(&self, running: &Running, challenge: &str, proof: &str) -> String {
        format!(
            "ws://127.0.0.1:{}/bus?device={}&challenge={challenge}&proof={proof}",
            running.port, self.id
        )
    }
    async fn connect(&self, running: &Running) -> Result<String, u16> {
        let challenge = self.challenge(running, PAGE).await?;
        let proof = self.sign(Purpose::Bus, PAGE, &running.host(), &challenge);
        dial(&self.url(running, &challenge, &proof), &[("origin", PAGE)]).await
    }
}
impl Running {
    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
}
async fn ask_to_pair(
    running: &Running,
    code: &str,
    key: &signature::EcdsaKeyPair,
    page: Option<&str>,
) -> reqwest::Response {
    let key = URL_SAFE_NO_PAD.encode(key.public_key().as_ref());
    let mut request = client()
        .post(format!("{}/auth/device", running.base()))
        .body(json!({"code":code,"key":key}).to_string());
    if let Some(page) = page {
        request = request.header("origin", page);
    }
    request.send().await.unwrap()
}

#[tokio::test]
async fn a_page_of_another_hub_pairs_a_key_and_uses_the_bus_with_it() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let phone = Phone::pair(&running, Scope::Triage).await;
    assert_eq!(phone.connect(&running).await, Ok("triage".into()));
    // An ordinary paired device to the owner, whose secret nobody has.
    let records = auth::load(&running.tokens).unwrap();
    let record = auth::find_keyed(&records, &phone.id).unwrap();
    assert!(record.is_session() && record.token.is_empty() && !record.expires.is_empty());
    assert!(crate::services::topology::remote_admin::is_pairing(record));
    assert_eq!(record.device_key().unwrap().page, PAGE);
    // Its id is no bearer, in any place one can be put.
    let bus = format!("ws://127.0.0.1:{}/bus", running.port);
    let bearer = format!("Bearer {}", phone.id);
    assert_eq!(dial(&bus, &[("authorization", &bearer)]).await, Err(401));
    let cookie = format!("wks-session={}", phone.id);
    let origin = running.origin();
    assert_eq!(
        dial(&bus, &[("cookie", &cookie), ("origin", &origin)]).await,
        Err(401)
    );
    running.stop().await;
}

#[tokio::test]
async fn a_proof_is_for_one_use_one_page_one_machine_and_one_purpose() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let phone = Phone::pair(&running, Scope::Operator).await;
    let host = running.host();
    let challenge = phone.challenge(&running, PAGE).await.unwrap();
    let good = phone.sign(Purpose::Bus, PAGE, &host, &challenge);
    let url = phone.url(&running, &challenge, &good);
    // Another page, or none, cannot spend it.
    let other = "https://evil.tailnet.ts.net";
    let own = running.origin();
    for headers in [vec![], vec![("origin", other)], vec![("origin", &*own)]] {
        assert!(dial(&url, &headers).await.is_err());
    }
    // Signed for something else.
    for wrong in [
        phone.sign(Purpose::Forget, PAGE, &host, &challenge),
        phone.sign(Purpose::Bus, other, &host, &challenge),
        phone.sign(Purpose::Bus, PAGE, "laptop.tailnet.ts.net", &challenge),
        "AAAA".into(),
        String::new(),
    ] {
        let url = phone.url(&running, &challenge, &wrong);
        assert_eq!(dial(&url, &[("origin", PAGE)]).await, Err(401));
    }
    // The right one works once, however many wrong ones came before.
    assert_eq!(dial(&url, &[("origin", PAGE)]).await, Ok("operator".into()));
    assert_eq!(dial(&url, &[("origin", PAGE)]).await, Err(401));
    // A challenge made for another device, and one this hub never made.
    let second = Phone::pair(&running, Scope::View).await;
    let theirs = second.challenge(&running, PAGE).await.unwrap();
    for challenge in [theirs, URL_SAFE_NO_PAD.encode([0u8; CHALLENGE]), "x".into()] {
        let proof = phone.sign(Purpose::Bus, PAGE, &host, &challenge);
        let url = phone.url(&running, &challenge, &proof);
        assert_eq!(dial(&url, &[("origin", PAGE)]).await, Err(401));
    }
    // Another page is not told a challenge either.
    assert_eq!(phone.challenge(&running, other).await, Err(401));
    running.stop().await;
}

#[tokio::test]
async fn a_key_changes_nothing_for_the_cookie() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let phone = Phone::pair(&running, Scope::View).await;
    // This browser is also paired with this hub's own page: its cookie rides
    // along to a machine of the same site, and is not what counts.
    let (code, _) = crate::pairing::mint(&running.tokens, Scope::Operator).unwrap();
    let (secret, _) = crate::pairing::pair(&running.tokens, &code)
        .unwrap()
        .unwrap();
    let cookie = format!("wks-session={secret}");
    let challenge = phone.challenge(&running, PAGE).await.unwrap();
    let headers = [("origin", PAGE), ("cookie", &*cookie)];
    let bad = phone.url(&running, &challenge, "AAAA");
    assert_eq!(dial(&bad, &headers).await, Err(401));
    let proof = phone.sign(Purpose::Bus, PAGE, &running.host(), &challenge);
    let good = phone.url(&running, &challenge, &proof);
    assert_eq!(dial(&good, &headers).await, Ok("view".into()));
    // And the cookie alone is still refused to a foreign page.
    let bus = format!("ws://127.0.0.1:{}/bus", running.port);
    assert_eq!(dial(&bus, &headers).await, Err(403));
    let origin = running.origin();
    let own = [("origin", &*origin), ("cookie", &*cookie)];
    assert_eq!(dial(&bus, &own).await, Ok("operator".into()));
    running.stop().await;
}

#[tokio::test]
async fn signing_out_and_revoking_end_a_key() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let phone = Phone::pair(&running, Scope::Triage).await;
    let forget = async |proof: &str, challenge: &str| {
        client()
            .post(format!("{}/auth/device/forget", running.base()))
            .header("origin", PAGE)
            .body(json!({"id":phone.id,"challenge":challenge,"proof":proof}).to_string())
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    let challenge = phone.challenge(&running, PAGE).await.unwrap();
    let for_bus = phone.sign(Purpose::Bus, PAGE, &running.host(), &challenge);
    assert_eq!(forget(&for_bus, &challenge).await, 401);
    assert_eq!(phone.connect(&running).await, Ok("triage".into()));
    let proof = phone.sign(Purpose::Forget, PAGE, &running.host(), &challenge);
    assert_eq!(forget(&proof, &challenge).await, 200);
    assert_eq!(phone.challenge(&running, PAGE).await, Err(401));
    assert_eq!(phone.connect(&running).await, Err(401));

    // Revoked by the owner, with a proof already in hand and a socket open.
    let phone = Phone::pair(&running, Scope::Triage).await;
    let mut open = running
        .hub
        .handle()
        .connect_keyed_device(phone.id.clone())
        .await
        .unwrap();
    let challenge = phone.challenge(&running, PAGE).await.unwrap();
    let proof = phone.sign(Purpose::Bus, PAGE, &running.host(), &challenge);
    auth::revoke(&running.tokens, &phone.id).unwrap();
    let url = phone.url(&running, &challenge, &proof);
    assert_eq!(dial(&url, &[("origin", PAGE)]).await, Err(401));
    tokio::time::timeout(Duration::from_secs(20), async {
        while open.recv_outgoing().await.is_some() {}
    })
    .await
    .expect("the open connection of a revoked device is closed");
    running.stop().await;
}

#[tokio::test]
async fn pairing_a_key_needs_a_live_code_and_a_page_that_can_keep_one() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let key = new_key();
    let (code, _) = crate::pairing::mint(&running.tokens, Scope::View).unwrap();
    // Refused without spending the code.
    for page in [
        None,
        Some("null"),
        Some("http://laptop.tailnet.ts.net"),
        Some("https://pc.tailnet.ts.net/m-next/"),
    ] {
        let answer = ask_to_pair(&running, &code, &key, page).await;
        assert_eq!(answer.status(), 400, "{page:?}");
        assert!(!answer.headers().contains_key("access-control-allow-origin"));
    }
    let bad = client()
        .post(format!("{}/auth/device", running.base()))
        .header("origin", PAGE)
        .body(json!({"code":code,"key":"AAAA"}).to_string());
    assert_eq!(bad.send().await.unwrap().status(), 400);
    // A long-lived token buys no key: only a code does.
    let host = ask_to_pair(&running, HOST_TOKEN, &key, Some(PAGE)).await;
    assert_eq!(host.status(), 401);
    let first = ask_to_pair(&running, &code, &key, Some(PAGE)).await;
    assert_eq!(first.status(), 200);
    let again = ask_to_pair(&running, &code, &key, Some(PAGE)).await;
    assert_eq!(again.status(), 401);
    // Guesses are limited, and leave this hub's own page its attempts.
    let mut last = 0;
    for _ in 0..12 {
        let guess = ask_to_pair(&running, "wrong", &key, Some(PAGE)).await;
        last = guess.status().as_u16();
    }
    assert_eq!(last, 429);
    let own = client()
        .post(format!("{}/auth/pair", running.base()))
        .header("origin", running.origin())
        .json(&json!({"code":"wrong"}));
    assert_eq!(own.send().await.unwrap().status(), 401);
    running.stop().await;
}

#[tokio::test]
async fn an_expired_device_is_refused_and_one_in_use_is_kept() {
    let running = Running::start(LegacyLinks::Accept, None).await;
    let phone = Phone::pair(&running, Scope::View).await;
    let expires = |at: chrono::DateTime<chrono::Utc>| {
        let mut store: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&running.tokens).unwrap()).unwrap();
        for record in store.as_array_mut().unwrap() {
            if record["tokenHash"] == phone.id.as_str() {
                record["expires"] = json!(at.to_rfc3339());
            }
        }
        std::fs::write(&running.tokens, store.to_string()).unwrap();
    };
    let now = chrono::Utc::now();
    let soon = now + chrono::Duration::days(3);
    expires(soon);
    let kept = auth::refresh_keyed(&running.tokens, &phone.id).unwrap();
    let kept = chrono::DateTime::parse_from_rfc3339(&kept.unwrap().expires).unwrap();
    assert!(kept > soon + chrono::Duration::days(20));
    assert_eq!(phone.connect(&running).await, Ok("view".into()));
    expires(now - chrono::Duration::minutes(1));
    assert_eq!(phone.challenge(&running, PAGE).await, Err(401));
    let refreshed = auth::refresh_keyed(&running.tokens, &phone.id);
    assert!(refreshed.unwrap().is_none());
    running.stop().await;
}

#[test]
fn a_challenge_runs_out() {
    let mut challenges = Challenges::default();
    let made = challenges.make("id", PAGE);
    assert!(challenges.open(&made, "id", PAGE).is_some());
    assert!(challenges.open(&made, "other", PAGE).is_none());
    assert!(challenges.open(&made, "id", "https://other").is_none());
    let Some(earlier) = challenges.began.checked_sub(CHALLENGE_TTL) else {
        return; // the machine started a moment ago
    };
    challenges.began = earlier;
    assert!(challenges.open(&made, "id", PAGE).is_none());
}
