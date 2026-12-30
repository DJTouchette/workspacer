//! Browser credentials: paired-device session cookies, the `/auth/pair`
//! exchange, and the deprecated `?token=` links.
//!
//! A browser cannot set headers on a WebSocket handshake, so the phone and
//! browser clients authenticate `/bus` with an HttpOnly, `SameSite=Strict`
//! cookie holding a device session secret (hashed at rest, expiring, see
//! [`crate::auth::new_session`]). Because a cookie is ambient authority, every
//! request that authenticates by cookie must also prove it came from this
//! origin: `Origin` present and naming exactly the `Host` it was sent to.
//! `SameSite=Strict` alone does not, since another port on the same host
//! (`localhost:5173`) is the same site. Native, TUI, CLI, federation and
//! worker clients keep `Authorization: Bearer` and never use the cookie. A
//! page of another hub cannot use it either: see `device.rs`.
use crate::auth::{self, Record, Scope};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Cookie names: `__Host-` (Secure, `Path=/`, no Domain) whenever the page
/// was reached over HTTPS, the plain name only for plain HTTP.
pub(crate) const SECURE_COOKIE: &str = "__Host-wks-session";
pub(crate) const COOKIE: &str = "wks-session";

/// What a hub does with a credential carried in a `?token=` URL query (the
/// links and clients from before pairing codes). Config key
/// `remote.legacyTokenLinks`; read when the hub starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LegacyLinks {
    /// Accept it, log a warning (without the credential), and move a page
    /// that carried one to its clean URL with a device session cookie.
    #[default]
    Accept,
    /// Ignore it: the request is treated as carrying no credential.
    Reject,
}
impl std::str::FromStr for LegacyLinks {
    type Err = anyhow::Error;
    fn from_str(raw: &str) -> anyhow::Result<Self> {
        match raw.trim() {
            "accept" => Ok(Self::Accept),
            "reject" => Ok(Self::Reject),
            _ => anyhow::bail!("remote.legacyTokenLinks must be accept or reject"),
        }
    }
}
impl LegacyLinks {
    /// `remote.legacyTokenLinks` from `<config>/config.yaml`; the default
    /// (accept) when the file or the key is absent. A file that cannot be
    /// read or parsed, or a value that is not accept or reject, refuses
    /// (fail closed) and says so in the log.
    pub fn configured(config_dir: Option<&Path>) -> Self {
        let Some(dir) = config_dir else {
            return Self::default();
        };
        let raw = match std::fs::read_to_string(dir.join("config.yaml")) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Self::default();
            }
            Err(_) => {
                log("hub: config.yaml could not be read; refusing ?token= links (remote.legacyTokenLinks)".into());
                return Self::Reject;
            }
        };
        let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(&raw) else {
            log("hub: config.yaml could not be parsed; refusing ?token= links (remote.legacyTokenLinks)".into());
            return Self::Reject;
        };
        match value.get("remote").and_then(|r| r.get("legacyTokenLinks")) {
            None | Some(serde_yaml::Value::Null) => Self::default(),
            Some(value) => value
                .as_str()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| {
                    log("hub: remote.legacyTokenLinks is not accept or reject; refusing ?token= links".into());
                    Self::Reject
                }),
        }
    }
}

/// Marks a request that arrived over the hub's own TLS listener.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tls;

/// Everything a route needs to authenticate a caller.
#[derive(Clone)]
pub(crate) struct Auth {
    pub token: String,
    pub scoped_tokens: Option<PathBuf>,
    pub legacy: LegacyLinks,
    /// A remote TLS proxy fronts this listener (see `Options::behind_proxy`).
    pub behind_proxy: bool,
    pub limiter: Arc<crate::pairing::Limiter>,
    /// For devices that prove who they are with a key (`server::device`).
    pub challenges: Arc<super::device::Challenges>,
    /// Failed device pairings, counted apart: any page may try one, and must
    /// not use up what this hub's own page has.
    pub device_limiter: Arc<crate::pairing::Limiter>,
}

/// Where a request's credential came from.
pub(crate) enum Source<'a> {
    Header(&'a str),
    Query(&'a str),
    Cookie(String),
    Missing,
}

/// The `Authorization` header's bearer: `Some("")` for a header that is not
/// a bearer (which then authenticates nothing), `None` without a header.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .filter(|h| !h.as_bytes().is_empty())
        .map(|h| {
            h.to_str()
                .ok()
                .and_then(|value| value.strip_prefix("Bearer "))
                .unwrap_or("")
        })
}

/// A header wins over a query token, which wins over the cookie.
pub(crate) fn source<'a>(headers: &'a HeaderMap, query: &'a str) -> Source<'a> {
    if let Some(token) = bearer(headers) {
        return Source::Header(token);
    }
    if !query.is_empty() {
        return Source::Query(query);
    }
    match cookie(headers) {
        Some(secret) => Source::Cookie(secret),
        None => Source::Missing,
    }
}

/// The session cookie's value, preferring the `__Host-` name.
pub(crate) fn cookie(headers: &HeaderMap) -> Option<String> {
    let mut plain = None;
    for value in headers.get_all(header::COOKIE) {
        let Ok(value) = value.to_str() else { continue };
        for part in value.split(';') {
            let Some((name, secret)) = part.trim().split_once('=') else {
                continue;
            };
            let secret = secret.trim();
            let valid = !secret.is_empty()
                && secret.len() <= 128
                && secret
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            if !valid {
                continue;
            }
            if name == SECURE_COOKIE {
                return Some(secret.to_owned());
            }
            if name == COOKIE {
                plain = Some(secret.to_owned());
            }
        }
    }
    plain
}

/// The scheme this request travelled over to reach the browser-facing end:
/// our own TLS listener, or a TLS-terminating proxy that says so (Tailscale
/// Serve and the Fly proxy set `X-Forwarded-Proto`). Never inferred from the
/// `Origin`, which is what it is checked against.
pub(crate) fn request_https(headers: &HeaderMap, tls: bool) -> bool {
    tls || headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        // The proxy nearest the hub speaks last: one that appends to the
        // header rather than overwriting it leaves the client's own value
        // first.
        .and_then(|v| v.rsplit(',').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

/// Whether the cookie should be `Secure`: the request came over HTTPS (see
/// [`request_https`]), or the page that sent it has an `https:` origin.
pub(crate) fn secure(headers: &HeaderMap, tls: bool) -> bool {
    request_https(headers, tls)
        || headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("https://"))
}

/// Who a pairing attempt is counted against.
///
/// - A peer on this machine is usually a proxy (Tailscale Serve puts every
///   phone behind 127.0.0.1): the client address it appended to
///   `X-Forwarded-For` counts.
/// - Behind a remote TLS proxy (`behind_proxy`, e.g. Railway's edge, which
///   is not loopback): the last `X-Forwarded-For` hop, the one that proxy
///   appended. No other header counts: a proxy passes on the ones it does not
///   know, so a caller could name a new address with every guess.
/// - Otherwise the peer's own address.
///
/// An IPv6 address counts as its /64, the block one subscriber usually
/// holds, so cycling addresses inside it does not buy more attempts. A
/// client that can reach the port directly can forge the forwarding
/// headers, but it only spreads its own attempts, which the global ceiling
/// bounds.
pub(crate) fn peer_key(peer: Option<IpAddr>, headers: &HeaderMap, behind_proxy: bool) -> String {
    let canonical = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    let bucket = |ip: IpAddr| match canonical(ip) {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        v4 => v4.to_string(),
    };
    let header_ip = |name: &str| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .last()
            .and_then(|last| last.trim().parse::<IpAddr>().ok())
    };
    let forwarded = || header_ip("x-forwarded-for").map(|ip| format!("via-proxy:{}", bucket(ip)));
    match peer.map(canonical) {
        Some(ip) if ip.is_loopback() => forwarded().unwrap_or_else(|| "local".to_owned()),
        Some(ip) if behind_proxy => forwarded().unwrap_or_else(|| bucket(ip)),
        Some(ip) => bucket(ip),
        None => forwarded().unwrap_or_else(|| "local".to_owned()),
    }
}

/// The `Set-Cookie` value carrying a device session secret.
pub(crate) fn set_cookie(secret: &str, secure: bool) -> HeaderValue {
    let max_age = auth::SESSION_TTL.as_secs();
    let value = if secure {
        format!(
            "{SECURE_COOKIE}={secret}; Path=/; Max-Age={max_age}; HttpOnly; Secure; SameSite=Strict"
        )
    } else {
        format!("{COOKIE}={secret}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Strict")
    };
    HeaderValue::from_str(&value).expect("cookie secret is base64url")
}

fn clear_cookie(secure: bool) -> HeaderValue {
    HeaderValue::from_static(if secure {
        "__Host-wks-session=; Path=/; Max-Age=0; HttpOnly; Secure; SameSite=Strict"
    } else {
        "wks-session=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"
    })
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

/// The strict check every cookie-authenticated request must pass: an
/// `Origin` is present and names exactly the origin the request was sent to:
/// the same scheme as the request itself ([`request_https`]), the same host,
/// and the same port (a missing port is the request scheme's default). Not
/// the looser socket policy, which lets any loopback origin through for
/// local tools. `Origin: null` (an opaque origin) never matches.
pub(crate) fn same_origin(headers: &HeaderMap, tls: bool) -> bool {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| url::Url::parse(raw).ok())
    else {
        return false;
    };
    let scheme = if request_https(headers, tls) {
        "https"
    } else {
        "http"
    };
    // A page served over plain HTTP is not the HTTPS origin, even on the
    // same host and port: anyone on the path can write such a page.
    if origin.scheme() != scheme {
        return false;
    }
    let Some(scheme_port) = default_port(scheme) else {
        return false;
    };
    if !origin.username().is_empty()
        || origin.password().is_some()
        || !matches!(origin.path(), "" | "/")
        || origin.query().is_some()
    {
        return false;
    }
    let Some(origin_host) = origin.host_str() else {
        return false;
    };
    let origin_port = origin.port().unwrap_or(scheme_port);
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.parse::<axum::http::uri::Authority>().ok())
    else {
        return false;
    };
    let host_port = host.port_u16().unwrap_or(scheme_port);
    host.host().eq_ignore_ascii_case(origin_host) && host_port == origin_port
}

/// A cookie-carrying page load that this origin (or the person, typing the
/// address) started. A top-level navigation sends no `Origin`, so this is
/// looser than [`same_origin`]: with an `Origin` it must be ours, and a
/// browser's `Sec-Fetch-Site` must not say another site or another port
/// started it. Used only to decide whether to serve static page HTML.
pub(crate) fn navigation(headers: &HeaderMap, tls: bool) -> bool {
    if headers.contains_key(header::ORIGIN) {
        return same_origin(headers, tls);
    }
    !headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|site| matches!(site.trim(), "cross-site" | "same-site"))
}

/// Every diagnostic this module writes goes through here, so tests can prove
/// none of them carries a credential.
pub(crate) fn log(line: String) {
    #[cfg(test)]
    LOGGED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(line.clone());
    eprintln!("{line}");
}
#[cfg(test)]
pub(crate) static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Warn (at most once a minute per surface) that a `?token=` URL was seen.
/// Names the surface only: never the credential or the request URI.
pub(crate) fn warn_legacy(surface: &'static str, accepted: bool) {
    static LAST: Mutex<BTreeMap<(&'static str, bool), Instant>> = Mutex::new(BTreeMap::new());
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if last
            .get(&(surface, accepted))
            .is_some_and(|at| now.duration_since(*at) < Duration::from_secs(60))
        {
            return;
        }
        last.insert((surface, accepted), now);
    }
    log(if accepted {
        format!(
            "hub: accepted a credential sent in a ?token= URL on {surface}. Such links leak into browser history, logs and Referer headers and are deprecated: pair the device again with a pairing link (Settings → Remote, or `workspacer token pair`), or set remote.legacyTokenLinks: reject to refuse them"
        )
    } else {
        format!(
            "hub: ignored a credential sent in a ?token= URL on {surface} (remote.legacyTokenLinks: reject); pair the device with a pairing link"
        )
    })
}

impl Auth {
    fn store(&self) -> Option<auth::Store> {
        self.scoped_tokens
            .as_ref()
            .map(|path| auth::Store { path: path.clone() })
    }
    fn is_host(&self, token: &str) -> bool {
        !self.token.is_empty() && auth::credential_eq(&self.token, token)
    }
    /// The host token or a record in the token store: the credentials a
    /// person was handed, as opposed to a plugin's own process token.
    pub(crate) fn user_credential(&self, token: &str) -> bool {
        !token.is_empty()
            && (self.is_host(token)
                || self
                    .store()
                    .is_some_and(|store| store.lookup(token).is_some()))
    }
    /// The live device session a cookie secret names. Never the host token
    /// or an ordinary scoped token: only a hashed, expiring session record.
    pub(crate) fn session(&self, secret: &str) -> Option<Record> {
        self.session_checked(secret).ok().flatten()
    }
    /// [`Auth::session`], telling "no such session" (`Ok(None)`) apart from
    /// a store that could not be read (`Err`).
    pub(crate) fn session_checked(&self, secret: &str) -> anyhow::Result<Option<Record>> {
        if secret.is_empty() || self.is_host(secret) {
            return Ok(None);
        }
        let Some(path) = self.scoped_tokens.as_ref() else {
            return Ok(None);
        };
        Ok(auth::find(&auth::load(path)?, secret)
            .filter(|r| r.is_session())
            .cloned())
    }
    /// Operator authority to load a page: the host token or an operator
    /// record as a bearer, or an operator device session cookie on a
    /// [`navigation`] from this origin. A hub with no token admits everyone,
    /// as before. Only for serving static page HTML: the bus, not the page,
    /// is where authority is exercised.
    pub(crate) fn operator(&self, headers: &HeaderMap, tls: bool) -> bool {
        if self.token.is_empty() {
            return true;
        }
        match source(headers, "") {
            Source::Header(token) => {
                self.is_host(token)
                    || self
                        .store()
                        .and_then(|store| store.lookup(token))
                        .is_some_and(|r| r.scope() == Some(Scope::Operator))
            }
            Source::Cookie(secret) => {
                navigation(headers, tls)
                    && self
                        .session(&secret)
                        .is_some_and(|r| r.scope() == Some(Scope::Operator))
            }
            Source::Query(_) | Source::Missing => false,
        }
    }
    /// Trade a long-lived bearer (a legacy link's token, or one a page kept
    /// in storage) for a device session: the host token buys an operator
    /// session; a pairing or other remote-user record buys a session of its
    /// own scope that dies with it. Worker and provider credentials buy
    /// nothing. A session secret answers itself.
    pub(crate) fn exchange(&self, token: &str) -> anyhow::Result<Option<(String, Record)>> {
        let Some(path) = self.scoped_tokens.as_ref() else {
            return Ok(None);
        };
        if token.is_empty() {
            return Ok(None);
        }
        if self.is_host(token) {
            return auth::mint_session(path, Scope::Operator, "").map(Some);
        }
        let Some(record) = (auth::Store { path: path.clone() }).lookup(token) else {
            return Ok(None);
        };
        let scope = match record.scope() {
            Some(scope @ (Scope::View | Scope::Triage | Scope::Operator)) => scope,
            _ => return Ok(None),
        };
        if record.is_session() {
            return Ok(Some((token.to_owned(), record)));
        }
        let service = record.facade_authority
            || !record.provides().is_empty()
            || record.label.starts_with("session:")
            || record
                .metadata
                .get("role")
                .is_some_and(|role| !role.is_null() && role != "");
        if service {
            // A service credential (a node's, a facade caller's, an agent
            // session's) is not a user's link; trading it would mint a browser
            // credential nobody paired.
            return Ok(None);
        }
        auth::mint_session(path, scope, &record.id()).map(Some)
    }
    /// Whether this browser already holds a live session bought with
    /// `token`, so a reopened legacy link need not mint another.
    fn holds_session_from(&self, headers: &HeaderMap, token: &str) -> bool {
        let Some(session) = cookie(headers).and_then(|secret| self.session(&secret)) else {
            return false;
        };
        if self.is_host(token) {
            return session.parent.is_empty() && session.scope() == Some(Scope::Operator);
        }
        !session.parent.is_empty()
            && auth::credential_eq(&session.parent, &auth::fingerprint(token))
    }
}

pub(super) fn no_store(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

/// Remember what kind of device this is, for the owner's list of them. Not
/// worth failing a pairing over.
pub(super) fn note_device(path: &std::path::Path, record: &Record, user_agent: &str) {
    if let Err(error) = auth::note_device(path, record, user_agent) {
        eprintln!("could not note a paired device's kind: {error}");
    }
}

pub(super) fn user_agent(headers: &HeaderMap) -> String {
    let agent = headers.get(header::USER_AGENT);
    agent
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

fn paired(record: &Record) -> serde_json::Value {
    json!({"paired":true,"scope":record.scope,"expires":record.expires})
}

/// `GET /auth/pair`: is this browser paired? Answers from the cookie alone,
/// slides a live session's expiry and re-issues the cookie with a fresh
/// lifetime; clears a cookie that no longer authenticates.
pub(crate) async fn status(
    State(auth): State<Auth>,
    tls: Option<Extension<Tls>>,
    headers: HeaderMap,
) -> Response {
    let secure = secure(&headers, tls.is_some());
    // A hub started without a token admits every bus client: say so, so
    // the page connects instead of asking for a pairing it cannot use.
    if auth.token.is_empty() {
        return no_store(Json(json!({"paired":false,"open":true})).into_response());
    }
    let Some(secret) = cookie(&headers) else {
        return no_store(Json(json!({"paired":false})).into_response());
    };
    // The cookie is cleared only when the store says, definitively, that it
    // names no live session. A store that cannot be read right now answers
    // 503 and leaves the cookie alone.
    let looked_up = {
        let (auth, secret) = (auth.clone(), secret.clone());
        tokio::task::spawn_blocking(move || auth.session_checked(&secret)).await
    };
    let found = match looked_up {
        Ok(Ok(found)) => found,
        _ => {
            return no_store(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error":"pairing store unavailable"})),
                )
                    .into_response(),
            );
        }
    };
    let Some(found) = found else {
        let mut response = Json(json!({"paired":false})).into_response();
        response
            .headers_mut()
            .insert(header::SET_COOKIE, clear_cookie(secure));
        return no_store(response);
    };
    // Slide the expiry. If that write fails, the session is still live:
    // answer from the lookup and keep the cookie.
    let refreshed = match auth.scoped_tokens.clone() {
        Some(path) => {
            let (secret, agent) = (secret.clone(), user_agent(&headers));
            tokio::task::spawn_blocking(move || {
                let refreshed = auth::refresh_session(&path, &secret)?;
                if let Some(record) = &refreshed {
                    note_device(&path, record, &agent);
                }
                anyhow::Ok(refreshed)
            })
            .await
        }
        None => Ok(Ok(Some(found.clone()))),
    };
    let record = match refreshed {
        // Revoked or expired between the lookup and the refresh.
        Ok(Ok(None)) => {
            let mut response = Json(json!({"paired":false})).into_response();
            response
                .headers_mut()
                .insert(header::SET_COOKIE, clear_cookie(secure));
            return no_store(response);
        }
        Ok(Ok(Some(record))) => record,
        _ => found,
    };
    let mut response = Json(paired(&record)).into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, set_cookie(&secret, secure));
    no_store(response)
}

/// `POST /auth/pair`: redeem `{"code"}` (a pairing link's fragment), or trade
/// an `Authorization: Bearer` long-lived token a page still holds, for a
/// device session cookie. A browser's request must come from this origin.
pub(crate) async fn pair(
    State(auth): State<Auth>,
    tls: Option<Extension<Tls>>,
    socket: Option<axum::extract::ConnectInfo<super::policy::Socket>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if headers.contains_key(header::ORIGIN) && !same_origin(&headers, tls.is_some()) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    let peer = peer_key(
        socket.and_then(|socket| socket.0.peer),
        &headers,
        auth.behind_proxy,
    );
    if let Err(wait) = auth.limiter.check(&peer) {
        let mut response = (
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed pairing attempts; try again shortly",
        )
            .into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(wait));
        return no_store(response);
    }
    let Some(path) = auth.scoped_tokens.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "pairing is not available on this hub",
        )
            .into_response();
    };
    let bearer = bearer(&headers).map(str::to_owned);
    let code = if bearer.is_none() {
        let Ok(body) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return (StatusCode::BAD_REQUEST, "expected {\"code\": \"…\"}").into_response();
        };
        match body.get("code").and_then(serde_json::Value::as_str) {
            Some(code) if !code.trim().is_empty() => code.trim().to_owned(),
            _ => return (StatusCode::BAD_REQUEST, "expected {\"code\": \"…\"}").into_response(),
        }
    } else {
        String::new()
    };
    let exchanged = {
        let (auth, agent) = (auth.clone(), user_agent(&headers));
        tokio::task::spawn_blocking(move || {
            let made = match bearer {
                Some(token) => auth.exchange(&token),
                None => crate::pairing::pair(&path, &code),
            }?;
            if let Some((_, record)) = &made {
                note_device(&path, record, &agent);
            }
            anyhow::Ok(made)
        })
        .await
    };
    let (secret, record) = match exchanged {
        Ok(Ok(Some(pair))) => pair,
        Ok(Ok(None)) => {
            auth.limiter.fail(&peer);
            return no_store(
                (
                    StatusCode::UNAUTHORIZED,
                    "this pairing code is not valid: it may have expired or been used; create a new pairing link",
                )
                    .into_response(),
            );
        }
        _ => {
            return (StatusCode::SERVICE_UNAVAILABLE, "pairing store unavailable").into_response();
        }
    };
    let mut response = Json(paired(&record)).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        set_cookie(&secret, secure(&headers, tls.is_some())),
    );
    no_store(response)
}

/// `DELETE /auth/pair`: sign this browser out. Its device session is revoked
/// (so its open sockets close and it leaves the owner's device list) and the
/// cookie cleared. A session's own origin must ask: nothing else may sign a
/// phone out, a request that names no origin included. The cookie goes only once the session is revoked, so a failure
/// leaves the page signed in and able to try again.
pub(crate) async fn sign_out(
    State(auth): State<Auth>,
    tls: Option<Extension<Tls>>,
    headers: HeaderMap,
) -> Response {
    let held = cookie(&headers);
    if (held.is_some() || headers.contains_key(header::ORIGIN))
        && !same_origin(&headers, tls.is_some())
    {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    if auth.token.is_empty() {
        return no_store(Json(json!({"paired":false,"open":true})).into_response());
    }
    if let Some(secret) = held {
        let auth = auth.clone();
        let revoked = tokio::task::spawn_blocking(move || {
            let Some(found) = auth.session_checked(&secret)? else {
                return anyhow::Ok(());
            };
            if let Some(path) = &auth.scoped_tokens {
                auth::revoke(path, &found.id())?;
            }
            Ok(())
        })
        .await;
        if !matches!(revoked, Ok(Ok(()))) {
            return no_store(
                (StatusCode::SERVICE_UNAVAILABLE, "pairing store unavailable").into_response(),
            );
        }
    }
    let mut response = Json(json!({"paired":false})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        clear_cookie(secure(&headers, tls.is_some())),
    );
    no_store(response)
}

/// Whether a legacy-link request is a person opening the page, worth a
/// device session: not a speculative prefetch or prerender, and (where the
/// browser says) a navigation rather than a subresource fetch. Anything else
/// still gets the redirect, just no new session record.
fn opens_a_page(headers: &HeaderMap) -> bool {
    let says = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase())
    };
    let speculative = says("sec-purpose")
        .is_some_and(|v| v.contains("prefetch") || v.contains("prerender"))
        || says("purpose").is_some_and(|v| v.contains("prefetch") || v.contains("prerender"))
        || says("x-moz").is_some_and(|v| v == "prefetch");
    let navigation = says("sec-fetch-mode").is_none_or(|mode| mode == "navigate");
    !speculative && navigation
}

/// A page request whose URL carries `?token=`: move the browser to the same
/// URL without it (other parameters kept). With legacy links accepted, a
/// token that authenticates is first traded for a device session cookie.
/// `None` when the URL carries no token.
pub(crate) async fn legacy_link(
    auth: &Auth,
    surface: &'static str,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    tls: bool,
) -> Option<Response> {
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query?.as_bytes())
        .into_owned()
        .collect();
    let token = pairs
        .iter()
        .find(|(k, v)| k == "token" && !v.is_empty())
        .map(|(_, v)| v.clone())?;
    let rest: Vec<_> = pairs.iter().filter(|(k, _)| k != "token").collect();
    let mut location = path.to_owned();
    if !rest.is_empty() {
        let mut encoded = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in rest {
            encoded.append_pair(k, v);
        }
        location.push('?');
        location.push_str(&encoded.finish());
    }
    let mut response = (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, HeaderValue::from_str(&location).ok()?)],
    )
        .into_response();
    let accepted = auth.legacy == LegacyLinks::Accept;
    warn_legacy(surface, accepted);
    if accepted && opens_a_page(headers) && !auth.holds_session_from(headers, &token) {
        let exchange = {
            let auth = auth.clone();
            tokio::task::spawn_blocking(move || auth.exchange(&token)).await
        };
        if let Ok(Ok(Some((secret, _)))) = exchange {
            response.headers_mut().insert(
                header::SET_COOKIE,
                set_cookie(&secret, secure(headers, tls)),
            );
        }
    }
    Some(no_store(response))
}
