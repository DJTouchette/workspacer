//! Optional network adapter. The embedded runtime never calls this unless a
//! host explicitly requests a listener.
mod device;
pub(crate) mod policy;
pub(crate) mod session;
pub mod tls;
mod web;
mod wire;
use crate::{Connection, Handle, protocol::Frame, runtime::Outgoing};
use axum::{
    Json, Router,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
pub use session::LegacyLinks;
use session::Source;
use std::time::Duration;

#[derive(Clone)]
struct ServerState {
    hub: Handle,
    auth: session::Auth,
    policy: policy::Policy,
    idle: Option<std::sync::Arc<crate::services::topology::idle_host::IdleHost>>,
}

/// Any inbound request is use, and wakes a quiesced host. The bare health
/// check and the quiesce status page do not: a platform probe, or someone
/// checking why the host is still up, must not keep it awake.
async fn wake_on_inbound(
    State(idle): State<std::sync::Arc<crate::services::topology::idle_host::IdleHost>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if !matches!(request.uri().path(), "/health" | "/debug/quiesce-status") {
        idle.inbound();
    }
    next.run(request).await
}

/// Sleep-on-idle state and the outbound sockets still open. Operator
/// credential required; 404 when sleep-on-idle is off.
async fn quiesce_status(
    State(state): State<ServerState>,
    Query(query): Query<Credential>,
    headers: HeaderMap,
) -> Response {
    if !state.policy.host(&headers, None) {
        return (StatusCode::FORBIDDEN, "host not allowed").into_response();
    }
    let Some(idle) = &state.idle else {
        return (StatusCode::NOT_FOUND, "sleep-on-idle is off").into_response();
    };
    if !authorized(&state, &headers, &query) {
        return (StatusCode::UNAUTHORIZED, "operator credential required").into_response();
    }
    Json(idle.status()).into_response()
}
#[derive(Default, Deserialize)]
struct Credential {
    #[serde(default)]
    token: String,
    #[serde(default)]
    peer: String,
    #[serde(default)]
    identity: String,
    /// The hub protocol a federation peer speaks (`?hubProtocol=`); absent
    /// from builds before it existed.
    #[serde(default, rename = "hubProtocol")]
    hub_protocol: String,
    /// What this client can take smaller: see [`wire::Wire`].
    #[serde(default)]
    z: String,
    #[serde(default)]
    rows: String,
    /// What the client asks before it is connected: see [`first_frames`].
    #[serde(default)]
    first: String,
    /// A paired device's answer to a challenge: see [`device`].
    #[serde(default)]
    device: String,
    #[serde(default)]
    challenge: String,
    #[serde(default)]
    proof: String,
}

/// The bearer a header or query token presented. A query token that is a
/// user's credential (the host token or a `tokens.json` record: what old
/// pairing links carried) counts only while legacy links are accepted, and
/// is logged without its value either way. Any other query token (a plugin
/// sidecar's or webview's own token, which lives in this machine's process
/// environment or the app's webview, never in a link) passes as before.
/// Cookies are not read here: see [`bus`].
fn presented(
    state: &ServerState,
    headers: &HeaderMap,
    query: &Credential,
    surface: &'static str,
) -> String {
    match session::source(headers, &query.token) {
        Source::Header(token) => token.to_owned(),
        Source::Query(token) if state.auth.user_credential(token) => {
            let accepted = state.auth.legacy == LegacyLinks::Accept;
            session::warn_legacy(surface, accepted);
            if accepted {
                token.to_owned()
            } else {
                String::new()
            }
        }
        Source::Query(token) => token.to_owned(),
        Source::Cookie(_) | Source::Missing => String::new(),
    }
}
fn authorized(state: &ServerState, headers: &HeaderMap, query: &Credential) -> bool {
    let token = presented(state, headers, query, "/health");
    // Never print the presented credential or request URI in diagnostics.
    (!state.auth.token.is_empty() && crate::auth::credential_eq(&state.auth.token, &token))
        || state
            .auth
            .scoped_tokens
            .as_ref()
            .and_then(|path| crate::auth::Store { path: path.clone() }.lookup(&token))
            .is_some_and(|r| r.scope() == Some(crate::auth::Scope::Operator))
}

async fn health(
    State(state): State<ServerState>,
    Query(query): Query<Credential>,
    headers: HeaderMap,
) -> Response {
    if !state.policy.host(&headers, None) {
        return (StatusCode::FORBIDDEN, "host not allowed").into_response();
    }
    // Server mode is said even to the unauthenticated: a client must know a
    // sleeping host from a broken one before it holds a session.
    let sleeps = state.idle.is_some();
    if !authorized(&state, &headers, &query) {
        let mut body = json!({"status":"ok"});
        if sleeps {
            body["sleepsWhenIdle"] = true.into();
        }
        return Json(body).into_response();
    }
    match state.hub.health().await {
        Ok(mut value) => {
            if sleeps && value.is_object() {
                value["sleepsWhenIdle"] = true.into();
            }
            Json(value).into_response()
        }
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "hub stopped").into_response(),
    }
}

async fn bus(
    State(state): State<ServerState>,
    Query(query): Query<Credential>,
    headers: HeaderMap,
    socket: Option<axum::extract::ConnectInfo<policy::Socket>>,
    tls: Option<axum::Extension<session::Tls>>,
    ws: WebSocketUpgrade,
) -> Response {
    let local = socket.and_then(|socket| socket.0.local);
    if !state.policy.host(&headers, local) {
        return (StatusCode::FORBIDDEN, "host or origin not allowed").into_response();
    }
    if !query.device.is_empty() {
        return keyed_device(state, query, headers, ws).await;
    }
    if !state.policy.origin(&headers, local) {
        return (StatusCode::FORBIDDEN, "host or origin not allowed").into_response();
    }
    let credential = match session::source(&headers, &query.token) {
        Source::Cookie(secret) => {
            // A cookie rides every request the browser makes to this site, so
            // the handshake must prove it came from this exact origin.
            if !session::same_origin(&headers, tls.is_some()) {
                return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
            }
            // Only a live device session: never the host token or another
            // bearer planted in a cookie.
            if state.auth.session(&secret).is_none() {
                return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
            }
            if let Some(path) = state.auth.scoped_tokens.clone() {
                let secret = secret.clone();
                tokio::task::spawn_blocking(move || crate::auth::refresh_session(&path, &secret));
            }
            secret
        }
        _ => presented(&state, &headers, &query, "/bus"),
    };
    let connection = match state
        .hub
        .connect_authenticated_context(credential, query.peer == "1", query.identity == "1")
        .await
    {
        Ok(connection) => connection,
        Err(_) => return (StatusCode::UNAUTHORIZED, "unauthorized").into_response(),
    };
    // An authenticated federation peer of another hub protocol would call
    // and forward the other build's method and event names: refuse it,
    // saying why.
    if query.peer == "1"
        && let Some(mismatch) = crate::protocol::hub_protocol_mismatch(
            "a federation peer",
            query.hub_protocol.parse().unwrap_or(0),
        )
    {
        drop(connection);
        eprintln!("hub: refused a federation link: {mismatch}");
        return (StatusCode::CONFLICT, mismatch.to_string()).into_response();
    }
    let wire = wire::Wire::asked(&query.z, &query.rows);
    let first = first_frames(&query.first);
    let linked_hub = query.peer == "1";
    ws.max_message_size(64 << 20)
        .max_frame_size(64 << 20)
        .on_upgrade(move |socket| connected(socket, connection, wire, first, linked_hub))
        .into_response()
}

/// `/bus` for a page of another hub, whose key signed this hub's challenge.
/// The proof is the whole credential: a cookie or header sent along counts for
/// nothing, and the page's origin is the one the device was paired from.
async fn keyed_device(
    state: ServerState,
    query: Credential,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let proof = device::Proof {
        id: query.device,
        challenge: query.challenge,
        proof: query.proof,
    };
    let record = match device::proven(&state.auth, &headers, device::Purpose::Bus, &proof) {
        Ok(record) => record,
        Err(status) => return (status, "unauthorized").into_response(),
    };
    if let Some(path) = state.auth.scoped_tokens.clone() {
        let id = record.id();
        tokio::task::spawn_blocking(move || crate::auth::refresh_keyed(&path, &id));
    }
    let Ok(connection) = state.hub.connect_keyed_device(record.id()).await else {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };
    let wire = wire::Wire::asked(&query.z, &query.rows);
    let first = first_frames(&query.first);
    ws.max_message_size(64 << 20)
        .max_frame_size(64 << 20)
        .on_upgrade(move |socket| connected(socket, connection, wire, first, false))
        .into_response()
}

/// The reads `/bus?first=` may carry. Reads only: a URL must not change
/// anything, whoever wrote it.
const FIRST_READS: &[&str] = &[
    "federation.peers",
    "sessionArchive.get",
    "sessionOpen.get",
    "sessions.conversation",
    "sessions.snapshots",
];
const FIRST_MOST: usize = 8;

/// The frames a client put in its dial URL (`first`, a JSON array): what it
/// will ask the moment it is connected, handled as if sent then, so the
/// answers leave with the handshake instead of a round trip later. `None`
/// when there are none, or when one is anything but a subscription or one of
/// [`FIRST_READS`]: the client then sends them all itself.
fn first_frames(first: &str) -> Option<Vec<Frame>> {
    let frames: Vec<Frame> = serde_json::from_str(first).ok()?;
    let allowed = |frame: &Frame| {
        frame.op == "subscribe"
            || (frame.op == "call" && FIRST_READS.contains(&frame.method.as_str()))
    };
    (!frames.is_empty() && frames.len() <= FIRST_MOST && frames.iter().all(allowed))
        .then_some(frames)
}

async fn connected(
    socket: WebSocket,
    mut connection: Connection,
    mut wire: wire::Wire,
    first: Option<Vec<Frame>>,
    linked_hub: bool,
) {
    connection.mark_network_transport();
    let inbound = connection.inbound();
    let (mut writer, mut reader) = socket.split();
    if let Some(frames) = first {
        // Said before anything else, so the client knows not to ask again.
        let taken = Message::Text(r#"{"op":"first"}"#.into());
        let said = tokio::time::timeout(Duration::from_secs(5), writer.send(taken)).await;
        if !matches!(said, Ok(Ok(()))) {
            return;
        }
        for frame in frames {
            if inbound.send(frame).await.is_err() {
                return;
            }
        }
    }
    // Read and write side by side: a large reply crossing a slow link must
    // not hold back an approval or a stop arriving on the same socket. The
    // socket answers pings itself while it is read.
    let (refused, mut refusals) = tokio::sync::mpsc::channel(4);
    let read = async {
        while let Some(Ok(message)) = reader.next().await {
            let decoded = match &message {
                Message::Text(text) => Frame::decode(text.as_bytes()),
                Message::Binary(bytes) => Frame::decode(bytes),
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => break,
            };
            match decoded {
                Ok(frame) => {
                    if inbound.send(frame).await.is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let frame = Frame::error("", "bad frame: invalid JSON frame");
                    let _ = refused.send(Outgoing::Frame(Box::new(frame))).await;
                }
            }
        }
    };
    let write = async {
        loop {
            let next = async {
                if linked_hub {
                    connection.recv_outgoing_or_missed().await
                } else {
                    connection.recv_outgoing().await
                }
            };
            let outgoing = tokio::select! {
                Some(frame) = refusals.recv() => frame,
                frame = next => match frame { Some(f) => f, None => break },
            };
            let Some(message) = wire.encode(outgoing).await else {
                break;
            };
            let budget = wire::write_budget(&message);
            if !matches!(
                tokio::time::timeout(budget, writer.send(message)).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    };
    tokio::select! {
        () = read => (),
        () = write => (),
    }
    if let Some(code) = connection.close_code() {
        let frame = axum::extract::ws::CloseFrame {
            code,
            reason: "machine stopping; reconnect only to wake".into(),
        };
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            writer.send(Message::Close(Some(frame))),
        )
        .await;
    }
    let _ = tokio::time::timeout(Duration::from_millis(100), writer.close()).await;
}

/// How the hub's listener authenticates and encrypts.
pub(crate) struct Listen {
    pub token: String,
    pub scoped_tokens: Option<std::path::PathBuf>,
    pub legacy: LegacyLinks,
    pub tls: Option<tls::Identity>,
    /// See `Options::behind_proxy`.
    pub behind_proxy: bool,
    /// Sleep-on-idle: told of every inbound request, and answers
    /// `/debug/quiesce-status`.
    pub idle: Option<std::sync::Arc<crate::services::topology::idle_host::IdleHost>>,
}

#[cfg(test)]
impl Listen {
    /// Plain HTTP, legacy links accepted: the shape most server tests need.
    fn plain(token: &str, scoped_tokens: Option<std::path::PathBuf>) -> Self {
        Self {
            token: token.into(),
            scoped_tokens,
            legacy: LegacyLinks::Accept,
            tls: None,
            behind_proxy: false,
            idle: None,
        }
    }
}

pub(crate) async fn serve(
    listener: tokio::net::TcpListener,
    hub: Handle,
    listen: Listen,
    plugins: Option<Router>,
    trusted_hosts: policy::TrustedHosts,
) -> anyhow::Result<()> {
    let policy = policy::Policy::shared(listener.local_addr()?.ip(), trusted_hosts);
    let auth = session::Auth {
        token: listen.token,
        scoped_tokens: listen.scoped_tokens,
        legacy: listen.legacy,
        behind_proxy: listen.behind_proxy,
        limiter: Default::default(),
        challenges: Default::default(),
        device_limiter: Default::default(),
    };
    let assets = web::router(auth.clone())?;
    let idle = listen.idle;
    let mut router = Router::new()
        .route("/health", get(health))
        .route("/bus", get(bus))
        .route("/debug/quiesce-status", get(quiesce_status))
        .with_state(ServerState {
            hub,
            auth,
            policy: policy.clone(),
            idle: idle.clone(),
        })
        .merge(assets);
    if let Some(plugins) = plugins {
        router = router.merge(plugins);
    }
    if let Some(idle) = idle {
        router = router.layer(axum::middleware::from_fn_with_state(idle, wake_on_inbound));
    }
    router = router.layer(axum::middleware::from_fn_with_state(policy, policy::guard));
    if let Some(identity) = listen.tls {
        return tls::serve(listener, router, identity).await;
    }
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<policy::Socket>(),
    )
    // Match Go net.TCPConn and our outbound clients: event subscribers have
    // no application reply to carry an ACK, so Nagle can add a delayed-ACK wait.
    .tcp_nodelay(true)
    .await?;
    Ok(())
}

#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tests;
