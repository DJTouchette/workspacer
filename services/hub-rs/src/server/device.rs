//! A phone page served by one hub using another: devices that prove who they
//! are with a key.
//!
//! The session cookie (`server::session`) works for one origin and stays that
//! way. A page from another hub's address therefore pairs a key of its own:
//!
//! - `POST /auth/device {code, key}` redeems a pairing code for a device
//!   record holding the public key and the page's origin. The private key was
//!   made in the browser as non-extractable: no script can read it.
//! - `GET /auth/device?id=` answers with a challenge.
//! - `/bus?device=&challenge=&proof=` opens the bus for a signature over it.
//! - `POST /auth/device/forget` takes the same proof and revokes the record.
//!
//! None of these look at a cookie, and no answer allows credentials, so a
//! foreign page gains nothing from a browser that is paired the usual way. A
//! challenge is answered once, within [`CHALLENGE_TTL`], for one device, one
//! page origin, one host and one purpose. What travels is of no use later, so
//! it may sit in a URL.
//!
//! Requests are "simple" ones (no preflight): a body is JSON whatever its
//! content type says. There is no ambient authority for one to ride on.
use super::session::{Auth, no_store, peer_key, user_agent};
use crate::auth::{self, DeviceKey, Record};
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use ring::{hmac, signature};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

/// How long a challenge can be answered.
const CHALLENGE_TTL: Duration = Duration::from_secs(60);
const NONCE: usize = 16;
/// When it was made (8 bytes), a nonce, and a tag over both and whom it is for.
const CHALLENGE: usize = 8 + NONCE + 32;

/// What a signature is for: one for the bus never signs a device out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Bus,
    Forget,
}
impl Purpose {
    fn name(self) -> &'static str {
        match self {
            Self::Bus => "bus",
            Self::Forget => "forget",
        }
    }
}

/// Makes and checks challenges. Unanswered ones take no memory: a challenge
/// carries its own tag, and only those a device answered are remembered, for
/// as long as they could be answered again.
pub(crate) struct Challenges {
    key: hmac::Key,
    began: Instant,
    answered: Mutex<HashMap<[u8; NONCE], Instant>>,
}
impl Default for Challenges {
    fn default() -> Self {
        let mut key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            began: Instant::now(),
            answered: Mutex::default(),
        }
    }
}
impl Challenges {
    fn bound(made: &[u8], id: &str, page: &str) -> Vec<u8> {
        [made, id.as_bytes(), b"\n", page.as_bytes()].concat()
    }
    fn make(&self, id: &str, page: &str) -> String {
        let mut made = (self.began.elapsed().as_millis() as u64)
            .to_be_bytes()
            .to_vec();
        let mut nonce = [0u8; NONCE];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        made.extend(nonce);
        let tag = hmac::sign(&self.key, &Self::bound(&made, id, page));
        made.extend(tag.as_ref());
        URL_SAFE_NO_PAD.encode(made)
    }
    /// The nonce of a challenge this hub made for `id` on `page` and that can
    /// still be answered.
    fn open(&self, challenge: &str, id: &str, page: &str) -> Option<[u8; NONCE]> {
        let raw = URL_SAFE_NO_PAD.decode(challenge).ok()?;
        if raw.len() != CHALLENGE {
            return None;
        }
        let (made, tag) = raw.split_at(8 + NONCE);
        hmac::verify(&self.key, &Self::bound(made, id, page), tag).ok()?;
        let at = Duration::from_millis(u64::from_be_bytes(made[..8].try_into().ok()?));
        (self.began.elapsed().saturating_sub(at) < CHALLENGE_TTL)
            .then(|| made[8..].try_into().ok())
            .flatten()
    }
    /// Mark a challenge answered; false when it was before.
    fn spend(&self, nonce: [u8; NONCE]) -> bool {
        let mut answered = self.answered.lock().unwrap_or_else(|e| e.into_inner());
        answered.retain(|_, at| at.elapsed() < CHALLENGE_TTL);
        answered.insert(nonce, Instant::now()).is_none()
    }
}

/// The origin of the page that sent this request, written one way: `https`,
/// or `http` on this machine (the only pages a browser gives such keys).
fn page(headers: &HeaderMap) -> Option<String> {
    let url = url::Url::parse(headers.get(header::ORIGIN)?.to_str().ok()?).ok()?;
    let here = match url.host()? {
        url::Host::Domain(name) => name == "localhost",
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    let secure = url.scheme() == "https" || (url.scheme() == "http" && here);
    (secure && matches!(url.path(), "" | "/")).then(|| url.origin().ascii_serialization())
}

/// What a device signs. The host is the one it dialled, so an answer given to
/// one machine is no answer at another.
fn statement(purpose: Purpose, page: &str, host: &str, id: &str, challenge: &str) -> String {
    let purpose = purpose.name();
    format!("workspacer-device-v1\n{purpose}\n{page}\n{host}\n{id}\n{challenge}")
}

/// A device's answer to a challenge.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Proof {
    #[serde(alias = "device")]
    pub id: String,
    pub challenge: String,
    pub proof: String,
}

/// The live record `id` names, for the page it was paired from.
fn device(auth: &Auth, headers: &HeaderMap, id: &str) -> Result<(Record, DeviceKey), StatusCode> {
    let page = page(headers).ok_or(StatusCode::BAD_REQUEST)?;
    let path = auth
        .scoped_tokens
        .as_ref()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let records = auth::load(path).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let record = auth::find_keyed(&records, id).ok_or(StatusCode::UNAUTHORIZED)?;
    let key = record.device_key().ok_or(StatusCode::UNAUTHORIZED)?;
    if key.page != page {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok((record.clone(), key))
}

/// The device that signed `proof` for `purpose`, or how to refuse it.
pub(super) fn proven(
    auth: &Auth,
    headers: &HeaderMap,
    purpose: Purpose,
    proof: &Proof,
) -> Result<Record, StatusCode> {
    let (record, key) = device(auth, headers, &proof.id)?;
    let nonce = auth
        .challenges
        .open(&proof.challenge, &proof.id, &key.page)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?
        .to_ascii_lowercase();
    let signed = URL_SAFE_NO_PAD
        .decode(&proof.proof)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    let statement = statement(purpose, &key.page, &host, &proof.id, &proof.challenge);
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &key.public)
        .verify(statement.as_bytes(), &signed)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    if !auth.challenges.spend(nonce) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(record)
}

/// Let the page that asked read the answer. Never with credentials.
fn readable(headers: &HeaderMap, answer: Response) -> Response {
    let mut answer = no_store(answer);
    let out = answer.headers_mut();
    out.insert(header::VARY, HeaderValue::from_static("origin"));
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .filter(|_| page(headers).is_some())
    {
        out.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
    }
    answer
}
fn refused(headers: &HeaderMap, status: StatusCode) -> Response {
    let why = match status {
        StatusCode::BAD_REQUEST => "a page can only hold a key over HTTPS",
        StatusCode::SERVICE_UNAVAILABLE => "pairing store unavailable",
        _ => "this phone is not paired with this machine",
    };
    readable(headers, (status, why).into_response())
}

#[derive(Deserialize)]
pub(super) struct Pairing {
    code: String,
    key: String,
}

/// `POST /auth/device`: redeem a pairing code for the page's key.
pub(super) async fn pair(
    State(auth): State<Auth>,
    socket: Option<axum::extract::ConnectInfo<super::policy::Socket>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(page) = page(&headers) else {
        return refused(&headers, StatusCode::BAD_REQUEST);
    };
    let peer = peer_key(
        socket.and_then(|socket| socket.0.peer),
        &headers,
        auth.behind_proxy,
    );
    if let Err(wait) = auth.device_limiter.check(&peer) {
        let said = format!("too many failed pairing attempts; try again in {wait}s");
        return readable(
            &headers,
            (StatusCode::TOO_MANY_REQUESTS, said).into_response(),
        );
    }
    let bad =
        |why: &'static str| readable(&headers, (StatusCode::BAD_REQUEST, why).into_response());
    let Ok(asked) = serde_json::from_slice::<Pairing>(&body) else {
        return bad("expected {\"code\": \"…\", \"key\": \"…\"}");
    };
    // Before the code is spent.
    let Ok(key) = DeviceKey::parse(&asked.key, &page) else {
        return bad("that is not a device key");
    };
    // A hub that asks nobody to pair has no codes, and no store to hold a key.
    let Some(path) = auth
        .scoped_tokens
        .clone()
        .filter(|_| !auth.token.is_empty())
    else {
        return readable(
            &headers,
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "pairing is not available on this machine",
            )
                .into_response(),
        );
    };
    let agent = user_agent(&headers);
    let paired = tokio::task::spawn_blocking(move || {
        let record = crate::pairing::pair_keyed(&path, &asked.code, &key)?;
        if let Some(record) = &record {
            super::session::note_device(&path, record, &agent);
        }
        anyhow::Ok(record)
    })
    .await;
    match paired {
        Ok(Ok(Some(record))) => readable(
            &headers,
            Json(json!({"id":record.id(),"scope":record.scope,"expires":record.expires}))
                .into_response(),
        ),
        Ok(Ok(None)) => {
            auth.device_limiter.fail(&peer);
            let said = "this pairing code is not valid: it may have expired or been used; create a new pairing link";
            readable(&headers, (StatusCode::UNAUTHORIZED, said).into_response())
        }
        _ => refused(&headers, StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// `GET /auth/device?id=`: a challenge for a live device; 401 once it is revoked or expired.
pub(super) async fn challenge(
    State(auth): State<Auth>,
    Query(asked): Query<Proof>,
    headers: HeaderMap,
) -> Response {
    let (record, key) = match device(&auth, &headers, &asked.id) {
        Ok(found) => found,
        Err(status) => return refused(&headers, status),
    };
    readable(
        &headers,
        Json(json!({"challenge":auth.challenges.make(&asked.id, &key.page),"scope":record.scope}))
            .into_response(),
    )
}

/// `POST /auth/device/forget {id, challenge, proof}`: revoke this device.
pub(super) async fn forget(State(auth): State<Auth>, headers: HeaderMap, body: Bytes) -> Response {
    let proof: Proof = serde_json::from_slice(&body).unwrap_or_default();
    let record = match proven(&auth, &headers, Purpose::Forget, &proof) {
        Ok(record) => record,
        Err(status) => return refused(&headers, status),
    };
    let path = auth.scoped_tokens.clone();
    let revoked = tokio::task::spawn_blocking(move || match path {
        Some(path) => auth::revoke(&path, &record.id()).map(drop),
        None => Ok(()),
    })
    .await;
    if !matches!(revoked, Ok(Ok(()))) {
        return refused(&headers, StatusCode::SERVICE_UNAVAILABLE);
    }
    readable(&headers, Json(json!({"paired":false})).into_response())
}

#[cfg(test)]
#[path = "device_tests.rs"]
mod tests;
