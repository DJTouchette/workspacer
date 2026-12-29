//! One bus connection's handle ([`Connection`]) and the frames queued to it.
use super::*;

pub struct Connection {
    pub(super) close_code: Arc<AtomicU16>,
    pub(super) network: Arc<AtomicBool>,
    pub(super) close_done: watch::Sender<bool>,
    pub(super) id: u64,
    pub(super) handle: Handle,
    pub(super) reliable: mpsc::Receiver<Frame>,
    pub(super) events: mpsc::Receiver<Arc<SharedEvent>>,
    pub(super) desynced: Arc<Mutex<BTreeSet<String>>>,
    pub(super) desync_frames: VecDeque<Outgoing>,
    /// A linked hub: it hears that a terminal must start over only once its
    /// queue is empty, so the screen sent anew has room.
    pub(super) link: bool,
    pub(super) closed: watch::Receiver<bool>,
    pub(super) release: mpsc::UnboundedSender<u64>,
}

/// In [`Connection::desynced`]: an event that no topic-specific repair covers
/// was dropped because this connection's event queue was full.
pub(super) const MISSED: &str = "";

/// Told to an in-process [`crate::client::Client`] and to a linked hub
/// (`/bus?peer=1`) in place of the events its connection had no room for, after
/// every older one that did fit: whatever it follows by events must be read
/// again. Other sockets are not told. A linked hub from before this ignores it.
pub const EVENTS_MISSED: &str = "events.missed";

/// Room for one command, once the hub's queue has some. Waiting keeps its
/// place in line, so a busy producer cannot starve it.
pub(crate) type Room = futures_util::future::BoxFuture<'static, Option<RoomFor>>;
pub(crate) struct RoomFor {
    id: u64,
    permit: mpsc::OwnedPermit<Command>,
}
impl RoomFor {
    pub(crate) fn send(self, frame: Frame) {
        self.permit.send(Command::Frame(self.id, Box::new(frame)));
    }
}

impl Connection {
    /// Submit `frame` if the hub's command queue has room now; `Ok(Some(_))`
    /// hands it back when the queue is full. A full queue says the hub is
    /// busy, not that this connection is gone: only that is an error.
    pub(crate) fn try_submit(&self, frame: Frame) -> Result<Option<Frame>> {
        if *self.closed.borrow() {
            bail!("connection closed; command was not submitted");
        }
        match self
            .handle
            .tx
            .try_send(Command::Frame(self.id, Box::new(frame)))
        {
            Ok(()) => Ok(None),
            Err(mpsc::error::TrySendError::Full(Command::Frame(_, frame))) => Ok(Some(*frame)),
            Err(_) => bail!("hub stopped; command was not submitted"),
        }
    }
    /// Waits for room; `None` once the hub has stopped. Send at once with
    /// what it returns: room held is room nobody else has.
    pub(crate) fn room(&self) -> Room {
        let (id, tx) = (self.id, self.handle.tx.clone());
        Box::pin(async move {
            let permit = tx.reserve_owned().await.ok()?;
            Some(RoomFor { id, permit })
        })
    }
    pub(crate) fn mark_network_transport(&self) {
        self.network.store(true, Ordering::Release);
    }
    pub fn close_code(&self) -> Option<u16> {
        let code = self.close_code.load(Ordering::Acquire);
        (code != 0).then_some(code)
    }

    pub fn send(&self, frame: Frame) -> Result<()> {
        if *self.closed.borrow() {
            bail!("connection closed; command was not submitted");
        }
        self.handle.submit(Command::Frame(self.id, Box::new(frame)))
    }
    /// The sending half, usable while [`Connection::recv_outgoing`] waits.
    pub(crate) fn inbound(&self) -> Inbound {
        Inbound {
            id: self.id,
            handle: self.handle.clone(),
            closed: self.closed.clone(),
        }
    }
    pub async fn recv(&mut self) -> Option<Frame> {
        self.recv_outgoing().await.map(Outgoing::into_frame)
    }
    /// Like `recv`, but bus events stay shared with every other subscriber so
    /// network transports can reuse one serialization of large payloads.
    pub(crate) async fn recv_outgoing(&mut self) -> Option<Outgoing> {
        self.next(false).await
    }
    /// `recv_outgoing`, saying where events were dropped ([`EVENTS_MISSED`]).
    pub(crate) async fn recv_outgoing_or_missed(&mut self) -> Option<Outgoing> {
        self.next(true).await
    }
    /// `recv`, saying where events were dropped ([`EVENTS_MISSED`]).
    pub(crate) async fn recv_or_missed(&mut self) -> Option<Frame> {
        self.next(true).await.map(Outgoing::into_frame)
    }
    async fn next(&mut self, tell_missed: bool) -> Option<Outgoing> {
        if *self.closed.borrow() {
            return None;
        }
        if !self.desync_frames.is_empty() {
            // An answer goes ahead of a drained backlog as it does of a queued
            // one: on a slow link the backlog can outlast a call's budget.
            if let Ok(frame) = self.reliable.try_recv() {
                return Some(Outgoing::Frame(Box::new(frame)));
            }
            return self.desync_frames.pop_front();
        }
        tokio::select! {
            biased;
            _ = self.closed.changed() => None,
            frame = self.reliable.recv() => frame.map(|frame| Outgoing::Frame(Box::new(frame))),
            frame = self.events.recv() => {
                let frame = frame.map(Outgoing::Event);
                // Held until the backlog is drained: the broker marks a drop
                // under this lock too, so a mark never lands behind it.
                let desynced = self.desynced.clone();
                let mut marks = desynced.lock().unwrap();
                if self.link && !self.events.is_empty()
                    && marks.iter().all(|topic|topic.starts_with("pty.bytes.")) {
                    return frame;
                }
                let mut desynced = std::mem::take(&mut *marks);
                let missed = desynced.remove(MISSED) && tell_missed;
                if frame.is_none() {None} else if desynced.is_empty() && !missed {frame} else if !missed && !desynced.iter().any(|t|t.starts_with("sessions.conversation.")) {
                    // Preserve the established PTY byte-then-desync contract.
                    for topic in desynced {
                        if let Some(id)=topic.strip_prefix("pty.bytes.") {
                            let mut ev=Event::new("pty.desync","hub",json!({"sessionId":id}));ev.time=now();
                            self.desync_frames.push_back(Outgoing::event(ev));
                        }
                    }
                    frame
                } else {
                    // Drain exactly the backlog present at this boundary. New
                    // arrivals remain behind ready; none of the older fragments
                    // for a desynced topic may follow the repair instruction.
                    let mut retained=VecDeque::new();
                    let mut pending=Vec::new();if let Some(frame)=frame{pending.push(frame);}
                    let backlog=self.events.len();
                    for _ in 0..backlog {if let Ok(shared)=self.events.try_recv(){pending.push(Outgoing::Event(shared));}else{break;}}
                    for frame in pending {
                        if !frame.event_ref().is_some_and(|event|event.topic.starts_with("sessions.conversation.")&&desynced.contains(&event.topic)){retained.push_back(frame);}
                    }
                    self.desync_frames.extend(retained);
                    for topic in desynced {
                        let mut ev=if let Some(id)=topic.strip_prefix("sessions.conversation."){
                            Event::new(topic.clone(),"hub",json!({"session_id":id,"ready":true}))
                        }else if let Some(id)=topic.strip_prefix("pty.bytes."){
                            Event::new("pty.desync","hub",json!({"sessionId":id}))
                        }else{continue;};
                        ev.time=now();self.desync_frames.push_back(Outgoing::event(ev));
                    }
                    if missed {
                        let mut ev=Event::new(EVENTS_MISSED,"hub",Value::Null);
                        ev.time=now();self.desync_frames.push_back(Outgoing::event(ev));
                    }
                    self.desync_frames.pop_front()
                }
            }
        }
    }
}

/// Submits one connection's frames, apart from the handle that receives.
pub(crate) struct Inbound {
    id: u64,
    handle: Handle,
    closed: watch::Receiver<bool>,
}
impl Inbound {
    /// Waits while the hub's command queue is full: a busy hub slows a peer
    /// down and never hangs up on it.
    pub(crate) async fn send(&self, frame: Frame) -> Result<()> {
        if *self.closed.borrow() {
            bail!("connection closed; command was not submitted");
        }
        self.handle
            .tx
            .send(Command::Frame(self.id, Box::new(frame)))
            .await
            .map_err(|_| anyhow!("hub stopped; command was not submitted"))
    }
}

/// One published event shared by every subscriber queue. Its JSON is built at
/// most once, however many network peers forward it.
#[derive(Debug)]
pub(crate) struct SharedEvent {
    pub(super) event: Event,
    json: std::sync::OnceLock<Option<String>>,
    /// The forms network clients opt into (`server::wire`), each built at
    /// most once too: `[full rows, fleet rows]`.
    pub(crate) fleet_json: std::sync::OnceLock<Option<String>>,
    pub(crate) packed: [std::sync::OnceLock<Option<Vec<u8>>>; 2],
    /// The row with its bulk taken out, for hub links that asked, and that
    /// frame deflated for a link which holds all of the bulk already.
    pub(crate) slim: std::sync::OnceLock<Option<crate::federation::parts::Slim>>,
    pub(crate) slim_packed: std::sync::OnceLock<Option<Vec<u8>>>,
}
impl PartialEq for SharedEvent {
    fn eq(&self, other: &Self) -> bool {
        self.event == other.event
    }
}
impl SharedEvent {
    pub(super) fn new(event: Event) -> Arc<Self> {
        Arc::new(Self {
            event,
            json: std::sync::OnceLock::new(),
            fleet_json: std::sync::OnceLock::new(),
            packed: Default::default(),
            slim: std::sync::OnceLock::new(),
            slim_packed: std::sync::OnceLock::new(),
        })
    }
    pub(crate) fn event(&self) -> &Event {
        &self.event
    }
    pub(super) fn json(&self) -> Option<&str> {
        self.json
            .get_or_init(|| serde_json::to_string(&self.event).ok())
            .as_deref()
    }
}

pub(crate) enum Outgoing {
    Frame(Box<Frame>),
    Event(Arc<SharedEvent>),
}
impl Outgoing {
    fn event(event: Event) -> Self {
        Self::Event(SharedEvent::new(event))
    }
    fn event_ref(&self) -> Option<&Event> {
        match self {
            Self::Frame(frame) => frame.event.as_ref(),
            Self::Event(shared) => Some(&shared.event),
        }
    }
    pub(super) fn into_frame(self) -> Frame {
        match self {
            Self::Frame(frame) => *frame,
            Self::Event(shared) => Frame {
                event: Some(Arc::try_unwrap(shared).map_or_else(|s| s.event.clone(), |s| s.event)),
                ..Frame::op("event")
            },
        }
    }
    /// Wire JSON, identical to serializing `into_frame()`; event payloads are
    /// spliced from the shared cache instead of re-encoded per connection.
    pub(crate) fn to_json(&self) -> serde_json::Result<String> {
        match self {
            Self::Frame(frame) => serde_json::to_string(frame),
            Self::Event(shared) => match shared.json() {
                Some(json) => {
                    let mut out = String::with_capacity(json.len() + 24);
                    out.push_str(r#"{"op":"event","event":"#);
                    out.push_str(json);
                    out.push('}');
                    Ok(out)
                }
                None => Err(serde::ser::Error::custom("event is not serializable")),
            },
        }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.close_done.send_replace(true);
        let _ = self.release.send(self.id);
    }
}

#[cfg(test)]
mod full_queue_tests;
