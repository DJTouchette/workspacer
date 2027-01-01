#![allow(dead_code)] // wired into call sites incrementally as the TUI moves onto the bus

//! Hub-bus client for the TUI — a reconnecting WebSocket caller + event
//! subscriber, the Rust counterpart of the Go `internal/busclient`. It speaks
//! the hub protocol over `ws://<addr>/bus`:
//!
//!   call:      {"op":"call","id":..,"method":..,"params":..} → {"op":"result"|"error",..}
//!   subscribe: {"op":"subscribe","topics":[..]}              → {"op":"event","event":{type,data}}
//!
//! This is the seam that lets the TUI stop talking to claudemon directly and
//! mirror the desktop app: capability calls (spawn/message/approve/…) become
//! `call`s, and live updates (`sessions.snapshot`, `pty.bytes.<id>`,
//! `sessions.statusline`) arrive as events. Subscriptions are remembered and
//! re-sent on reconnect.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{connect_async_with_config, tungstenite::Message};
use workspacer_kernel::{methods, refusal, CodexAccess, Refusal};

use crate::types::{HostName, SessionId};

/// A delivered bus event.
#[derive(Clone, Debug)]
pub struct BusEvent {
    pub topic: String,
    pub data: Value,
    /// Which peer hub the event came from, stamped on the ENVELOPE by the local
    /// hub's federation link (`hub: "<peerName>"`). `None` means local — the
    /// payload itself is never rewritten, so discriminating on this field is
    /// the only way to tell a remote `sessions.snapshot` from a local one.
    pub hub: Option<HostName>,
}

/// Synthetic topic delivered once per successful (re)connect, before any real
/// frames. Not a hub topic — underscore-prefixed so it can never collide with
/// one. The app uses it to (re)seed call-derived state (the federated fleet):
/// events alone can't fix restart-blindness, and the bus client is otherwise
/// silent about its own connection state.
pub const TOPIC_BUS_CONNECTED: &str = "_bus.connected";
/// The connection ended, or (with the reason as text) could not be made.
pub const TOPIC_BUS_DISCONNECTED: &str = "_bus.disconnected";

/// Synthetic topic carrying the hub's `hello` greeting — the TIER this
/// connection authenticated as (`scope`, plus the method allowlist a scoped
/// token holds). Not a real bus topic either; the hub sends `hello` once the
/// token resolves, and republishing it here is what lets the app gate a
/// control it would otherwise offer and have refused. `nodes.wake` is
/// host-authority only, so the remote-node surface needs this to know whether
/// to offer a wake at all — see [`crate::nodes::wake_affordance`].
pub const TOPIC_BUS_HELLO: &str = "_bus.hello";

enum Command {
    Call {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value>>,
    },
    Subscribe(Vec<String>),
}

/// A cloneable handle to the bus connection. Calls and subscriptions are
/// forwarded to the background task that owns the socket.
#[derive(Clone)]
pub struct BusClient {
    cmd_tx: mpsc::UnboundedSender<Command>,
    /// Why the connected hub cannot be used: its hello stated another hub
    /// protocol. Calls are refused with this instead of reaching a hub that
    /// would answer each with "unknown method".
    incompatible: Arc<Mutex<Option<String>>>,
}

/// Why this TUI cannot drive the hub whose `hello` this is: it states another
/// hub protocol (`hubProtocol`; absent is 1, a build from before the
/// number). `None` when both speak this build's protocol.
pub fn hello_protocol_mismatch(hello: &Value) -> Option<String> {
    workspacer_kernel::app_protocol_mismatch(hello.get("hubProtocol").and_then(Value::as_u64))
}

impl BusClient {
    /// Connect (reconnecting in the background) and return the handle plus a
    /// receiver of every delivered event.
    pub fn connect(
        url: String,
        token: Option<String>,
    ) -> (BusClient, mpsc::UnboundedReceiver<BusEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let incompatible = Arc::new(Mutex::new(None));
        tokio::spawn(run(url, token, cmd_rx, event_tx, incompatible.clone()));
        (
            BusClient {
                cmd_tx,
                incompatible,
            },
            event_rx,
        )
    }

    /// Invoke a capability and await its result.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        if let Some(reason) = self
            .incompatible
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Err(anyhow!("{reason}; request was not sent"));
        }
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(Command::Call {
                method: method.to_string(),
                params,
                reply,
            })
            .map_err(|_| anyhow!("bus client closed"))?;
        rx.await
            .map_err(|_| anyhow::Error::new(OutcomeUnknown("bus call dropped")))?
    }

    /// Subscribe to topics (exact, `ns.*`, or `*`). Remembered across reconnects.
    pub fn subscribe(&self, topics: Vec<String>) -> Result<()> {
        self.cmd_tx
            .send(Command::Subscribe(topics))
            .map_err(|_| anyhow!("bus client closed"))
    }
}

/// A call whose request frame was written but whose answer never came (the
/// connection dropped, or the call was dropped): the hub may have acted on it.
/// Not a refusal. Any other error is one the hub gave, or came before the
/// request went out.
#[derive(Debug)]
pub struct OutcomeUnknown(pub &'static str);

impl std::fmt::Display for OutcomeUnknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: the request went out, and its answer never came",
            self.0
        )
    }
}

impl std::error::Error for OutcomeUnknown {}

/// Whether a hub refused a message because its session has ended. An older
/// one says it in words only.
fn has_ended(error: &anyhow::Error) -> bool {
    match Refusal::of(error.as_ref()) {
        Some(why) => why.code == refusal::ENDED || why.code == refusal::GONE,
        None => error.to_string().contains("has ended and cannot accept"),
    }
}

/// The bus handshake. The token goes in an `Authorization: Bearer` header,
/// never the URL: a query string ends up in proxy and access logs, and the
/// hub only accepts a URL token for old links (with a logged warning).
fn dial_request(
    url: &str,
    token: &Option<String>,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = url.into_client_request()?;
    if let Some(t) = token.as_deref().filter(|t| !t.is_empty()) {
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {t}").parse()?);
    }
    Ok(request)
}

fn disconnected(error: Option<&str>) -> BusEvent {
    BusEvent {
        topic: TOPIC_BUS_DISCONNECTED.to_string(),
        data: error.map_or(Value::Null, Value::from),
        hub: None,
    }
}

async fn run(
    url: String,
    token: Option<String>,
    mut cmd_rx: mpsc::UnboundedReceiver<Command>,
    event_tx: mpsc::UnboundedSender<BusEvent>,
    incompatible: Arc<Mutex<Option<String>>>,
) {
    let mut topics: Vec<String> = Vec::new();
    let mut counter: u64 = 1;
    let mut backoff = Duration::from_secs(1);
    let mut refused: Option<String> = None;

    loop {
        let conn = match dial_request(&url, &token) {
            // No Nagle: a keystroke or an approval must not wait for the ACK of
            // the frame before it, which a remote hub sends a round trip later.
            Ok(request) => connect_async_with_config(request, None, true)
                .await
                .map_err(anyhow::Error::from),
            Err(error) => Err(error),
        };
        let ws = match conn {
            Ok((ws, _)) => ws,
            Err(error) => {
                // Said once per reason: a hub that is down, or one that
                // refuses the token, answers every try the same.
                let error = error.to_string();
                if refused.as_ref() != Some(&error) {
                    let _ = event_tx.send(disconnected(Some(&error)));
                    refused = Some(error);
                }
                tokio::time::sleep(backoff).await;
                if backoff < Duration::from_secs(10) {
                    backoff *= 2;
                }
                continue;
            }
        };
        backoff = Duration::from_secs(1);
        refused = None;
        let (mut write, mut read) = ws.split();

        // Tell the app the socket is (back) up, so call-seeded state (the
        // federated fleet) can re-seed. Sent before any subscription so the
        // seed always precedes the events it will be reconciled against.
        let _ = event_tx.send(BusEvent {
            topic: TOPIC_BUS_CONNECTED.to_string(),
            data: Value::Null,
            hub: None,
        });

        // Re-prime subscriptions on every (re)connect.
        if !topics.is_empty() {
            let frame = json!({ "op": "subscribe", "topics": topics });
            let _ = write.send(Message::Text(frame.to_string())).await;
        }

        let mut pending: HashMap<String, oneshot::Sender<Result<Value>>> = HashMap::new();
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    None => return, // handle dropped → shut down
                    Some(Command::Subscribe(mut t)) => {
                        // Asking again for what is followed already is free.
                        t.retain(|topic| !topics.contains(topic));
                        if t.is_empty() {
                            continue;
                        }
                        let frame = json!({ "op": "subscribe", "topics": t });
                        let _ = write.send(Message::Text(frame.to_string())).await;
                        topics.extend(t);
                    }
                    // Queued while the hub was away, and given up since.
                    Some(Command::Call { reply, .. }) if reply.is_closed() => {}
                    Some(Command::Call { method, params, reply }) => {
                        let id = format!("c{counter}");
                        counter += 1;
                        let frame = json!({ "op": "call", "id": id, "method": method, "params": params });
                        if write.send(Message::Text(frame.to_string())).await.is_err() {
                            let _ = reply.send(Err(anyhow!("bus write failed")));
                        } else {
                            pending.insert(id, reply);
                        }
                    }
                },
                // Any disconnect (None / error / close) drops out to reconnect.
                msg = read.next() => match msg {
                    Some(Ok(m)) if !m.is_close() => {
                        if let Message::Text(txt) = m {
                            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                                if v.get("op").and_then(Value::as_str) == Some("hello") {
                                    let mismatch = hello_protocol_mismatch(&v);
                                    // Calls written before the greeting was
                                    // read went out: what came of them is
                                    // unknown. Later ones are refused unsent.
                                    if mismatch.is_some() {
                                        for (_, tx) in pending.drain() {
                                            let _ = tx.send(Err(OutcomeUnknown("bus hub speaks another protocol").into()));
                                        }
                                    }
                                    *incompatible.lock().unwrap_or_else(|e| e.into_inner()) = mismatch;
                                }
                                handle_frame(v, &mut pending, &event_tx);
                            }
                        }
                    }
                    _ => break,
                },
            }
        }

        // Disconnected — fail any in-flight calls so callers don't hang, then
        // loop back to reconnect.
        let _ = event_tx.send(disconnected(None));
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(OutcomeUnknown("bus disconnected").into()));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn handle_frame(
    v: Value,
    pending: &mut HashMap<String, oneshot::Sender<Result<Value>>>,
    event_tx: &mpsc::UnboundedSender<BusEvent>,
) {
    match v.get("op").and_then(|o| o.as_str()) {
        Some("result") => {
            if let Some(id) = v.get("id").and_then(|i| i.as_str()) {
                if let Some(tx) = pending.remove(id) {
                    let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                }
            }
        }
        Some("error") => {
            if let Some(id) = v.get("id").and_then(|i| i.as_str()) {
                if let Some(tx) = pending.remove(id) {
                    let err = v
                        .get("error")
                        .and_then(|e| e.as_str())
                        .unwrap_or("bus error");
                    let _ = tx.send(Err(match v["code"].as_str() {
                        Some(code) => anyhow::Error::new(Refusal {
                            code: code.to_owned(),
                            message: err.to_owned(),
                            session: v["sessionId"].as_str().map(str::to_owned),
                        }),
                        None => anyhow!(err.to_string()),
                    }));
                }
            }
        }
        Some("event") => {
            if let Some(ev) = v.get("event") {
                let topic = ev
                    .get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let data = ev.get("data").cloned().unwrap_or(Value::Null);
                // The federation stamp lives on the envelope, not the payload;
                // absent or empty means the event is local.
                let hub = ev
                    .get("hub")
                    .and_then(|h| h.as_str())
                    .filter(|h| !h.is_empty())
                    .map(HostName::from);
                let _ = event_tx.send(BusEvent { topic, data, hub });
            }
        }
        // The greeting names the tier this token holds. A trusted (host or
        // operator) conn reports "operator"; a scoped one reports its own tier;
        // a plugin token reports none at all. Absent therefore means "not
        // operator", which is the safe reading for anything that spends money.
        Some("hello") => {
            let _ = event_tx.send(BusEvent {
                topic: TOPIC_BUS_HELLO.to_string(),
                data: v.clone(),
                hub: None,
            });
        }
        _ => {} // subscribed / unsubscribed acks
    }
}

/// The new session's id from a `launch.spawn` reply (`{"sessionId": …}`).
fn launched_id(reply: Value) -> Result<SessionId> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Launched {
        session_id: SessionId,
    }
    serde_json::from_value::<Launched>(reply)
        .map(|launched| launched.session_id)
        .map_err(|_| anyhow!("launch.spawn returned no sessionId"))
}

/// Routes agent-driving capability calls through the bus when connected, else
/// straight to claudemon. The verbs here map 1:1 to brain capabilities with
/// simple `{sessionId, …}` params; spawn (argv) and raw PTY input still go
/// claudemon-direct (they need argv/bytes handling the bus path doesn't cover
/// yet). Cheap to clone — both fields are handles.
#[derive(Clone)]
pub struct Driver {
    pub claudemon: crate::claudemon::Claudemon,
    pub bus: Option<BusClient>,
    /// Transport for Claude sessions this TUI spawns (config `transport`,
    /// default stream). Stated on BOTH paths on purpose: the bus path used to
    /// send no transport at all, so the hub filled it in from the desktop's
    /// `claude.transport` — meaning the same TUI spawned a stream session when
    /// the desktop happened to own the hub and a PTY one when it didn't. Nobody
    /// chose that; it was a config default leaking across a seam.
    pub transport: crate::config::Transport,
    /// When set, the session this driver targets lives on a peer hub of that
    /// name: capability calls go out hub-qualified (`hub:<peer>/<method>`) and
    /// the claudemon fallback is refused — there is no local daemon that knows
    /// the session. `None` is the local path, unchanged.
    pub hub: Option<HostName>,
    /// Give a fresh launch a git worktree of its own, or have it refused.
    /// Only a hub can make one.
    pub worktree: bool,
}

impl Driver {
    /// Qualify a capability name for the driver's hub, if any. The hub routes
    /// `hub:<peer>/<method>` over its federation link to that peer.
    fn method(&self, name: &str) -> String {
        match &self.hub {
            Some(peer) => format!("hub:{peer}/{name}"),
            None => name.to_string(),
        }
    }

    /// The `launch.providers` rows of the driver's hub, if it answers.
    pub async fn providers(&self) -> Option<Value> {
        let method = self.method(methods::LAUNCH_PROVIDERS);
        self.bus.as_ref()?.call(&method, json!({})).await.ok()
    }

    pub async fn message(&self, sid: &str, text: &str) -> Result<()> {
        match (&self.bus, &self.hub) {
            (Some(b), _) => b
                .call(
                    &self.method(methods::SESSIONS_SEND_MESSAGE),
                    json!({ "sessionId": sid, "text": text, "resumePaused": true }),
                )
                .await
                .map(|_| ()),
            (None, Some(_)) => Err(anyhow!("remote session but no hub bus connection")),
            (None, None) => self.claudemon.message(sid, text).await,
        }
    }

    /// [`Self::message`] to `agent`, a stopped session. The hub brings back
    /// one that is paused; one that has ended is resumed first. Its id then.
    pub async fn message_stopped(
        &self,
        agent: crate::types::Agent,
        profile: &crate::profiles::Profile,
        text: &str,
    ) -> Result<SessionId> {
        let sid = agent.session_id.clone();
        if self.bus.is_some() {
            match self.message(sid.as_str(), text).await {
                Err(why) if has_ended(&why) => {}
                sent => return sent.map(|()| sid),
            }
        }
        let cwd = agent.cwd_str().to_owned();
        let resumed = self.spawn_as(cwd, profile, Some(agent), None).await?;
        let sid = resumed.session_id;
        self.message(sid.as_str(), text).await?;
        Ok(sid)
    }

    pub async fn answer_text(&self, sid: &str, text: &str) -> Result<()> {
        // Remote: `sessions.answer` is not reliably available across federation
        // (the peer's provider set varies) — the chosen text goes down the
        // ordinary message path instead, which every peer provides.
        if self.hub.is_some() {
            return self.message(sid, text).await;
        }
        match &self.bus {
            Some(b) => b
                .call(
                    methods::SESSIONS_ANSWER,
                    json!({ "sessionId": sid, "text": text }),
                )
                .await
                .map(|_| ()),
            None => self.claudemon.answer_text(sid, text).await,
        }
    }

    pub async fn answer_all(&self, sid: &str, answers: Vec<String>) -> Result<()> {
        // Remote: no `sessions.answer` — the collected answers travel as one
        // message, newline-joined in question order (the caller has already
        // resolved digit picks to their labels; see `remote_answers`).
        if self.hub.is_some() {
            return self.message(sid, &answers.join("\n")).await;
        }
        match &self.bus {
            Some(b) => b
                .call(
                    methods::SESSIONS_ANSWER,
                    json!({ "sessionId": sid, "answers": answers }),
                )
                .await
                .map(|_| ()),
            None => self.claudemon.answer_all(sid, &answers).await,
        }
    }

    pub async fn answer_option(&self, sid: &str, option: u64) -> Result<()> {
        // Remote pick-by-number needs the option's TEXT (there is no
        // `sessions.answer` across federation); the App resolves the label and
        // routes through `answer_text`, so reaching here remotely is a bug.
        if self.hub.is_some() {
            return Err(anyhow!(
                "remote session — answer with the option text, not a number"
            ));
        }
        match &self.bus {
            Some(b) => b
                .call(
                    methods::SESSIONS_ANSWER,
                    json!({ "sessionId": sid, "option": option }),
                )
                .await
                .map(|_| ()),
            None => self.claudemon.answer_option(sid, option).await,
        }
    }

    pub async fn approve(
        &self,
        sid: &str,
        decision: &str,
        reason: Option<String>,
        request: Option<String>,
    ) -> Result<()> {
        match (&self.bus, &self.hub) {
            (Some(b), _) => {
                let mut params = json!({ "sessionId": sid, "decision": decision });
                if let Some(r) = reason {
                    params["reason"] = json!(r);
                }
                if let Some(id) = request {
                    params["requestId"] = json!(id);
                }
                b.call(&self.method(methods::SESSIONS_APPROVE), params)
                    .await
                    .map(|_| ())
            }
            (None, Some(_)) => Err(anyhow!("remote session but no hub bus connection")),
            (None, None) => self.claudemon.approve(sid, decision, reason, request).await,
        }
    }

    pub async fn signal(&self, sid: &str, signal: &str) -> Result<()> {
        match (&self.bus, &self.hub) {
            (Some(b), _) => b
                .call(
                    &self.method(methods::SESSIONS_SIGNAL),
                    json!({ "sessionId": sid, "signal": signal }),
                )
                .await
                .map(|_| ()),
            (None, Some(_)) => Err(anyhow!("remote session but no hub bus connection")),
            (None, None) => self.claudemon.signal(sid, signal).await,
        }
    }

    /// Have the hub send the messages it holds for a session.
    pub async fn send_held(&self, sid: &str) -> Result<()> {
        let bus = self.bus.as_ref();
        let bus = bus.ok_or_else(|| anyhow!("the queue needs the hub"))?;
        let method = self.method(methods::SESSIONS_QUEUE_RESUME);
        bus.call(&method, json!({ "sessionId": sid })).await?;
        Ok(())
    }

    /// Spawn a fresh Claude agent and return its session id.
    ///
    /// Both paths now *state* the transport rather than letting anything infer
    /// it (see the field's note). On stream, claudemon builds the headless argv
    /// from typed fields, so the profile is decomposed into model/yolo/env/
    /// extra_args; on PTY the TUI hands over a full argv as it always has. Over
    /// the bus, the brain does whichever of those the transport implies.
    pub async fn spawn(
        &self,
        cwd: String,
        profile: &crate::profiles::Profile,
        resume: Option<crate::types::Agent>,
    ) -> Result<SessionId> {
        self.spawn_as(cwd, profile, resume, None)
            .await
            .map(|launch| launch.session_id)
    }

    /// Spawn a fresh Claude agent that asks, whatever its profile or the
    /// hub's settings would give it. Over the bus the profile is not named: the
    /// hub then takes its default one's account and leaves its access flags.
    pub async fn spawn_asking(
        &self,
        cwd: String,
        profile: &crate::profiles::Profile,
    ) -> Result<SessionId> {
        let profile = crate::profiles::asking(profile);
        let Some(bus) = &self.bus else {
            return self.spawn(cwd, &profile, None).await;
        };
        let mut params = json!({
            "cwd": cwd,
            "transport": self.transport.as_str(),
            "permissionMode": "default",
            "skipPermissions": false,
        });
        if let Some(model) = crate::profiles::profile_model(&profile) {
            add_model(&mut params, "claude", model);
        }
        launched_id(call_proposing(bus, methods::LAUNCH_SPAWN, params, None).await?)
    }

    /// [`Self::spawn`], with the id the caller already shows the new agent
    /// under. Direct spawns pin it (they minted one here anyway). Over the bus
    /// it is proposed as `sessionId` on a fresh launch only: a hub that refuses
    /// the proposal is asked again without one, and a hub that ignores it
    /// answers with its own id, so the caller must go by the id returned.
    ///
    /// `resume` is a stopped session to start again, of any provider. The hub
    /// knows what it was launched with; `profile` is only for Claude without
    /// a hub.
    pub async fn spawn_as(
        &self,
        cwd: String,
        profile: &crate::profiles::Profile,
        resume: Option<crate::types::Agent>,
        proposed: Option<String>,
    ) -> Result<Launched> {
        // A resume names the session it reopens; nothing is proposed for it.
        let proposed = proposed.filter(|_| resume.is_none());
        let stream = self.transport == crate::config::Transport::Stream;
        // A resume keeps the model that was chosen for it. With a hub, that
        // knows it.
        let chosen = resume.as_ref().and_then(|agent| agent.chosen_model());
        let profile_model = match &chosen {
            Some(model) => Some(model.as_str()),
            None => crate::profiles::profile_model(profile),
        };
        let session_id = match &self.bus {
            Some(b) => {
                let mut params = json!({
                    "cwd": cwd,
                    "transport": self.transport.as_str(),
                });
                if let Some(agent) = &resume {
                    params["resumeSessionId"] = json!(agent.session_id);
                    params["provider"] = json!(agent.provider);
                } else {
                    params["profileId"] = json!(profile.id);
                    if let Some(model) = profile_model {
                        add_model(&mut params, "claude", model);
                    }
                }
                self.ask_worktree(&mut params);
                let res = call_proposing(b, methods::LAUNCH_SPAWN, params, proposed.as_deref())
                    .await
                    .map_err(|err| self.explain(err))?;
                let worktree = self.got_worktree(&res).await?;
                return Ok(Launched {
                    session_id: launched_id(res)?,
                    message_error: None,
                    worktree,
                });
            }
            None if resume.as_ref().is_some_and(|a| a.provider != "claude") => {
                let agent = resume.expect("checked above");
                if agent.provider == "acp" {
                    // Its command is in the settings, which the hub reads.
                    return Err(anyhow!(
                        "a custom agent is resumed through the hub: start wks-tui without --direct"
                    ));
                }
                let (provider, id) = (agent.provider.as_str(), agent.session_id.as_str());
                self.claudemon
                    .resume_managed(provider, &cwd, id, chosen.as_deref())
                    .await?
            }
            None if stream => {
                let resume = resume.map(|agent| agent.session_id.into_string());
                let session_id = resume
                    .clone()
                    .or(proposed)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                self.claudemon
                    .spawn_claude_stream(
                        &cwd,
                        profile_model,
                        crate::profiles::profile_skips_permissions(profile),
                        &session_id,
                        resume.as_deref(),
                        &crate::profiles::stream_extra_args(profile),
                        &crate::profiles::build_env(profile),
                    )
                    .await?
            }
            None => {
                let resumed = resume.is_some();
                let session_id = resume
                    .map(|agent| agent.session_id.into_string())
                    .or(proposed)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                let argv = crate::profiles::build_argv(profile, None, false, &session_id, resumed);
                let env = crate::profiles::build_env(profile);
                self.claudemon
                    .spawn(argv, cwd, env, &session_id, profile_model)
                    .await?
            }
        };
        Ok(Launched {
            session_id,
            message_error: None,
            worktree: None,
        })
    }

    fn ask_worktree(&self, params: &mut Value) {
        if self.worktree {
            params["worktree"] = json!(true);
            // Never in the project's own folder instead.
            params["requireWorktree"] = json!(true);
        }
    }

    /// Git's own words for a repository without a commit help nobody.
    fn explain(&self, err: anyhow::Error) -> anyhow::Error {
        if self.worktree && says_no_commit(&err.to_string()) {
            return anyhow!(NO_COMMIT);
        }
        err
    }

    /// What `receipt` says of the worktree that was asked for. An
    /// older hub does not know that it was required and starts the agent in
    /// the project's folder: that one is stopped.
    async fn got_worktree(&self, receipt: &Value) -> Result<Option<Worktree>> {
        if !self.worktree {
            return Ok(None);
        }
        let got = &receipt["worktree"];
        if got["allocated"] != true {
            let why = match got["error"].as_str() {
                Some(error) if says_no_commit(error) => NO_COMMIT,
                Some(error) => error,
                None => "the hub gave no reason",
            };
            let stopped = match receipt["sessionId"].as_str() {
                Some(sid) => self.signal(sid, "SIGTERM").await.is_ok(),
                None => false,
            };
            return Err(if stopped {
                Stopped(why.to_string()).into()
            } else {
                anyhow!(
                    "no worktree could be made ({why}), and the agent could not be stopped: \
                     it may be running in the project's own folder"
                )
            });
        }
        let failed = &got["setup"]["failed"];
        Ok(Some(Worktree {
            branch: got["branch"].as_str().unwrap_or("its own").to_string(),
            setup_failed: failed.is_object().then(|| setup_failure(failed)),
        }))
    }

    /// Write raw keystroke bytes into a session's PTY. On the bus they go as
    /// base64 (sessions.terminalInput); claudemon-direct uses the byte endpoint.
    pub async fn terminal_input(&self, sid: &str, bytes: &[u8]) -> Result<()> {
        match &self.bus {
            Some(b) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                b.call(
                    methods::SESSIONS_TERMINAL_INPUT,
                    json!({ "sessionId": sid, "bytesB64": b64 }),
                )
                .await
                .map(|_| ())
            }
            None => self.claudemon.input_bytes(sid, bytes).await,
        }
    }

    /// Resize a session's PTY to the pane grid.
    pub async fn resize(&self, sid: &str, cols: u16, rows: u16) -> Result<()> {
        match &self.bus {
            Some(b) => b
                .call(
                    methods::SESSIONS_TERMINAL_RESIZE,
                    json!({ "sessionId": sid, "cols": cols, "rows": rows }),
                )
                .await
                .map(|_| ()),
            None => self.claudemon.resize(sid, cols, rows).await,
        }
    }

    /// Name a session. The hub keeps the name, so every client shows it;
    /// without one there is nowhere to keep it.
    pub async fn rename(&self, sid: &str, name: &str) -> Result<()> {
        let bus = self
            .bus
            .as_ref()
            .ok_or_else(|| anyhow!("no hub to keep the name"))?;
        check_ok(
            bus.call(
                &self.method(methods::SESSIONS_RENAME),
                json!({ "sessionId": sid, "name": name }),
            )
            .await?,
        )
        .map(drop)
    }

    /// Live model/effort switch. On the bus this is `sessions.setModel`, qualified
    /// for remote sessions; REST otherwise. The canonical pair is derived by the
    /// same Rust contract as spawn while the marker stays in `model` only.
    pub async fn set_model(
        &self,
        sid: &str,
        provider: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<crate::claudemon::ModelSwitchOutcome> {
        match &self.bus {
            Some(b) => {
                let mut params = json!({ "sessionId": sid });
                if let Some(m) = model {
                    let mut wire = json!({});
                    crate::claudemon::add_model_wire_fields(&mut wire, provider, m);
                    params["model"] = wire["model"].clone();
                    params["modelIdentity"] = wire["model_identity"].clone();
                    if let Some(window) = wire.get("context_window") {
                        params["contextWindow"] = window.clone();
                    }
                }
                if let Some(e) = effort {
                    params["effort"] = json!(e);
                }
                let value = check_ok(
                    b.call(&self.method(methods::SESSIONS_SET_MODEL), params)
                        .await?,
                )?;
                Ok(crate::claudemon::ModelSwitchOutcome::from_wire(&value))
            }
            None if self.hub.is_some() => Err(anyhow!("remote session but no hub bus connection")),
            None => self.claudemon.set_model(sid, provider, model, effort).await,
        }
    }

    /// Live permission-mode switch; returns the mode the daemon settled on. Bus
    /// path is `sessions.setPermissionMode`, REST otherwise.
    pub async fn set_permission_mode(&self, sid: &str, mode: &str) -> Result<String> {
        match &self.bus {
            Some(b) => {
                let v = check_ok(
                    b.call(
                        methods::SESSIONS_SET_PERMISSION_MODE,
                        json!({ "sessionId": sid, "mode": mode }),
                    )
                    .await?,
                )?;
                Ok(v.get("mode")
                    .and_then(|m| m.as_str())
                    .unwrap_or(mode)
                    .to_string())
            }
            None => self.claudemon.set_permission_mode(sid, mode).await,
        }
    }

    /// Build a cross-provider handoff brief. Bus path is `launch.handoffBrief`,
    /// REST otherwise. Returns the markdown + persisted path.
    pub async fn handoff(&self, sid: &str) -> Result<crate::claudemon::HandoffBrief> {
        match &self.bus {
            Some(b) => {
                let v = check_ok(
                    b.call(
                        &self.method(methods::LAUNCH_HANDOFF_BRIEF),
                        json!({ "sessionId": sid }),
                    )
                    .await?,
                )?;
                Ok(crate::claudemon::HandoffBrief {
                    markdown: v
                        .get("markdown")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .to_string(),
                    path: v.get("path").and_then(|p| p.as_str()).map(String::from),
                })
            }
            None => self.claudemon.handoff(sid).await,
        }
    }

    /// Spawn a managed (Codex/OpenCode/Pi) session and return its id. On the bus
    /// this rides `launch.spawn` with a `provider` param (which routes to the
    /// managed spawn path); note the bus path forces approvals *on* — a remote
    /// caller can't auto-bypass, so `yolo` is honoured only over REST.
    pub async fn spawn_managed(
        &self,
        provider: &str,
        cwd: &str,
        model: Option<&str>,
        effort: Option<&str>,
        yolo: bool,
    ) -> Result<SessionId> {
        self.spawn_managed_as(provider, cwd, model, effort, yolo, None, None, None)
            .await
            .map(|launch| launch.session_id)
    }

    /// [`Self::spawn_managed`], optionally under an id the caller already
    /// shows (see [`Self::spawn_as`]) and with the agent's first message.
    ///
    /// Over the bus the message rides the launch itself, so the hub queues it
    /// with the spawn instead of the caller making a second call once the
    /// first returns. It is sent separately only when the hub's receipt has
    /// no `messageQueued` at all (a hub that predates the key), and on the
    /// direct path, whose spawn takes none. A receipt that names the key with
    /// anything but `true` means the hub already tried and could not confirm
    /// delivery: sending again could deliver it twice, so the reason comes
    /// back in [`Launched::message_error`] instead. A message that cannot
    /// be delivered does not fail the spawn.
    ///
    /// `access` names what the agent may do (another provider than Codex is
    /// only ever given `ask`); without it the launch's own defaults decide.
    ///
    /// `provider` is `acp:<id>` for a custom agent of the hub's settings. The
    /// agent starts on the driver's own hub, a peer included.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_managed_as(
        &self,
        provider: &str,
        cwd: &str,
        model: Option<&str>,
        effort: Option<&str>,
        yolo: bool,
        access: Option<CodexAccess>,
        proposed: Option<&str>,
        message: Option<&str>,
    ) -> Result<Launched> {
        let message = message.filter(|text| !text.trim().is_empty());
        match &self.bus {
            Some(b) => {
                let mut params = json!({ "provider": provider, "cwd": cwd });
                if let Some(agent) = provider.strip_prefix("acp:") {
                    params["provider"] = json!("acp");
                    params["acpAgent"] = json!(agent);
                }
                if let Some(text) = message {
                    params["message"] = json!(text);
                }
                if let Some(m) = model {
                    add_model(&mut params, provider, m);
                }
                if let Some(e) = effort {
                    params["effort"] = json!(e);
                }
                if let Some(level) = access {
                    params["permissionMode"] = json!(match (provider, level) {
                        ("claude", CodexAccess::Ask) => "default",
                        _ => level.as_str(),
                    });
                    params["skipPermissions"] = json!(level == CodexAccess::Full);
                }
                self.ask_worktree(&mut params);
                let res = call_proposing(b, &self.method(methods::LAUNCH_SPAWN), params, proposed)
                    .await
                    .and_then(check_ok)
                    .map_err(|err| self.explain(err))?;
                let worktree = self.got_worktree(&res).await?;
                let receipt = first_message_receipt(&res);
                let session_id = launched_id(res)?;
                let message_error = match (message, receipt) {
                    (None, _) | (Some(_), FirstMessage::Queued) => None,
                    (Some(_), FirstMessage::Unconfirmed(reason)) => Some(reason),
                    // Only a hub that never said either way is sent it here.
                    (Some(text), FirstMessage::NotReported) => self
                        .message(session_id.as_str(), text)
                        .await
                        .err()
                        .map(|e| e.to_string()),
                };
                Ok(Launched {
                    session_id,
                    message_error,
                    worktree,
                })
            }
            None => {
                let session_id = self
                    .claudemon
                    .spawn_managed(
                        provider,
                        cwd,
                        model,
                        effort,
                        yolo,
                        access,
                        proposed.unwrap_or(""),
                    )
                    .await?;
                let mut message_error = None;
                if let Some(text) = message {
                    // Managed adapters boot asynchronously; the message
                    // pipeline queues until the agent is ready.
                    message_error = self
                        .claudemon
                        .message(session_id.as_str(), text)
                        .await
                        .err()
                        .map(|e| e.to_string());
                }
                Ok(Launched {
                    session_id,
                    message_error,
                    worktree: None,
                })
            }
        }
    }
}

/// A launch's model, in the hub's spelling.
fn add_model(params: &mut Value, provider: &str, model: &str) {
    crate::claudemon::add_model_wire_fields(params, provider, model);
    if let Some(fields) = params.as_object_mut() {
        if let Some(identity) = fields.remove("model_identity") {
            fields.insert("modelIdentity".into(), identity);
        }
        if let Some(window) = fields.remove("context_window") {
            fields.insert("contextWindow".into(), window);
        }
    }
}

/// A launch that was accepted.
#[derive(Debug, Clone, PartialEq)]
pub struct Launched {
    pub session_id: SessionId,
    /// Set when a first message was asked for and is not known to have been
    /// delivered: the hub's reason, or the error of the send made here. The
    /// caller must not send it again on its own; it hands the text back to
    /// the user instead.
    pub message_error: Option<String>,
    /// The worktree it was given.
    pub worktree: Option<Worktree>,
}

const NO_COMMIT: &str =
    "the branch checked out here has no commit yet, and a worktree starts from one: \
     make a first commit, or launch without a worktree";

/// Whether `error` is git refusing `worktree add` because `HEAD` names no
/// commit yet: from 2.42 on by way of an option it infers, before that by
/// the name (capitalized until 2.35).
fn says_no_commit(error: &str) -> bool {
    let error = error.to_lowercase();
    [
        "'--orphan' and '--no-checkout'",
        "invalid reference: head",
        "not a valid object name: 'head'",
    ]
    .iter()
    .any(|said| error.contains(said))
}

/// The setup command that failed, its exit code and what it printed. The hub says "command
/// failed" of one that printed nothing.
pub fn setup_failure(failed: &Value) -> String {
    let error = failed["error"].as_str().unwrap_or("command failed").trim();
    match failed["command"].as_str().map(str::trim) {
        Some(command) if !command.is_empty() => {
            // Short enough for the reason to begin before 80 columns end.
            let command = crate::types::truncate(command, 12);
            // Older hubs leave it out, and a command that timed out has none.
            let command = match failed["exitCode"].as_i64() {
                Some(code) => format!("`{command}` exit {code}"),
                None => format!("`{command}`"),
            };
            match error {
                "command failed" => command,
                _ => format!("{command}: {error}"),
            }
        }
        _ => error.to_string(),
    }
}

/// The git worktree a launch was given.
#[derive(Debug, Clone, PartialEq)]
pub struct Worktree {
    pub branch: String,
    /// Why the project's setup commands did not all run in it.
    pub setup_failed: Option<String>,
}

/// The hub started the agent without the worktree that was asked for, and
/// this client stopped it.
#[derive(Debug)]
pub struct Stopped(String);

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no worktree could be made ({}), so the agent was stopped",
            self.0
        )
    }
}

impl std::error::Error for Stopped {}

impl Launched {
    /// `said`, and the worktree if it was given one. What went wrong in it
    /// comes first and stays longer: the end of a line is what gets cut.
    pub fn told(&self, said: String) -> crate::app::AppMsg {
        use crate::app::AppMsg;
        match &self.worktree {
            None => AppMsg::Toast(said),
            Some(Worktree {
                branch,
                setup_failed: None,
            }) => AppMsg::Toast(format!("{said} on branch {branch}")),
            Some(Worktree {
                branch,
                setup_failed: Some(error),
            }) => AppMsg::Notice(format!("Setup failed: {error} · {said} on branch {branch}")),
        }
    }
}

/// What a `launch.spawn` receipt says about the first message.
#[derive(Debug, PartialEq)]
enum FirstMessage {
    /// `messageQueued: true`.
    Queued,
    /// `messageQueued` present with any other value: the hub tried, and
    /// delivery is unconfirmed. Carries its `messageError` (or a stand-in).
    Unconfirmed(String),
    /// No `messageQueued` key at all: a hub that predates it.
    NotReported,
}

fn first_message_receipt(receipt: &Value) -> FirstMessage {
    match receipt.get("messageQueued") {
        None => FirstMessage::NotReported,
        Some(Value::Bool(true)) => FirstMessage::Queued,
        Some(_) => FirstMessage::Unconfirmed(
            receipt
                .get("messageError")
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
                .unwrap_or("the hub could not confirm the first message was delivered")
                .to_string(),
        ),
    }
}

/// How long a launch may go unanswered before the caller gives up on it and
/// takes its Starting row back: the bound the native client puts on
/// `launch.spawn`. [`BusClient::call`] itself has no deadline.
pub const LAUNCH_DEADLINE: Duration = Duration::from_secs(360);

/// `launch.spawn`, proposing `sessionId` when the caller has one. A refusal
/// that is about the proposal (the hub names the key, or says the id is in
/// use) is retried once without it, so the hub mints the id; any other error
/// stands. A hub that predates the key ignores it and answers with its own id.
async fn call_proposing(
    bus: &BusClient,
    method: &str,
    mut params: Value,
    proposed: Option<&str>,
) -> Result<Value> {
    let Some(id) = proposed else {
        return bus.call(method, params).await;
    };
    let plain = params.clone();
    params["sessionId"] = json!(id);
    let refused = |text: &str| text.contains("sessionId") || text.contains("already in use");
    match bus.call(method, params).await {
        Err(err) if refused(&err.to_string()) => bus.call(method, plain).await,
        Ok(reply)
            if reply.get("ok").and_then(Value::as_bool) == Some(false)
                && reply
                    .get("error")
                    .and_then(Value::as_str)
                    .is_some_and(refused) =>
        {
            bus.call(method, plain).await
        }
        other => other,
    }
}

/// Fold a bus `call` result into a `Result`: a capability that returns
/// `{ ok:false, error }` (rather than raising a protocol error) becomes an `Err`
/// carrying the message, so a provider capability cliff reads the same over the
/// bus as over REST.
fn check_ok(v: Value) -> Result<Value> {
    if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
        let err = v
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("capability failed");
        return Err(anyhow!("{err}"));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn the_bus_token_is_a_bearer_header_never_a_url_parameter() {
        let request = dial_request("ws://127.0.0.1:7895/bus", &Some("secret".into())).unwrap();
        assert_eq!(request.uri().to_string(), "ws://127.0.0.1:7895/bus");
        assert_eq!(request.headers()["authorization"], "Bearer secret");
        let anonymous = dial_request("ws://127.0.0.1:7895/bus", &None).unwrap();
        assert!(anonymous.headers().get("authorization").is_none());
        // A token that is not a valid header value is an error, not a URL.
        assert!(dial_request("ws://127.0.0.1:7895/bus", &Some("a\nb".into())).is_err());
    }

    // A minimal fake hub: answers a `call` with a result, and replies to a
    // `subscribe` by pushing one event on the subscribed topic.
    async fn fake_hub(listener: TcpListener) {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();
        let _ = write
            .send(Message::Text(
                json!({ "op": "hello", "hubProtocol": workspacer_kernel::HUB_PROTOCOL })
                    .to_string(),
            ))
            .await;
        while let Some(Ok(msg)) = read.next().await {
            if let Message::Text(txt) = msg {
                let v: Value = serde_json::from_str(&txt).unwrap();
                match v.get("op").and_then(|o| o.as_str()) {
                    Some("call") => {
                        let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("");
                        let reply = json!({ "op": "result", "id": id, "result": { "ok": true, "echo": v.get("params") } });
                        let _ = write.send(Message::Text(reply.to_string())).await;
                    }
                    Some("subscribe") => {
                        let ev = json!({ "op": "event", "event": { "type": "sessions.snapshot", "data": { "session_id": "s1" } } });
                        let _ = write.send(Message::Text(ev.to_string())).await;
                    }
                    _ => {}
                }
            }
        }
    }

    #[tokio::test]
    async fn call_and_event_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(fake_hub(listener));

        let (client, mut events) = BusClient::connect(format!("ws://{addr}/bus"), None);

        let res = client
            .call("sessions.snapshots", json!({ "x": 1 }))
            .await
            .expect("call should succeed");
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["echo"]["x"], json!(1));

        client
            .subscribe(vec!["sessions.snapshot".to_string()])
            .unwrap();
        // The synthetic connect notification always precedes real events.
        let ev = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .expect("event within 3s")
            .expect("event channel open");
        assert_eq!(ev.topic, TOPIC_BUS_CONNECTED);
        // …followed by the hub's greeting, republished so the app can read the
        // tier it authenticated as before offering anything that spends money.
        let ev = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .expect("event within 3s")
            .expect("event channel open");
        assert_eq!(ev.topic, TOPIC_BUS_HELLO);
        let ev = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .expect("event within 3s")
            .expect("event channel open");
        assert_eq!(ev.topic, "sessions.snapshot");
        assert_eq!(ev.data["session_id"], json!("s1"));
        assert_eq!(ev.hub, None, "no envelope stamp means local");
    }

    /// The greeting names the tier this token holds, and the app gates the
    /// remote-node wake on it (`nodes.wake` is host-authority only). A hello
    /// frame that arrived and was dropped would leave a scoped client offering
    /// a control the hub refuses — so the scope must survive the republish
    /// verbatim.
    #[tokio::test]
    async fn the_hello_greeting_is_republished_with_its_tier() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, _read) = ws.split();
            let _ = write
                .send(Message::Text(
                    json!({ "op": "hello", "scope": "triage", "methods": ["sessions.snapshots"], "hubProtocol": workspacer_kernel::HUB_PROTOCOL })
                        .to_string(),
                ))
                .await;
            // Hold the socket open so the client doesn't reconnect mid-assert.
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let (_client, mut events) = BusClient::connect(format!("ws://{addr}/bus"), None);
        assert_eq!(next_event(&mut events).await.topic, TOPIC_BUS_CONNECTED);
        let ev = next_event(&mut events).await;
        assert_eq!(ev.topic, TOPIC_BUS_HELLO);
        assert_eq!(ev.data["scope"], json!("triage"));
        assert_eq!(ev.hub, None, "the greeting is never a peer's");
    }

    /// A hub of another hub protocol (absent: a build from before the
    /// number) gets no call: each is refused with the mismatch, which the
    /// republished greeting also carries for the app to show.
    #[tokio::test]
    async fn a_hub_of_another_protocol_gets_no_calls() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, mut seen) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, mut read) = ws.split();
            let _ = write
                .send(Message::Text(
                    json!({ "op": "hello", "scope": "operator" }).to_string(),
                ))
                .await;
            while let Some(Ok(Message::Text(txt))) = read.next().await {
                let _ = seen_tx.send(serde_json::from_str(&txt).unwrap());
            }
        });
        let (client, mut events) = BusClient::connect(format!("ws://{addr}/bus"), None);
        assert_eq!(next_event(&mut events).await.topic, TOPIC_BUS_CONNECTED);
        let hello = next_event(&mut events).await;
        assert_eq!(hello.topic, TOPIC_BUS_HELLO);
        let mismatch = hello_protocol_mismatch(&hello.data).expect("protocol 1 is another");
        assert!(
            mismatch.contains("older Workspacer (hub protocol 1"),
            "{mismatch}"
        );
        let error = client
            .call("sessions.snapshots", Value::Null)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("older Workspacer"), "{error}");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), seen.recv())
                .await
                .is_err(),
            "no call reached the hub"
        );
        assert_eq!(
            hello_protocol_mismatch(&json!({"hubProtocol": workspacer_kernel::HUB_PROTOCOL})),
            None
        );
    }

    // A fake hub that answers every call with `result` and records (method,
    // params) for the test to inspect.
    fn recording_hub(
        listener: TcpListener,
        result: Value,
    ) -> mpsc::UnboundedReceiver<(String, Value)> {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, mut read) = ws.split();
            while let Some(Ok(Message::Text(txt))) = read.next().await {
                let v: Value = serde_json::from_str(&txt).unwrap();
                if v.get("op").and_then(|o| o.as_str()) == Some("call") {
                    let id = v
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let reply = json!({ "op": "result", "id": id, "result": result.clone() });
                    let _ = write.send(Message::Text(reply.to_string())).await;
                    let method = v
                        .get("method")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .to_string();
                    let _ = tx.send((method, v.get("params").cloned().unwrap_or(Value::Null)));
                }
            }
        });
        rx
    }

    fn bus_driver(addr: std::net::SocketAddr) -> Driver {
        let (client, _events) = BusClient::connect(format!("ws://{addr}/bus"), None);
        Driver {
            transport: crate::config::Transport::default(),
            claudemon: crate::claudemon::Claudemon::new("http://unused".into()),
            bus: Some(client),
            hub: None,
            worktree: false,
        }
    }

    /// A driver whose session lives on peer hub `work`.
    fn remote_driver(addr: std::net::SocketAddr) -> Driver {
        let mut drv = bus_driver(addr);
        drv.hub = Some("work".into());
        drv
    }

    #[tokio::test]
    async fn driver_routes_message_to_capability() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({}));

        bus_driver(addr)
            .message("s1", "hello")
            .await
            .expect("message ok");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "sessions.sendMessage");
        assert_eq!(params["sessionId"], json!("s1"));
        assert_eq!(params["text"], json!("hello"));
    }

    #[tokio::test]
    async fn driver_routes_approval_and_answers_to_capabilities() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "ok": true }));
        let driver = bus_driver(addr);

        driver
            .approve("s1", "yes", Some("reviewed".into()), Some("card-1".into()))
            .await
            .expect("approve ok");
        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "sessions.approve");
        assert_eq!(params["sessionId"], json!("s1"));
        assert_eq!(params["decision"], json!("yes"));
        assert_eq!(params["reason"], json!("reviewed"));
        assert_eq!(params["requestId"], json!("card-1"));

        driver.answer_option("s1", 2).await.expect("answer ok");
        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "sessions.answer");
        assert_eq!(params["sessionId"], json!("s1"));
        assert_eq!(params["option"], json!(2));

        driver
            .answer_all("s1", vec!["2".into(), "free text".into()])
            .await
            .expect("multi-answer ok");
        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "sessions.answer");
        assert_eq!(params["sessionId"], json!("s1"));
        assert_eq!(params["answers"], json!(["2", "free text"]));
    }

    #[tokio::test]
    async fn driver_spawn_sends_profile_id_and_returns_session() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "sessionId": "spawned-1" }));

        let profile = crate::profiles::Profile {
            id: "work".into(),
            name: "Work".into(),
            config_dir: String::new(),
            extra_args: vec!["--model".into(), "opus[1m]".into()],
            is_default: false,
        };
        let sid = bus_driver(addr)
            .spawn("/tmp/proj".into(), &profile, None)
            .await
            .expect("spawn ok");
        assert_eq!(sid, "spawned-1");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "launch.spawn");
        assert_eq!(params["cwd"], json!("/tmp/proj"));
        assert_eq!(params["profileId"], json!("work"));
        assert_eq!(params["model"], json!("opus[1m]"));
        assert_eq!(params["modelIdentity"], json!("opus"));
        assert_eq!(params["contextWindow"], json!(1_000_000_u64));
    }

    #[tokio::test]
    async fn held_messages_are_sent_by_the_hub_that_holds_them() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "ok": true }));
        bus_driver(addr).send_held("s1").await.expect("send ok");
        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "sessions.queueResume");
        assert_eq!(params["sessionId"], json!("s1"));
    }

    #[tokio::test]
    async fn driver_routes_set_model_to_capability() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "ok": true, "model": "gpt-5" }));

        bus_driver(addr)
            .set_model("s1", "codex", Some("gpt-5"), Some("high"))
            .await
            .expect("set_model ok");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "sessions.setModel");
        assert_eq!(params["sessionId"], json!("s1"));
        assert_eq!(params["model"], json!("gpt-5"));
        assert_eq!(params["modelIdentity"], json!("gpt-5"));
        assert_eq!(params["effort"], json!("high"));
    }

    #[tokio::test]
    async fn remote_claude_model_switch_is_qualified_and_pair_aware() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(
            listener,
            json!({
                "ok": true,
                "queued": true,
                "disposition": "queued",
                "model": "opus[1m]",
                "requestedSelection": {"model": "opus", "contextWindow": 1_000_000_u64},
            }),
        );
        let mut driver = bus_driver(addr);
        driver.hub = Some("work".into());

        let outcome = driver
            .set_model("s1", "claude", Some("opus[1m]"), None)
            .await
            .expect("remote set_model ok");
        assert!(outcome.queued);
        assert_eq!(outcome.disposition, "queued");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "hub:work/sessions.setModel");
        assert_eq!(params["model"], json!("opus[1m]"));
        assert_eq!(params["modelIdentity"], json!("opus"));
        assert_eq!(params["contextWindow"], json!(1_000_000_u64));
    }

    #[tokio::test]
    async fn driver_set_model_surfaces_capability_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _rx = recording_hub(listener, json!({ "ok": false, "error": "no model switch" }));

        let err = bus_driver(addr)
            .set_model("s1", "codex", Some("x"), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no model switch"), "got {err}");
    }

    /// What a Codex session at `workspace` hands on: the level to Codex, and
    /// asking to another agent, whose profile would skip the prompts.
    #[tokio::test]
    async fn a_launch_names_its_access() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "sessionId": "n1" }));
        let driver = bus_driver(addr);

        let access = Some(CodexAccess::Workspace);
        driver
            .spawn_managed_as("codex", "/w", None, None, false, access, None, None)
            .await
            .expect("spawned");
        let (method, params) = rx.recv().await.expect("a call");
        assert_eq!(method, "launch.spawn");
        assert_eq!(params["permissionMode"], json!("workspace"));
        assert_eq!(params["skipPermissions"], json!(false));

        let profile = crate::profiles::Profile {
            extra_args: vec![
                "--dangerously-skip-permissions".into(),
                "--model=opus".into(),
            ],
            ..crate::profiles::Profile::default_profile()
        };
        driver
            .spawn_asking("/w".into(), &profile)
            .await
            .expect("spawned");
        let (_, params) = rx.recv().await.expect("a call");
        assert_eq!(params["permissionMode"], json!("default"));
        assert_eq!(params["skipPermissions"], json!(false));
        assert_eq!(params["model"], json!("opus"));
        assert!(params.get("profileId").is_none(), "{params}");
    }

    #[tokio::test]
    async fn driver_set_permission_mode_returns_mode() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "ok": true, "mode": "plan" }));

        let mode = bus_driver(addr)
            .set_permission_mode("s1", "plan")
            .await
            .expect("permission mode ok");
        assert_eq!(mode, "plan");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "sessions.setPermissionMode");
        assert_eq!(params["sessionId"], json!("s1"));
        assert_eq!(params["mode"], json!("plan"));
    }

    /// The bus spawn used to send no transport, so the hub filled it in from the
    /// desktop's `claude.transport`: the same TUI got a stream session when the
    /// desktop owned the hub and a PTY one when it didn't. Stating it makes the
    /// TUI's spawns independent of who else is running.
    #[tokio::test]
    async fn driver_bus_spawn_states_its_transport() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "sessionId": "s-1" }));

        let profile = crate::profiles::Profile::default_profile();
        let sid = bus_driver(addr)
            .spawn("/w".into(), &profile, None)
            .await
            .expect("spawn ok");
        assert_eq!(sid, "s-1");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "launch.spawn");
        assert_eq!(params["transport"], json!("stream"));
        assert_eq!(params["cwd"], json!("/w"));
    }

    /// A fake hub that answers each call with the next reply in `replies`
    /// (the last one repeats), as a result frame or, for a string or what
    /// has a `code`, an error.
    fn scripted_hub(
        listener: TcpListener,
        replies: Vec<Value>,
    ) -> mpsc::UnboundedReceiver<(String, Value)> {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, mut read) = ws.split();
            let mut at = 0;
            while let Some(Ok(Message::Text(txt))) = read.next().await {
                let v: Value = serde_json::from_str(&txt).unwrap();
                if v.get("op").and_then(|o| o.as_str()) != Some("call") {
                    continue;
                }
                let id = v["id"].as_str().unwrap_or("").to_string();
                let answer = replies[at.min(replies.len() - 1)].clone();
                at += 1;
                let reply = match answer.as_str() {
                    Some(error) => json!({ "op": "error", "id": id, "error": error }),
                    None if answer["code"].is_string() => {
                        json!({ "op": "error", "id": id, "error": answer["error"], "code": answer["code"] })
                    }
                    None => json!({ "op": "result", "id": id, "result": answer }),
                };
                let _ = write.send(Message::Text(reply.to_string())).await;
                let method = v["method"].as_str().unwrap_or("").to_string();
                let _ = tx.send((method, v.get("params").cloned().unwrap_or(Value::Null)));
            }
        });
        rx
    }

    #[tokio::test]
    async fn a_message_to_an_ended_session_resumes_it_and_no_other_refusal_does() {
        let row = json!({"session_id": "old", "mode": "stopped", "provider": "pi", "cwd": "/w"});
        let profile = crate::profiles::Profile::default_profile();
        let ended = json!({"error": "no", "code": "ended"});
        let words = json!("session 'old' has ended and cannot accept messages");
        for (said, resumes) in [
            (ended, true),
            (words, true),
            (json!("no such thing"), false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut calls = scripted_hub(listener, vec![said, json!({ "sessionId": "old" })]);
            let agent = serde_json::from_value(row.clone()).unwrap();
            let driver = bus_driver(addr);
            let sent = driver.message_stopped(agent, &profile, "go on").await;
            assert_eq!(sent.is_ok(), resumes);
            let mut called = Vec::new();
            while let Ok((method, params)) = calls.try_recv() {
                called.push(method);
                let resume = params["resumeSessionId"].as_str();
                assert!(
                    params["text"] == "go on" || resume == Some("old"),
                    "{params}"
                );
            }
            let all = [
                "sessions.sendMessage",
                "launch.spawn",
                "sessions.sendMessage",
            ];
            assert_eq!(called, all[..if resumes { 3 } else { 1 }]);
        }
    }

    #[tokio::test]
    async fn a_fresh_bus_spawn_proposes_its_id_and_a_resume_does_not() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = scripted_hub(listener, vec![json!({ "sessionId": "mine" })]);
        let driver = bus_driver(addr);
        let profile = crate::profiles::Profile::default_profile();

        let sid = driver
            .spawn_as("/w".into(), &profile, None, Some("mine".into()))
            .await
            .expect("spawn ok");
        assert_eq!(sid.session_id, "mine");
        let (_, params) = next_call(&mut rx).await;
        assert_eq!(params["sessionId"], json!("mine"));

        let old = json!({"session_id": "old", "mode": "stopped", "provider": "pi"});
        let old = serde_json::from_value(old).unwrap();
        driver
            .spawn_as("/w".into(), &profile, Some(old), Some("mine".into()))
            .await
            .expect("resume ok");
        let (_, params) = next_call(&mut rx).await;
        assert_eq!(params["resumeSessionId"], json!("old"));
        assert_eq!(params["provider"], json!("pi"), "it stays what it was");
        assert!(
            params.get("profileId").is_none(),
            "a Claude profile is none of its business"
        );
        assert!(
            params.get("sessionId").is_none(),
            "a resume proposes nothing"
        );
    }

    #[tokio::test]
    async fn a_refused_proposal_is_asked_again_without_one() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = scripted_hub(
            listener,
            vec![
                json!("sessionId is not accepted for this launch"),
                json!({ "sessionId": "hub-minted" }),
            ],
        );
        let profile = crate::profiles::Profile::default_profile();
        let sid = bus_driver(addr)
            .spawn_as("/w".into(), &profile, None, Some("mine".into()))
            .await
            .expect("the retry succeeds");
        assert_eq!(
            sid.session_id, "hub-minted",
            "the caller goes by the id returned"
        );
        let (_, first) = next_call(&mut rx).await;
        let (_, second) = next_call(&mut rx).await;
        assert_eq!(first["sessionId"], json!("mine"));
        assert!(second.get("sessionId").is_none());
        assert_eq!(second["cwd"], json!("/w"));
    }

    #[tokio::test]
    async fn an_unrelated_refusal_is_not_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = scripted_hub(
            listener,
            vec![json!("cwd does not exist"), json!({ "sessionId": "x" })],
        );
        let profile = crate::profiles::Profile::default_profile();
        let err = bus_driver(addr)
            .spawn_as("/w".into(), &profile, None, Some("mine".into()))
            .await
            .expect_err("the refusal stands");
        assert!(err.to_string().contains("cwd does not exist"));
        next_call(&mut rx).await;
        assert!(
            !matches!(
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await,
                Ok(Some(_))
            ),
            "no second launch"
        );
        assert!(
            !err.is::<OutcomeUnknown>(),
            "the hub said no: a refusal, not an unknown outcome"
        );
    }

    /// A launch whose request went out and whose connection then dropped
    /// may have gone through: its outcome is unknown, not refused.
    #[tokio::test]
    async fn a_launch_cut_off_by_a_disconnect_has_an_unknown_outcome() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (_write, mut read) = ws.split();
            // Read the launch request, then drop the connection unanswered.
            while let Some(Ok(msg)) = read.next().await {
                if matches!(msg, Message::Text(ref txt) if txt.contains("\"call\"")) {
                    return;
                }
            }
        });
        let err = bus_driver(addr)
            .spawn_managed_as(
                "codex",
                "/w",
                None,
                None,
                false,
                None,
                Some("mine"),
                Some("hi"),
            )
            .await
            .expect_err("no answer came");
        assert!(err.is::<OutcomeUnknown>(), "{err}");
    }

    /// A call written before the hub's greeting showed it speaks another
    /// protocol went out: its outcome is unknown, not a refusal.
    #[tokio::test]
    async fn a_call_written_before_a_mismatched_greeting_has_an_unknown_outcome() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, mut read) = ws.split();
            // Greet only once the call is in, then stay up, unanswering.
            while let Some(Ok(msg)) = read.next().await {
                if matches!(msg, Message::Text(ref txt) if txt.contains("\"call\"")) {
                    let hello = json!({ "op": "hello", "hubProtocol": 1 });
                    let _ = write.send(Message::Text(hello.to_string())).await;
                }
            }
        });
        let (client, _events) = BusClient::connect(format!("ws://{addr}/bus"), None);
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            client.call("launch.spawn", json!({})),
        )
        .await
        .expect("answered by the drain")
        .expect_err("the hub speaks another protocol");
        assert!(err.is::<OutcomeUnknown>(), "{err}");
    }

    #[test]
    fn a_failed_setup_names_its_command() {
        for (failed, said) in [
            (
                json!({"command": "exit 3", "error": "command failed"}),
                "`exit 3`",
            ),
            (
                json!({"command": "npm ci", "error": "no lockfile\n"}),
                "`npm ci`: no lockfile",
            ),
            (
                json!({"command": "npm ci --ignore-scripts", "error": "no lockfile"}),
                "`npm ci --ig…`: no lockfile",
            ),
            (
                json!({"command": "npm ci", "error": "command failed", "exitCode": 3}),
                "`npm ci` exit 3",
            ),
            (
                json!({"command": "npm ci", "error": "no lockfile", "exitCode": 1}),
                "`npm ci` exit 1: no lockfile",
            ),
            (json!({"error": "no lockfile"}), "no lockfile"),
            (json!({}), "command failed"),
        ] {
            assert_eq!(setup_failure(&failed), said);
        }
    }

    #[test]
    fn a_repository_without_a_commit_is_said_in_words() {
        let mut drv = Driver {
            transport: crate::config::Transport::default(),
            claudemon: crate::claudemon::Claudemon::new("http://unused".into()),
            bus: None,
            hub: None,
            worktree: true,
        };
        let told = |drv: &Driver, error: &str| drv.explain(anyhow!("{error}")).to_string();
        for git in [
            "No possible source branch, inferring '--orphan'\nfatal: '--orphan' and '--no-checkout' cannot be used together",
            "fatal: options '--orphan' and '--no-checkout' cannot be used together",
            "fatal: invalid reference: HEAD",
            "fatal: not a valid object name: 'HEAD'",
            "Preparing worktree (new branch 'wks/x')\nfatal: Not a valid object name: 'HEAD'.",
        ] {
            assert_eq!(told(&drv, git), NO_COMMIT);
        }
        assert_eq!(told(&drv, "disk full"), "disk full");
        drv.worktree = false;
        assert_eq!(
            told(&drv, "fatal: invalid reference: HEAD"),
            "fatal: invalid reference: HEAD"
        );
    }

    #[tokio::test]
    async fn a_worktree_is_required_and_an_agent_started_without_one_is_stopped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let got = json!({ "allocated": true, "branch": "wks/fix" });
        let mut half = got.clone();
        half["setup"] = json!({ "failed": { "command": "npm ci", "error": "no lockfile" } });
        let missed = json!({ "allocated": false, "error": "not a repository" });
        let mut rx = scripted_hub(
            listener,
            vec![
                json!({ "sessionId": "a", "worktree": got }),
                json!({ "sessionId": "b", "messageQueued": true, "worktree": half }),
                json!({ "sessionId": "c", "worktree": missed }),
                json!({ "ok": true }),
            ],
        );
        let mut drv = bus_driver(addr);
        drv.worktree = true;
        let profile = crate::profiles::Profile::default_profile();
        let launch = drv
            .spawn_as("/w".into(), &profile, None, None)
            .await
            .unwrap();
        let said = |launch: &Launched| match launch.told("Spawned agent".into()) {
            crate::app::AppMsg::Toast(text) => ("toast", text),
            crate::app::AppMsg::Notice(text) => ("notice", text),
            _ => unreachable!(),
        };
        assert_eq!(
            said(&launch),
            ("toast", "Spawned agent on branch wks/fix".into())
        );
        let (_, params) = next_call(&mut rx).await;
        assert_eq!(params["worktree"], json!(true));
        assert_eq!(params["requireWorktree"], json!(true));

        let managed = || drv.spawn_managed_as("codex", "/w", None, None, false, None, None, None);
        assert_eq!(
            said(&managed().await.unwrap()),
            (
                "notice",
                "Setup failed: `npm ci`: no lockfile · Spawned agent on branch wks/fix".into()
            )
        );
        let (_, params) = next_call(&mut rx).await;
        assert_eq!(params["requireWorktree"], json!(true));

        // A hub from before `requireWorktree`.
        let err = managed().await.unwrap_err();
        assert!(err.is::<Stopped>());
        assert_eq!(
            err.to_string(),
            "no worktree could be made (not a repository), so the agent was stopped"
        );
        next_call(&mut rx).await;
        let (method, params) = next_call(&mut rx).await;
        assert_eq!(method, "sessions.signal");
        assert_eq!(params["sessionId"], json!("c"));
    }

    #[tokio::test]
    async fn a_managed_spawns_first_message_rides_the_launch() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = scripted_hub(
            listener,
            vec![json!({ "sessionId": "m-1", "messageQueued": true })],
        );
        let launch = bus_driver(addr)
            .spawn_managed_as(
                "codex",
                "/w",
                None,
                None,
                false,
                None,
                Some("m-1"),
                Some("go"),
            )
            .await
            .expect("spawn ok");
        assert_eq!(launch.session_id, "m-1");
        assert_eq!(launch.message_error, None);
        let (method, params) = next_call(&mut rx).await;
        assert_eq!(method, "launch.spawn");
        assert_eq!(params["message"], json!("go"));
        assert_eq!(params["sessionId"], json!("m-1"));
        assert!(
            !matches!(
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await,
                Ok(Some(_))
            ),
            "a queued message is not sent a second time"
        );
    }

    #[tokio::test]
    async fn a_first_message_the_hub_could_not_confirm_is_not_sent_again() {
        // `messageQueued: false` is the hub saying it already tried: sending
        // again could deliver the prompt twice, so the reason comes back.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = scripted_hub(
            listener,
            vec![json!({
                "sessionId": "m-3",
                "messageQueued": false,
                "messageError": "Initial message acknowledgement unavailable; do not retry automatically: gone",
            })],
        );
        let launch = bus_driver(addr)
            .spawn_managed_as("codex", "/w", None, None, false, None, None, Some("go"))
            .await
            .expect("the spawn itself succeeded");
        assert_eq!(launch.session_id, "m-3");
        assert!(launch
            .message_error
            .as_deref()
            .is_some_and(|e| e.contains("do not retry automatically")));
        next_call(&mut rx).await;
        assert!(
            !matches!(
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await,
                Ok(Some(_))
            ),
            "an unconfirmed first message is not sent a second time"
        );
    }

    #[test]
    fn a_receipt_names_the_first_message_only_by_the_key() {
        assert_eq!(
            first_message_receipt(&json!({ "sessionId": "s" })),
            FirstMessage::NotReported
        );
        assert_eq!(
            first_message_receipt(&json!({ "messageQueued": true })),
            FirstMessage::Queued
        );
        // Present but not true, even without a reason, is not a missing key.
        assert!(matches!(
            first_message_receipt(&json!({ "messageQueued": null })),
            FirstMessage::Unconfirmed(_)
        ));
    }

    #[tokio::test]
    async fn a_first_message_the_hub_did_not_queue_is_sent_after_the_launch() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = scripted_hub(listener, vec![json!({ "sessionId": "m-2" })]);
        bus_driver(addr)
            .spawn_managed_as("codex", "/w", None, None, false, None, None, Some("go"))
            .await
            .expect("spawn ok");
        next_call(&mut rx).await;
        let (method, params) = next_call(&mut rx).await;
        assert_eq!(method, "sessions.sendMessage");
        assert_eq!(
            (&params["sessionId"], &params["text"]),
            (&json!("m-2"), &json!("go"))
        );
    }

    #[tokio::test]
    async fn driver_bus_spawn_honours_a_pty_config() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "sessionId": "s-2" }));

        let mut driver = bus_driver(addr);
        driver.transport = crate::config::Transport::Pty;
        let profile = crate::profiles::Profile::default_profile();
        driver.spawn("/w".into(), &profile, None).await.expect("ok");

        let (_, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(params["transport"], json!("pty"));
    }

    #[tokio::test]
    async fn driver_handoff_routes_and_parses_brief() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(
            listener,
            json!({ "ok": true, "markdown": "# b", "path": "/h/x.md" }),
        );

        let brief = bus_driver(addr).handoff("s1").await.expect("handoff ok");
        assert_eq!(brief.path.as_deref(), Some("/h/x.md"));

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "launch.handoffBrief");
        assert_eq!(params["sessionId"], json!("s1"));
    }

    /// Brief and successor are asked of the machine the session is on.
    #[tokio::test]
    async fn a_peers_session_is_handed_off_on_the_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(
            listener,
            json!({ "ok": true, "path": "/h/x.md", "sessionId": "n", "messageQueued": true }),
        );
        let drv = remote_driver(addr);
        drv.handoff("s1").await.unwrap();
        for provider in ["claude", "acp:gem"] {
            drv.spawn_managed_as(
                provider,
                "/w",
                None,
                None,
                false,
                Some(CodexAccess::Ask),
                None,
                Some("go"),
            )
            .await
            .unwrap();
        }
        let (brief, _) = rx.recv().await.unwrap();
        assert_eq!(brief, "hub:work/launch.handoffBrief");
        let (method, claude) = rx.recv().await.unwrap();
        assert_eq!(method, "hub:work/launch.spawn");
        assert_eq!(claude["provider"], "claude");
        assert_eq!(claude["permissionMode"], "default");
        assert_eq!(claude["message"], "go");
        let (_, custom) = rx.recv().await.unwrap();
        assert_eq!(custom["provider"], "acp");
        assert_eq!(custom["acpAgent"], "gem");
    }

    #[tokio::test]
    async fn driver_spawn_managed_uses_agents_spawn_with_provider() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "sessionId": "m1" }));

        let sid = bus_driver(addr)
            .spawn_managed("codex", "/w", Some("gpt-5"), None, true)
            .await
            .expect("spawn_managed ok");
        assert_eq!(sid, "m1");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "launch.spawn");
        assert_eq!(params["provider"], json!("codex"));
        assert_eq!(params["cwd"], json!("/w"));
        assert_eq!(params["model"], json!("gpt-5"));
        assert_eq!(params["modelIdentity"], json!("gpt-5"));
        assert_eq!(params["model_identity"], Value::Null);
    }

    #[tokio::test]
    async fn driver_terminal_input_sends_base64_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({}));

        bus_driver(addr)
            .terminal_input("s1", &[1, 2, 3])
            .await
            .expect("input ok");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "sessions.terminalInput");
        assert_eq!(params["sessionId"], json!("s1"));
        assert_eq!(params["bytesB64"], json!("AQID")); // base64([1,2,3])
    }

    // ── federation ──────────────────────────────────────────────────────────

    /// A hub-stamped envelope (a peer's event republished by the local hub)
    /// surfaces its hub on the BusEvent; an empty stamp reads as local.
    #[tokio::test]
    async fn events_carry_the_envelope_hub_stamp() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, mut read) = ws.split();
            while let Some(Ok(Message::Text(txt))) = read.next().await {
                let v: Value = serde_json::from_str(&txt).unwrap();
                if v.get("op").and_then(|o| o.as_str()) == Some("subscribe") {
                    for hub in [json!("work"), json!(""), Value::Null] {
                        let ev = json!({ "op": "event", "event": {
                            "id": "e1", "type": "sessions.snapshot", "source": "hub",
                            "hub": hub, "data": { "sessionId": "r1" }
                        }});
                        let _ = write.send(Message::Text(ev.to_string())).await;
                    }
                }
            }
        });

        let (client, mut events) = BusClient::connect(format!("ws://{addr}/bus"), None);
        client.subscribe(vec!["sessions.*".to_string()]).unwrap();

        assert_eq!(next_event(&mut events).await.topic, TOPIC_BUS_CONNECTED);
        let stamped = next_event(&mut events).await;
        assert_eq!(stamped.hub.as_ref().map(|h| h.as_str()), Some("work"));
        assert_eq!(stamped.data["sessionId"], json!("r1"));
        // An empty or null stamp is not a hub — both are local.
        assert_eq!(next_event(&mut events).await.hub, None);
        assert_eq!(next_event(&mut events).await.hub, None);
    }

    async fn next_event(rx: &mut mpsc::UnboundedReceiver<BusEvent>) -> BusEvent {
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("event within 3s")
            .expect("event channel open")
    }

    async fn next_call(rx: &mut mpsc::UnboundedReceiver<(String, Value)>) -> (String, Value) {
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open")
    }

    #[tokio::test]
    async fn remote_driver_qualifies_message_approve_and_signal() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "ok": true }));
        let drv = remote_driver(addr);

        drv.message("r1", "hello").await.expect("message ok");
        drv.approve("r1", "yes", None, None)
            .await
            .expect("approve ok");
        drv.signal("r1", "SIGINT").await.expect("signal ok");

        let (method, params) = next_call(&mut rx).await;
        assert_eq!(method, "hub:work/sessions.sendMessage");
        assert_eq!(params["sessionId"], json!("r1"));
        assert_eq!(params["text"], json!("hello"));
        let (method, params) = next_call(&mut rx).await;
        assert_eq!(method, "hub:work/sessions.approve");
        assert_eq!(params["decision"], json!("yes"));
        let (method, params) = next_call(&mut rx).await;
        assert_eq!(method, "hub:work/sessions.signal");
        assert_eq!(params["signal"], json!("SIGINT"));
    }

    /// Across federation there is no `sessions.answer`: answer text (and a
    /// collected multi-answer set) rides the peer's message path instead.
    #[tokio::test]
    async fn remote_driver_answers_via_the_message_path() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut rx = recording_hub(listener, json!({ "ok": true }));
        let drv = remote_driver(addr);

        drv.answer_text("r1", "Option B").await.expect("answer ok");
        drv.answer_all("r1", vec!["Option A".into(), "free text".into()])
            .await
            .expect("multi-answer ok");

        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "hub:work/sessions.sendMessage");
        assert_eq!(params["text"], json!("Option B"));
        let (method, params) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("call within 3s")
            .expect("recorder open");
        assert_eq!(method, "hub:work/sessions.sendMessage");
        assert_eq!(params["text"], json!("Option A\nfree text"));

        // Pick-by-number has no meaning in a chat message; the caller must
        // resolve the label first (the App does), so the driver refuses.
        assert!(drv.answer_option("r1", 2).await.is_err());
    }

    async fn reconnecting_subscribe_hub(
        listener: TcpListener,
        tx: mpsc::UnboundedSender<Vec<String>>,
    ) {
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (_write, mut read) = ws.split();
            while let Some(Ok(Message::Text(txt))) = read.next().await {
                let v: Value = serde_json::from_str(&txt).unwrap();
                if v.get("op").and_then(|o| o.as_str()) == Some("subscribe") {
                    let topics = v
                        .get("topics")
                        .and_then(|t| t.as_array())
                        .unwrap()
                        .iter()
                        .map(|t| t.as_str().unwrap().to_string())
                        .collect::<Vec<_>>();
                    let _ = tx.send(topics);
                    break;
                }
            }
        }
    }

    #[tokio::test]
    async fn subscriptions_are_reasserted_after_reconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(reconnecting_subscribe_hub(listener, tx));

        let (client, _events) = BusClient::connect(format!("ws://{addr}/bus"), None);
        client
            .subscribe(vec!["sessions.snapshot".into(), "pty.bytes.s1".into()])
            .expect("subscribe ok");

        let first = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("first subscribe within 3s")
            .expect("recorder open");
        assert_eq!(first, vec!["sessions.snapshot", "pty.bytes.s1"]);

        let second = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("re-subscribe within 3s")
            .expect("recorder open");
        assert_eq!(second, vec!["sessions.snapshot", "pty.bytes.s1"]);
    }
}
