//! One socket owner, bounded queues, expiring calls, and no mutation replay.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

pub const CALL_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// A link that has said nothing for this long is pinged...
const PING_EVERY: Duration = Duration::from_secs(10);
/// ...and one still silent after this long is dead: redial.
const SILENT_FOR: Duration = Duration::from_secs(35);
/// How long a ping sent on resuming from sleep may go unanswered.
const RESUME_PROOF: Duration = Duration::from_secs(5);
/// The clock that notices a sleep ticks this often.
const PULSE: Duration = Duration::from_secs(2);

/// Frames of browser pages kept back while the reader is behind: the next
/// one of a page replaces the last, and the newest is delivered once there is
/// room, so a page that then stays still is not left showing an old picture.
#[derive(Default)]
pub(super) struct LateFrames(BTreeMap<String, Event>);

impl LateFrames {
    /// Queued events from which on frames wait.
    const BEHIND: usize = 16;
    /// How soon to look for room again.
    pub(super) const RETRY: Duration = Duration::from_millis(10);

    /// `event`, unless it is a frame and the reader is behind by `queued`.
    pub(super) fn pass(&mut self, event: Event, queued: usize) -> Option<Event> {
        let frame = match &event {
            Event::Data { topic, .. }
                if topic.starts_with(crate::kernel::events::BROWSER_FRAME_PREFIX) =>
            {
                topic.clone()
            }
            _ => return Some(event),
        };
        if queued >= Self::BEHIND {
            self.0.insert(frame, event);
            return None;
        }
        self.0.remove(&frame);
        Some(event)
    }

    /// One that waited, if there is room for it now.
    pub(super) fn due(&mut self, queued: usize) -> Option<Event> {
        (queued < Self::BEHIND)
            .then(|| self.0.pop_first())
            .flatten()
            .map(|(_, event)| event)
    }

    pub(super) fn waiting(&self) -> bool {
        !self.0.is_empty()
    }
}

/// The URL to dial. A hub on another machine is asked to deflate its larger
/// frames (`?z=deflate`; hub `server/wire.rs`): transcripts and session rows
/// shrink several times over. An older hub ignores it and sends text. On this
/// machine bytes cost nothing, so nothing is asked.
fn dial_url(url: &str) -> String {
    let local = url::Url::parse(url).is_ok_and(|url| match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    });
    if local {
        url.to_owned()
    } else {
        format!("{url}?z=deflate")
    }
}

/// The JSON of a deflated frame, never past the size a text one may have.
fn inflate(bytes: &[u8]) -> Option<String> {
    use std::io::Read;
    let mut text = String::new();
    let limit = MAX_FRAME_BYTES as u64;
    let read = flate2::read::DeflateDecoder::new(bytes)
        .take(limit + 1)
        .read_to_string(&mut text)
        .ok()?;
    (read as u64 <= limit).then_some(text)
}

/// Finds a hub's address by a folder of this machine's.
pub type Locate = fn(&std::path::Path) -> Option<String>;

#[derive(Clone)]
pub struct Config {
    pub url: String,
    pub token: Option<String>,
    pub call_timeout: Duration,
    /// Where the hub is now, asked before each dial, for one that may come
    /// back at another address. `None` from it means it is not there: what
    /// answers at its last address may be anyone, so it gets no credential.
    pub locate: Option<(Locate, std::path::PathBuf)>,
}

impl Config {
    fn address(&self) -> Option<String> {
        match &self.locate {
            Some((find, at)) => find(at),
            None => Some(self.url.clone()),
        }
    }
    pub fn new(url: String, token: Option<String>) -> Result<Self> {
        let parsed = url::Url::parse(&url).map_err(|_| anyhow!("Invalid hub URL"))?;
        if !matches!(parsed.scheme(), "ws" | "wss") || parsed.host_str().is_none() {
            bail!("Hub URL must use ws:// or wss://");
        }
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            bail!(
                "Use HUB_TOKEN or --token-file for credentials; hub URL must have no credentials, query or fragment"
            );
        }
        if let Some(token) = &token {
            tokio_tungstenite::tungstenite::http::HeaderValue::from_bytes(
                format!("Bearer {token}").as_bytes(),
            )
            .map_err(|_| anyhow!("Hub token contains invalid header characters"))?;
        }
        Ok(Self {
            url,
            token,
            call_timeout: CALL_TIMEOUT,
            locate: None,
        })
    }
}

#[derive(Debug)]
pub enum Event {
    Connected,
    /// The server requested an intentional pause; reconnecting may wake it.
    PowerPaused,
    Disconnected(String),
    /// Still connected, but this client fell behind and some events are gone:
    /// what it follows by events must be read again.
    Missed,
    Data {
        topic: String,
        data: Value,
        hub: Option<String>,
    },
}

/// The disconnect reason while detached on purpose (see [`Client::set_detached`]).
pub const DETACHED: &str =
    "Disconnected while idle so the remote host can sleep; reconnects when you return";
/// How a disconnect reason starts while a sleep-on-idle host cold-starts.
pub const WAKING: &str = "Waking remote host";

enum Command {
    ResumePowerPause,
    /// Close the socket and stop dialling (`true`), or dial again (`false`).
    Detach(bool),
    Call {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value>>,
        expires: Instant,
    },
    Topics(BTreeSet<String>),
}

#[derive(Clone)]
pub struct Client {
    commands: mpsc::Sender<Command>,
    connected: Arc<AtomicBool>,
    power_paused: Arc<AtomicBool>,
    /// The hub's hello said it runs in server mode and sleeps when nothing
    /// is attached. Remembered across disconnects.
    sleeps: Arc<AtomicBool>,
    call_timeout: Duration,
    /// The methods the hub's latest hello allowed this connection.
    methods: Methods,
    /// Why the hub cannot be used, when its hello stated another hub
    /// protocol: every call is refused with it until a hub that matches
    /// says hello.
    incompatible: Incompatible,
}

/// The `methods` of the hub's hello, `None` until one lists them.
type Methods = Arc<std::sync::Mutex<Option<Vec<String>>>>;
/// The hub-protocol mismatch of the latest hello, if any.
type Incompatible = Arc<std::sync::Mutex<Option<String>>>;

impl Client {
    /// Must be called within a Tokio runtime. Dropping all handles stops the
    /// actor even while dialing or waiting to reconnect.
    pub fn start(config: Config) -> (Self, async_channel::Receiver<Event>) {
        let (commands, rx) = mpsc::channel(64);
        let (events, incoming) = async_channel::bounded(256);
        let connected = Arc::new(AtomicBool::new(false));
        let power_paused = Arc::new(AtomicBool::new(false));
        let sleeps = Arc::new(AtomicBool::new(false));
        let methods = Methods::default();
        let incompatible = Incompatible::default();
        let client = Self {
            methods: methods.clone(),
            incompatible: incompatible.clone(),
            commands,
            connected: connected.clone(),
            power_paused: power_paused.clone(),
            sleeps: sleeps.clone(),
            call_timeout: config.call_timeout,
        };
        tokio::spawn(run(
            config,
            rx,
            events,
            connected,
            power_paused,
            sleeps,
            methods,
            incompatible,
        ));
        (client, incoming)
    }

    /// The methods the hub's hello allowed (`*` for the owner), if it said.
    pub fn methods(&self) -> Option<Vec<String>> {
        self.methods
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The hub sleeps when nothing is attached (server mode), per its hello.
    pub fn sleeps_when_idle(&self) -> bool {
        self.sleeps.load(Ordering::Acquire)
    }

    /// Detach (`true`): close the socket and stop dialling, so a
    /// sleep-on-idle host hears nothing from this app and can sleep. Attach
    /// (`false`): dial again. Best effort; a full queue drops the request.
    pub fn set_detached(&self, detached: bool) {
        let _ = self.commands.try_send(Command::Detach(detached));
    }

    /// Explicit host/UI intent only. Consuming the latch here prevents duplicate
    /// clicks from leaving a stale resume queued for a later stop episode.
    pub fn resume_power_pause(&self) -> Result<()> {
        if self
            .power_paused
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            bail!("Connection is not awaiting a power resume");
        }
        if self.commands.try_send(Command::ResumePowerPause).is_err() {
            self.power_paused.store(true, Ordering::Release);
            bail!("Client busy or stopped; reconnect was not requested");
        }
        Ok(())
    }
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_with_timeout(method, params, self.call_timeout)
            .await
    }

    pub async fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value> {
        let started = Instant::now();
        let result = self.call_inner(method, params, deadline).await;
        crate::shell::perf::hub_call(method, started.elapsed(), result.is_ok());
        result
    }

    async fn call_inner(&self, method: &str, params: Value, deadline: Duration) -> Result<Value> {
        if let Some(reason) = self
            .incompatible
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            bail!("{reason}; request was not sent");
        }
        if !self.connected.load(Ordering::Acquire) {
            bail!("Hub disconnected; request was not sent");
        }
        let (reply, result) = oneshot::channel();
        self.commands
            .try_send(Command::Call {
                method: method.into(),
                params,
                reply,
                expires: Instant::now() + deadline,
            })
            .map_err(|_| anyhow!("Hub busy; request was not sent"))?;
        timeout(deadline, result)
            .await
            .map_err(|_| {
                anyhow!("Request timed out; outcome unknown. Check the session before retrying")
            })?
            .map_err(|_| anyhow!("Hub disconnected; request outcome unknown"))?
    }

    pub async fn topics(&self, topics: BTreeSet<String>) -> Result<()> {
        self.commands
            .send(Command::Topics(topics))
            .await
            .map_err(|_| anyhow!("Hub closed"))
    }
}

/// The hub answered `ok: false`, with its reason: it got the call and said no,
/// unlike a call that failed or was never answered.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

type Pending = HashMap<String, (Instant, oneshot::Sender<Result<Value>>)>;

fn offline_command(
    cmd: Option<Command>,
    topics: &mut BTreeSet<String>,
    detached: &mut bool,
) -> bool {
    match cmd {
        None => false,
        Some(Command::ResumePowerPause) => true,
        Some(Command::Detach(on)) => {
            *detached = on;
            true
        }
        Some(Command::Topics(new)) => {
            *topics = new;
            true
        }
        Some(Command::Call { reply, .. }) => {
            let _ = reply.send(Err(anyhow!("Hub disconnected; request was not sent")));
            true
        }
    }
}

/// Sends one JSON control frame; false once the socket is gone.
async fn send_json(socket: &mut (impl SinkExt<Message> + Unpin), frame: Value) -> bool {
    socket.send(Message::Text(frame.to_string())).await.is_ok()
}

/// A call's reply frame as the caller's result.
fn call_result(frame: &Value) -> Result<Value> {
    if frame["op"] == "error" {
        let error = frame["error"].as_str().unwrap_or("Hub rejected request");
        // A refusal the hub typed keeps its code (`Refusal::of` finds it).
        return Err(
            match frame["code"].as_str().filter(|code| !code.is_empty()) {
                Some(code) => anyhow::Error::new(crate::kernel::Refusal {
                    code: code.to_owned(),
                    message: error.to_owned(),
                    session: frame["sessionId"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned),
                }),
                None => anyhow!(error.to_owned()),
            },
        );
    }
    if frame["result"]["ok"] == false {
        let error = frame["result"]["error"]
            .as_str()
            .unwrap_or("Operation failed");
        return Err(Refused(error.to_owned()).into());
    }
    Ok(frame["result"].clone())
}

// The actor's shared handles are passed one by one, as the Client holds them.
#[allow(clippy::too_many_arguments)]
async fn run(
    config: Config,
    mut commands: mpsc::Receiver<Command>,
    events: async_channel::Sender<Event>,
    connected: Arc<AtomicBool>,
    power_paused: Arc<AtomicBool>,
    sleeps: Arc<AtomicBool>,
    methods: Methods,
    incompatible: Incompatible,
) {
    let mut topics = BTreeSet::new();
    let mut counter = 0u64;
    let mut backoff = Duration::from_millis(250);
    let mut paused = false;
    let mut detached = false;
    loop {
        // Detached on purpose: dial nothing until asked to attach.
        while detached {
            tokio::select! {
                _ = events.closed() => return,
                command = commands.recv() => if !offline_command(command, &mut topics, &mut detached) { return; },
            }
            if !detached {
                backoff = Duration::from_millis(250);
            }
        }
        if paused {
            loop {
                tokio::select! {
                    _ = events.closed() => return,
                    command = commands.recv() => match command {
                        Some(Command::ResumePowerPause) => {
                            paused = false;
                            backoff = Duration::from_millis(250);
                            break;
                        }
                        other => if !offline_command(other, &mut topics, &mut detached) { return; },
                    }
                }
            }
        }
        // A detach that landed while paused or backing off.
        if detached {
            continue;
        }
        let address = config.address();
        let url = address.as_deref().unwrap_or(&config.url);
        let mut request = match dial_url(url).into_client_request() {
            Ok(r) => r,
            Err(_) => return,
        };
        if let Some(token) = &config.token {
            let Ok(header) = format!("Bearer {token}").parse() else {
                return;
            };
            request.headers_mut().insert("Authorization", header);
        }
        let limits = WebSocketConfig {
            max_message_size: Some(MAX_FRAME_BYTES),
            max_frame_size: Some(MAX_FRAME_BYTES),
            ..Default::default()
        };
        let dial = timeout(Duration::from_secs(10), async {
            if address.is_none() {
                return Err(std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into());
            }
            connect_async_with_config(request, Some(limits), true).await
        });
        tokio::pin!(dial);
        let result = loop {
            tokio::select! {
                result = &mut dial => break result,
                cmd = commands.recv() => if !offline_command(cmd, &mut topics, &mut detached) { return; },
                _ = events.closed() => return,
            }
        };
        let (connection, mut reason) = match result {
            Ok(Ok(connection)) => (
                Some(connection),
                "Connection closed; displayed state may be stale".to_owned(),
            ),
            // A sleeping host's platform answers its cold start like this.
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response)))
                if matches!(response.status().as_u16(), 502..=504) =>
            {
                (
                    None,
                    format!("{WAKING}… (HTTP {})", response.status().as_u16()),
                )
            }
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response))) => (
                None,
                format!(
                    "Hub rejected the connection (HTTP {})",
                    response.status().as_u16()
                ),
            ),
            Ok(Err(tokio_tungstenite::tungstenite::Error::Tls(_))) => {
                (None, "TLS handshake failed".to_owned())
            }
            Ok(Err(tokio_tungstenite::tungstenite::Error::Io(error))) => (
                None,
                format!("Network connection failed ({})", error.kind()),
            ),
            Ok(Err(_)) => (None, "WebSocket handshake failed".to_owned()),
            Err(_) if sleeps.load(Ordering::Acquire) => (None, format!("{WAKING}…")),
            Err(_) => (None, "Connection attempt timed out".to_owned()),
        };
        // A detach that landed mid-dial: drop the fresh link rather than hold
        // a sleeping host awake with it.
        let connection = match connection {
            Some((mut socket, _)) if detached => {
                let _ = timeout(Duration::from_secs(2), socket.close(None)).await;
                reason = DETACHED.to_owned();
                None
            }
            other => other,
        };
        if let Some((mut socket, _)) = connection {
            let mut pending = Pending::new();
            let mut sent_topics = BTreeSet::new();
            let mut ready = false;
            // Set when the hub's hello states another hub protocol: the link
            // stays open (no reconnect loop) but carries no call; each one
            // is refused with the reason instead of the hub's per-method
            // "unknown method".
            let mut mismatched = false;
            let mut last_received = Instant::now();
            let mut last_ping = Instant::now();
            // Set when the machine slept: the socket must answer by then.
            let mut proof_by: Option<Instant> = None;
            let mut last_pulse = (Instant::now(), std::time::SystemTime::now());
            let mut pulse = tokio::time::interval(PULSE);
            pulse.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            pulse.tick().await;
            let mut late = LateFrames::default();
            loop {
                if let Some(frame) = late.due(events.len())
                    && events.try_send(frame).is_err()
                {
                    break;
                }
                let deadline = pending
                    .values()
                    .map(|(at, _)| *at)
                    .min()
                    .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
                tokio::select! {
                    _ = events.closed() => return,
                    _ = tokio::time::sleep_until(deadline), if !pending.is_empty() => {
                        pending.retain(|_, (at, reply)| *at > Instant::now() && !reply.is_closed());
                    }
                    _ = tokio::time::sleep(LateFrames::RETRY), if late.waiting() => {}
                    _ = pulse.tick() => {
                        if last_received.elapsed() > SILENT_FOR
                            || proof_by.is_some_and(|by| Instant::now() >= by)
                        {
                            break;
                        }
                        // The wall clock ran on while this one stood still: the
                        // machine slept, and the far end may have gone since.
                        // Ask now instead of finding out by silence.
                        let slept = last_pulse
                            .1
                            .elapsed()
                            .unwrap_or_default()
                            .saturating_sub(last_pulse.0.elapsed())
                            > Duration::from_secs(10);
                        last_pulse = (Instant::now(), std::time::SystemTime::now());
                        if slept {
                            proof_by = Some(Instant::now() + RESUME_PROOF);
                        } else if last_ping.elapsed() < PING_EVERY {
                            continue;
                        }
                        last_ping = Instant::now();
                        let ping = timeout(Duration::from_secs(5), socket.send(Message::Ping(Vec::new())));
                        if !matches!(ping.await, Ok(Ok(()))) {
                            break;
                        }
                    }
                    cmd = commands.recv() => match cmd {
                        None => return,
                        Some(Command::ResumePowerPause) => (),
                        Some(Command::Detach(false)) => detached = false,
                        Some(Command::Detach(true)) => {
                            detached = true;
                            reason = DETACHED.to_owned();
                            let _ = timeout(Duration::from_secs(2), socket.close(None)).await;
                            break;
                        }
                        Some(Command::Topics(new)) => {
                            topics = new;
                            if ready {
                                let removed: Vec<_> = sent_topics.difference(&topics).cloned().collect();
                                let added: Vec<_> = topics.difference(&sent_topics).cloned().collect();
                                if !removed.is_empty()
                                    && !send_json(&mut socket, json!({"op": "unsubscribe", "topics": removed})).await
                                {
                                    break;
                                }
                                if !added.is_empty()
                                    && !send_json(&mut socket, json!({"op": "subscribe", "topics": added})).await
                                {
                                    break;
                                }
                                sent_topics = topics.clone();
                            }
                        }
                        Some(Command::Call { method, params, reply, expires }) => {
                            if !ready || expires <= Instant::now() || reply.is_closed() {
                                let _ = reply.send(Err(anyhow!(
                                    "Request expired or hub disconnected; request was not sent"
                                )));
                                continue;
                            }
                            if pending.len() >= 64 {
                                let _ = reply.send(Err(anyhow!(
                                    "Too many pending requests; request was not sent"
                                )));
                                continue;
                            }
                            counter += 1;
                            let id = counter.to_string();
                            let frame = json!({"op": "call", "id": id, "method": method, "params": params});
                            pending.insert(id, (expires, reply));
                            let sent = timeout(Duration::from_secs(5), send_json(&mut socket, frame));
                            if !matches!(sent.await, Ok(true)) {
                                break;
                            }
                        }
                    },
                    message = socket.next() => {
                        last_received = Instant::now();
                        proof_by = None;
                        let message = match message {
                            // Only a deflated frame is binary; the hub sends
                            // them to a client that asked (`dial_url`).
                            Some(Ok(Message::Binary(bytes))) => match inflate(&bytes) {
                                Some(text) => Some(Ok(Message::Text(text))),
                                None => break,
                            },
                            other => other,
                        };
                        match message {
                            Some(Ok(Message::Text(text))) => {
                                let Ok(mut v) = serde_json::from_str::<Value>(&text) else {
                                    break;
                                };
                                let op = v["op"].as_str().map(str::to_owned);
                                match op.as_deref() {
                                    Some("hello") if !ready && !mismatched => {
                                        let mismatch = hello_protocol_mismatch(&v);
                                        *incompatible.lock().unwrap_or_else(|e| e.into_inner()) = mismatch.clone();
                                        if let Some(mismatch) = mismatch {
                                            reason = mismatch.clone();
                                            mismatched = true;
                                            backoff = Duration::from_secs(8);
                                            if events.try_send(Event::Disconnected(mismatch)).is_err() { break; }
                                            continue;
                                        }
                                        ready = true;
                                        sleeps.store(v["sleepsWhenIdle"] == true, Ordering::Release);
                                        *methods.lock().unwrap_or_else(|e| e.into_inner()) = hello_methods(&v);
                                        backoff = Duration::from_millis(250);
                                        connected.store(true, Ordering::Release);
                                        if !send_json(&mut socket, json!({"op": "subscribe", "topics": topics})).await {
                                            break;
                                        }
                                        sent_topics = topics.clone();
                                        if events.try_send(Event::Connected).is_err() { break; }
                                    }
                                    Some("result" | "error") => {
                                        if let Some((_, reply)) = v["id"].as_str().and_then(|id| pending.remove(id)) {
                                            let _ = reply.send(call_result(&v));
                                        }
                                    }
                                    Some("event") if ready => {
                                        let event = &mut v["event"];
                                        if let Some(topic) = event["type"].as_str().map(str::to_owned) {
                                            let outgoing = Event::Data {
                                                topic,
                                                data: event["data"].take(),
                                                hub: event["hub"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                                            };
                                            // Pictures of a page wait, and keep room
                                            // for what must arrive.
                                            let Some(outgoing) = late.pass(outgoing, events.len())
                                            else { continue };
                                            // Overflow deliberately reconnects and reseeds. Dropping a
                                            // fragment silently would leave an apparently live stale UI.
                                            if events.try_send(outgoing).is_err() { break; }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            Some(Ok(Message::Ping(bytes))) => {
                                if socket.send(Message::Pong(bytes)).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(Message::Pong(_))) => {}
                            Some(Ok(Message::Close(frame))) => {
                                if frame.is_some_and(|frame| u16::from(frame.code) == 4001) {
                                    paused = true;
                                    power_paused.store(true, Ordering::Release);
                                }
                                // Flush only this socket's close acknowledgement;
                                // failed draining cannot erase an observed 4001.
                                let _ = timeout(Duration::from_secs(1), socket.flush()).await;
                                break;
                            }
                            None | Some(Err(_)) => break,
                            _ => {}
                        }
                    }
                }
            }
            connected.store(false, Ordering::Release);
            for (_, (_, reply)) in pending {
                let _ = reply.send(Err(anyhow!(
                    "Hub disconnected; request outcome unknown. Check the session before retrying"
                )));
            }
        }
        connected.store(false, Ordering::Release);
        let waking = reason.starts_with(WAKING);
        let event = if paused {
            Event::PowerPaused
        } else {
            Event::Disconnected(reason)
        };
        if events.send(event).await.is_err() {
            return;
        }
        if paused || detached {
            continue;
        }
        let wait = tokio::time::sleep(backoff);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                _ = &mut wait => break,
                cmd = commands.recv() => if !offline_command(cmd, &mut topics, &mut detached) { return; },
                _ = events.closed() => return,
            }
        }
        // A host that is waking answers within a minute: dial often enough
        // to catch it within a few seconds of it coming up.
        let cap = if waking {
            Duration::from_secs(3)
        } else {
            Duration::from_secs(8)
        };
        backoff = (backoff * 2).min(cap);
    }
}

/// Why this app cannot use the hub whose `hello` this is: it states another
/// hub protocol (`hubProtocol`; absent is 1, a build from before the
/// number). `None` when both speak this build's protocol.
pub fn hello_protocol_mismatch(hello: &Value) -> Option<String> {
    workspacer_kernel::app_protocol_mismatch(hello["hubProtocol"].as_u64())
}

/// One entry of a hello's method list: `*` (everything), an exact method, or
/// a namespace wildcard such as `git.*` (every `git.` method, not `git` or
/// `gitx.status`).
pub fn method_matches(pattern: &str, method: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some("") => true,
        Some(prefix) if prefix.ends_with('.') => {
            method.len() > prefix.len() && method.starts_with(prefix)
        }
        _ => pattern == method,
    }
}

/// The method list a hub's `hello` frame carries, if it carries one.
pub fn hello_methods(hello: &Value) -> Option<Vec<String>> {
    hello["methods"].as_array().map(|list| {
        list.iter()
            .filter_map(Value::as_str)
            .take(4096)
            .map(str::to_owned)
            .collect()
    })
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    #[test]
    fn only_a_hub_on_another_machine_is_asked_to_deflate() {
        for local in [
            "ws://127.0.0.1:7895/bus",
            "ws://localhost:7895/bus",
            "ws://[::1]:7895/bus",
        ] {
            assert_eq!(dial_url(local), local);
        }
        assert_eq!(
            dial_url("wss://host.up.railway.app/bus"),
            "wss://host.up.railway.app/bus?z=deflate"
        );
    }

    #[test]
    fn a_deflated_frame_reads_back_and_never_past_the_frame_limit() {
        use std::io::Write;
        let pack = |text: &[u8]| {
            let mut out =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            out.write_all(text).unwrap();
            out.finish().unwrap()
        };
        assert_eq!(
            inflate(&pack(b"{\"op\":\"event\"}")).unwrap(),
            "{\"op\":\"event\"}"
        );
        assert!(inflate(&pack(&vec![b' '; MAX_FRAME_BYTES])).is_some());
        assert!(inflate(&pack(&vec![b' '; MAX_FRAME_BYTES + 1])).is_none());
        assert!(inflate(b"not deflate").is_none());
    }
}
