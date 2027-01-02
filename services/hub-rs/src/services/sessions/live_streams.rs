//! Engine-owned conversation fragments and status lines on the shared bus.
//! Ready is a broker-committed generation barrier, not a subscribe acknowledgement.
//!
//! Ready says where the session's log stood at the barrier, when the engine
//! can say; every fragment past that point follows on this topic.
//!
//! - With a live log it carries `seq` and `epoch`: the sequence of the log's
//!   last item and the log life that sequence counts in. A sequence restarts
//!   when a log is rebuilt (a revert, a new transcript), so `seq` alone does
//!   not identify a position; the pair does.
//! - With no live log it carries `seq: 0`, and `idle_epoch` when the engine
//!   can name what a conversation read would serve at the barrier: a replay
//!   of a file, named by the session row's facts (resident, stopped, spawn
//!   generation, recorded transcript, provider, transport) and the file's
//!   (path, length, mtime). A read with no live log that replayed a file
//!   carries the same name for what it served, so equal names mean equal
//!   replies. A read that replayed nothing, and a ready for a session no read
//!   has replayed a file for (or that the engine's bounded memo dropped),
//!   carry none.
//!
//! The client rule: after a completed read and a ready for the same session,
//! whichever came first, the reader skips reading again only when
//!
//! - both carry `epoch`, and they are equal, and so are their `seq`; or
//! - neither carries `epoch`, both carry `idle_epoch`, and they are equal.
//!
//! Then nothing was appended between the two, and whatever is appended next
//! follows the ready (for a log that begins later, as its first, `reset`,
//! fragment). In every other case, including a missing name on either side
//! or a read that carried `epoch` against a ready that did not, it reads
//! again.
//!
//! Reactions are not part of the log: they come and go on messages of any
//! age. A ready carries them all (`reactions`, absent when the session has
//! none), and so does a fragment without items when one changes, which leaves
//! `seq` where it stood. A reader takes the list whole, whether or not it
//! reads the conversation again.
use crate::services::sessions::row::SessionRow;
use crate::{Handle, protocol::Event};
use anyhow::{Result, bail};
use claudemon::{
    daemon::embedded::EmbeddedClient,
    session::{
        conversation::{ConversationDelta, ReactionList},
        store::StatusLineUpdate,
    },
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, broadcast, watch};
const PREFIX: &str = "sessions.conversation.";
const MAX_WANTED: usize = 4096;
#[derive(Clone, Debug)]
enum Kind {
    Ready,
    Delta,
    StatusLine,
}
/// Private host producer envelope. Wire callers cannot construct a broker command.
#[derive(Clone, Debug)]
pub struct Delivery {
    session: String,
    generation: u64,
    kind: Kind,
    data: Value,
}
/// A log's last sequence and the epoch it counts in. The epoch is what makes
/// "same `seq`" mean "same log": a rebuilt log (a revert, a new transcript)
/// restarts its sequence and can pass through the same number again.
type Position = (u64, Option<u64>);
/// Where a log stood just before `delta`: what the ready that a fragment
/// brings with it names. A reset starts the log over, so it stood at 0 —
/// in the fragment's own epoch, which is the rebuilt log's.
fn stood_before(delta: &ConversationDelta) -> Position {
    let before = if delta.reset {
        0
    } else {
        delta.seq.saturating_sub(delta.items.len() as u64)
    };
    (before, Some(delta.epoch))
}
trait Source: Send + Sync + 'static {
    fn conversations(&self) -> Result<broadcast::Receiver<ConversationDelta>>;
    fn status_lines(&self) -> Result<broadcast::Receiver<StatusLineUpdate>>;
    fn available(&self) -> bool;
    /// Where `session`'s live log stands, read after [`Self::conversations`]
    /// was subscribed: the sequence of its last item and the epoch that
    /// sequence counts in (`(0, None)`: no live log). `None`: unknown.
    fn position(&self, session: &str) -> Option<Position>;
    /// The reactions on `session`'s messages, read after
    /// [`Self::conversations`] was subscribed; `None` when it has none.
    fn reactions(&self, _session: &str) -> Option<ReactionList> {
        None
    }
    /// The name of what a read of `session` with no live log would serve now
    /// (see the module doc), `None` while it has a live log or when the
    /// engine cannot say.
    fn idle_epoch(&self, _session: &str) -> Option<u64> {
        None
    }
}
struct EngineSource(EmbeddedClient);
impl Source for EngineSource {
    fn conversations(&self) -> Result<broadcast::Receiver<ConversationDelta>> {
        self.0.subscribe_conversations()
    }
    fn status_lines(&self) -> Result<broadcast::Receiver<StatusLineUpdate>> {
        self.0.subscribe_status_lines()
    }
    fn available(&self) -> bool {
        matches!(
            *self.0.status().borrow(),
            claudemon::daemon::embedded::Status::Ready(_)
        )
    }
    fn position(&self, session: &str) -> Option<Position> {
        let position = self.0.conversation_position(session).ok()?;
        Some(position.map_or((0, None), |(seq, epoch)| (seq, Some(epoch))))
    }
    fn idle_epoch(&self, session: &str) -> Option<u64> {
        self.0.conversation_idle_epoch(session).ok()?
    }
    fn reactions(&self, session: &str) -> Option<ReactionList> {
        let list = self.0.conversation_reactions(session).ok()?;
        (!list.is_empty()).then_some(list)
    }
}
struct Demand {
    generation: u64,
    ready_queued: bool,
    active: bool,
}
struct State {
    wanted: BTreeMap<String, Demand>,
    next: u64,
    stream_epoch: u64,
    subscribed: bool,
    closed: bool,
}
pub struct LiveStreams {
    source: Arc<dyn Source>,
    rows: crate::services::Rows,
    roster: crate::services::sessions::roster::Sources,
    state: Mutex<State>,
    changed: Notify,
    closed: watch::Sender<bool>,
}
impl LiveStreams {
    pub fn new(
        engine: EmbeddedClient,
        rows: crate::services::Rows,
        roster: crate::services::sessions::roster::Sources,
    ) -> Arc<Self> {
        Self::from_source(Arc::new(EngineSource(engine)), rows, roster)
    }
    fn from_source(
        source: Arc<dyn Source>,
        rows: crate::services::Rows,
        roster: crate::services::sessions::roster::Sources,
    ) -> Arc<Self> {
        let (closed, _) = watch::channel(false);
        Arc::new(Self {
            source,
            rows,
            roster,
            state: Mutex::new(State {
                wanted: BTreeMap::new(),
                next: 0,
                stream_epoch: 0,
                subscribed: false,
                closed: false,
            }),
            changed: Notify::new(),
            closed,
        })
    }
    /// Called synchronously by the broker for exact-topic0-to1/1-to0 transitions.
    pub fn set_demand(&self, topic: &str, on: bool) {
        let Some(id) = topic
            .strip_prefix(PREFIX)
            .filter(|id| !id.is_empty() && !id.contains('*') && id.len() <= 256)
        else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return;
        }
        if on {
            if state.wanted.contains_key(id) || state.wanted.len() >= MAX_WANTED {
                return;
            }
            if state.wanted.is_empty() {
                state.stream_epoch = state.stream_epoch.wrapping_add(1);
                state.subscribed = false;
            }
            state.next = state
                .next
                .checked_add(1)
                .expect("stream demand generation exhausted");
            let generation = state.next;
            state.wanted.insert(
                id.into(),
                Demand {
                    generation,
                    ready_queued: false,
                    active: false,
                },
            );
        } else {
            state.wanted.remove(id);
            if state.wanted.is_empty() {
                state.stream_epoch = state.stream_epoch.wrapping_add(1);
                state.subscribed = false;
            }
        }
        drop(state);
        self.changed.notify_one();
    }
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.wanted.clear();
        state.subscribed = false;
        drop(state);
        self.closed.send_replace(true);
        self.changed.notify_one();
    }
    fn visible(&self, id: &str) -> bool {
        self.visible_with(id, &mut None)
    }
    /// The roster decides (see `roster::listed`). Live rows are judged in
    /// place; only ended rows need the open set and layout, which are read at
    /// most once per `ctx` cache however many rows are checked.
    fn visible_with(
        &self,
        id: &str,
        ctx: &mut Option<crate::services::sessions::roster::Ctx>,
    ) -> bool {
        let now = time::OffsetDateTime::now_utc();
        let row = {
            let rows = self.rows.read().unwrap();
            let Some(row) = rows.get(id) else {
                return false;
            };
            if SessionRow::new(row).is_remote() {
                return false;
            }
            if !crate::services::sessions::roster::ended(row) {
                // Live rows need nothing; a starting row only the shells.
                return self.roster.listed(row, now);
            }
            row.clone()
        };
        let ctx = ctx.get_or_insert_with(|| self.roster.ctx());
        crate::services::sessions::roster::listed(&row, ctx, now)
    }
    /// Must execute in Core immediately before Core.publish. This final check
    /// fences already-queued work after off/on, dismissal, hide, lag, or shutdown.
    pub fn accept_delivery(&self, delivery: Delivery) -> Option<Event> {
        if !self.source.available() {
            return None;
        }
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return None;
        }
        if matches!(delivery.kind, Kind::StatusLine) {
            // A status update may refresh an admitted row; it must never invent one.
            {
                let mut rows = self.rows.write().unwrap();
                let row = rows.get_mut(delivery.session.as_str())?;
                if !row.is_object() || SessionRow::new(row).is_remote() {
                    return None;
                }
                row["status_line"] = delivery.data.clone();
                let mapped = crate::services::sessions::snapshots::compat(
                    json!({"session_id":delivery.session,"status_line":delivery.data}),
                );
                row["statusLine"] = mapped["statusLine"].clone();
            }
            if !self.visible(&delivery.session) {
                return None;
            }
            return Some(Event::new(
                "sessions.statusline",
                "brain",
                json!({"sessionId":delivery.session,"statusLine":delivery.data}),
            ));
        }
        if !state.subscribed {
            return None;
        }
        let demand = state.wanted.get_mut(&delivery.session)?;
        if demand.generation != delivery.generation {
            return None;
        }
        if !self.visible(&delivery.session) {
            demand.active = false;
            demand.ready_queued = false;
            return None;
        }
        match delivery.kind {
            Kind::Ready => {
                if demand.active {
                    return None;
                }
                demand.active = true;
                let mut ready = json!({"session_id":delivery.session,"ready":true});
                // Both or neither: a reader may skip its read only when the
                // log it read stands at this sequence in this epoch.
                if let Some(seq) = delivery.data["seq"].as_u64() {
                    ready["seq"] = json!(seq);
                    if let Some(epoch) = delivery.data["epoch"].as_u64() {
                        ready["epoch"] = json!(epoch);
                    } else if let Some(idle) = delivery.data["idle_epoch"].as_u64() {
                        // No live log at the barrier: which such stretch.
                        ready["idle_epoch"] = json!(idle);
                    }
                }
                if let Some(reactions) = delivery.data.get("reactions").filter(|r| !r.is_null()) {
                    ready["reactions"] = reactions.clone();
                }
                Some(Event::new(
                    format!("{PREFIX}{}", delivery.session),
                    "brain",
                    ready,
                ))
            }
            Kind::Delta if demand.active => Some(Event::new(
                format!("{PREFIX}{}", delivery.session),
                "brain",
                delivery.data,
            )),
            _ => None,
        }
    }
    /// `seq`: where the live log stood, such that every fragment past it is
    /// still to come through [`Self::run`]'s loop (so behind this ready).
    fn pending_ready(
        &self,
        id: &str,
        generation: u64,
        position: Option<Position>,
        idle_epoch: Option<u64>,
    ) -> Option<Delivery> {
        let mut state = self.state.lock().unwrap();
        if state.closed || !state.subscribed {
            return None;
        }
        let demand = state.wanted.get_mut(id)?;
        if demand.generation != generation
            || demand.active
            || demand.ready_queued
            || !self.visible(id)
        {
            return None;
        }
        demand.ready_queued = true;
        let mut data = position.map_or_else(
            || json!({}),
            |(seq, epoch)| {
                // An idle name speaks only for a barrier with no live log.
                let idle = idle_epoch.filter(|_| epoch.is_none());
                json!({"seq":seq,"epoch":epoch,"idle_epoch":idle})
            },
        );
        data["reactions"] = json!(self.source.reactions(id));
        Some(Delivery {
            session: id.into(),
            generation,
            kind: Kind::Ready,
            data,
        })
    }
    fn invalidate_stream(&self) {
        let mut state = self.state.lock().unwrap();
        state.stream_epoch = state.stream_epoch.wrapping_add(1);
        state.subscribed = false;
        let mut next = state.next;
        for demand in state.wanted.values_mut() {
            next = next
                .checked_add(1)
                .expect("stream demand generation exhausted");
            demand.generation = next;
            demand.ready_queued = false;
            demand.active = false;
        }
        state.next = next;
        drop(state);
        self.changed.notify_one();
    }
    async fn send(&self, hub: &Handle, delivery: Delivery) -> Result<()> {
        let mut closed = self.closed.subscribe();
        if *closed.borrow() {
            return Ok(());
        }
        tokio::select! {biased;_=closed.changed()=>Ok(()),result=hub.publish_live_stream(delivery)=>result}
    }
    async fn announce(&self, hub: &Handle) -> Result<()> {
        let wanted: Vec<_> = self
            .state
            .lock()
            .unwrap()
            .wanted
            .iter()
            // One already announced needs nothing, and this runs on every
            // fragment of every session: only the rest are looked up.
            .filter(|(_, d)| !d.active && !d.ready_queued)
            .map(|(id, d)| (id.clone(), d.generation))
            .collect();
        for (id, generation) in wanted {
            // Asked here, in the loop that also forwards the fragments: the
            // engine stream is already subscribed (a ready is only pending
            // then), so anything pushed after this answer is forwarded after
            // this ready.
            let position = self.source.position(&id);
            // Asked after the position: a log that began in between leaves
            // this name standing, and its first fragment follows the ready.
            let idle = match position {
                Some((_, None)) => self.source.idle_epoch(&id),
                _ => None,
            };
            if let Some(delivery) = self.pending_ready(&id, generation, position, idle) {
                self.send(hub, delivery).await?;
            }
        }
        Ok(())
    }
    pub async fn run(self: Arc<Self>, hub: Handle) -> Result<()> {
        let mut closed = self.closed.subscribe();
        if *closed.borrow() {
            return Ok(());
        }
        tokio::select! {biased;_=closed.changed()=>return Ok(()),ready=hub.ready()=>{ready?;}}
        let mut status = self.source.status_lines()?;
        let mut conversation: Option<(u64, broadcast::Receiver<ConversationDelta>)> = None;
        let mut visibility = tokio::time::interval(Duration::from_millis(100));
        visibility.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if *closed.borrow() {
                return Ok(());
            }
            let (wanted, epoch) = {
                let state = self.state.lock().unwrap();
                (!state.wanted.is_empty(), state.stream_epoch)
            };
            if conversation
                .as_ref()
                .is_some_and(|(old, _)| !wanted || *old != epoch)
            {
                conversation = None;
            }
            if wanted && conversation.is_none() {
                let receiver = self.source.conversations()?;
                let mut state = self.state.lock().unwrap();
                if !state.closed && !state.wanted.is_empty() && state.stream_epoch == epoch {
                    state.subscribed = true;
                    conversation = Some((epoch, receiver));
                }
            }
            self.announce(&hub).await?;
            // Fair selection keeps status telemetry progressing during sustained
            // conversation traffic; the loop's stop check remains unconditional.
            tokio::select! {
             _=closed.changed()=>return Ok(()),
             _=self.changed.notified()=>(),
             // Visibility only matters while a client wants a stream; idle,
             // the loop waits on `changed` instead of waking ten times a second.
             _=visibility.tick(), if wanted =>{if !self.source.available(){bail!("embedded live stream producer stopped");}
              // A hidden interval ends the ready contract. Reappearance needs a new
              // handshake even without an unsubscribe from the consumer.
              let mut ctx=None;let mut state=self.state.lock().unwrap();for(id,demand)in &mut state.wanted{if !self.visible_with(id,&mut ctx){demand.active=false;demand.ready_queued=false;}}
             },
             delta=async{match &mut conversation{Some((_,rx))=>rx.recv().await,None=>std::future::pending().await}},if conversation.is_some()=>match delta {
              Ok(delta)=>{
               let generation=self.state.lock().unwrap().wanted.get(&delta.session_id).map(|d|d.generation);
               if let Some(generation)=generation {
                // This fragment goes out right behind its ready: the log stood
                // just short of it (a reset starts the log over).
                // One that only tells of reactions moves no log, and the ready still
                // to come carries them.
                if delta.reactions.is_none()&&let Some(ready)=self.pending_ready(&delta.session_id,generation,Some(stood_before(&delta)),None){self.send(&hub,ready).await?;}
                let delivery=Delivery{session:delta.session_id.clone(),generation,kind:Kind::Delta,data:serde_json::to_value(delta)?};self.send(&hub,delivery).await?;
               }
              },
              Err(broadcast::error::RecvError::Lagged(_))=>self.invalidate_stream(),
              Err(broadcast::error::RecvError::Closed)=>bail!("embedded conversation producer closed"),
             },
             line=status.recv()=>match line {
              Ok(line)=>self.send(&hub,Delivery{session:line.session_id,generation:0,kind:Kind::StatusLine,data:serde_json::to_value(line.status_line)?}).await?,
              // This channel has no invented reset schema. Drop stale buffered telemetry;
              // the next real sample repairs the last-observed value, with its own clock.
              Err(broadcast::error::RecvError::Lagged(_))=>{status=self.source.status_lines()?;},
              Err(broadcast::error::RecvError::Closed)=>bail!("embedded status-line producer closed"),
             }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Options;
    use claudemon::session::{conversation::ConversationItem, state::StatusLine};
    use std::sync::RwLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct FixtureSource {
        delta: broadcast::Sender<ConversationDelta>,
        status: broadcast::Sender<StatusLineUpdate>,
        initial: Mutex<Vec<ConversationDelta>>,
        starts: AtomicUsize,
        /// What the engine would answer for a session's live log sequence.
        seqs: Mutex<BTreeMap<String, u64>>,
        /// A session's log epoch when it is not [`EPOCH`].
        epochs: Mutex<BTreeMap<String, u64>>,
        /// Sessions with no live log, and what the engine calls that stretch.
        idle: Mutex<BTreeMap<String, u64>>,
        reacted: Mutex<BTreeMap<String, ReactionList>>,
    }
    impl FixtureSource {
        fn new(capacity: usize, initial: Vec<ConversationDelta>) -> Arc<Self> {
            let (delta, _) = broadcast::channel(capacity);
            let (status, _) = broadcast::channel(32);
            Arc::new(Self {
                delta,
                status,
                initial: Mutex::new(initial),
                starts: AtomicUsize::new(0),
                seqs: Mutex::default(),
                epochs: Mutex::default(),
                idle: Mutex::default(),
                reacted: Mutex::default(),
            })
        }
    }
    impl Source for FixtureSource {
        fn conversations(&self) -> Result<broadcast::Receiver<ConversationDelta>> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            let rx = self.delta.subscribe();
            for delta in std::mem::take(&mut *self.initial.lock().unwrap()) {
                let _ = self.delta.send(delta);
            }
            Ok(rx)
        }
        fn status_lines(&self) -> Result<broadcast::Receiver<StatusLineUpdate>> {
            Ok(self.status.subscribe())
        }
        fn available(&self) -> bool {
            true
        }
        fn idle_epoch(&self, session: &str) -> Option<u64> {
            self.idle.lock().unwrap().get(session).copied()
        }
        fn reactions(&self, session: &str) -> Option<ReactionList> {
            self.reacted.lock().unwrap().get(session).cloned()
        }
        fn position(&self, session: &str) -> Option<Position> {
            if self.idle.lock().unwrap().contains_key(session) {
                return Some((0, None));
            }
            let seq = self.seqs.lock().unwrap().get(session).copied()?;
            let epoch = self.epochs.lock().unwrap().get(session).copied();
            Some((seq, Some(epoch.unwrap_or(EPOCH))))
        }
    }
    /// The one log life these fixtures speak for.
    const EPOCH: u64 = 5;
    fn delta(id: &str, seq: u64, text: &str) -> ConversationDelta {
        ConversationDelta {
            session_id: id.into(),
            seq,
            epoch: EPOCH,
            reset: seq == 1,
            items: vec![ConversationItem::AssistantText {
                text: text.into(),
                message_id: None,
                timestamp: None,
                error: None,
            }],
            reactions: None,
        }
    }
    async fn until(mut condition: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
    }
    /// End `id`'s ready, as a hidden interval does. Call it after changing
    /// what the source answers: the demand starts over under a new
    /// generation, so an answer the loop asked for before the change, and
    /// still holds, is dropped instead of announced.
    fn end_ready(service: &LiveStreams, id: &str) {
        let mut state = service.state.lock().unwrap();
        state.next += 1;
        let generation = state.next;
        let demand = state.wanted.get_mut(id).unwrap();
        demand.generation = generation;
        demand.active = false;
        demand.ready_queued = false;
    }
    async fn next(events: &mut broadcast::Receiver<Event>) -> Event {
        tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .unwrap()
            .unwrap()
    }
    async fn rig(
        source: Arc<FixtureSource>,
        rows: crate::services::sessions::row::SessionRows,
        upstream: Option<Arc<RwLock<Value>>>,
    ) -> (
        crate::Hub,
        Arc<LiveStreams>,
        crate::client::Client,
        broadcast::Receiver<Event>,
    ) {
        let rows = Arc::new(RwLock::new(rows));
        let service = LiveStreams::from_source(
            source.clone(),
            rows.clone(),
            crate::services::sessions::roster::Sources {
                upstream_layout: upstream,
                ..Default::default()
            },
        );
        let mut options = Options::default();
        options.session_snapshots = rows;
        let injected = service.clone();
        options.test_after_services = Some(Arc::new(move |_, services| {
            services.live_streams = Some(injected.clone());
        }));
        let hub = crate::Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        let client = crate::client::Client::connect(&hub.handle()).await.unwrap();
        let events = client.events();
        until(|| source.status.receiver_count() == 1).await;
        (hub, service, client, events)
    }
    fn shown() -> crate::services::sessions::row::SessionRows {
        BTreeMap::from([
            ("s1".into(), json!({"session_id":"s1","mode":"input"})),
            ("s2".into(), json!({"session_id":"s2","mode":"input"})),
        ])
    }
    #[test]
    fn live_rows_are_judged_without_reading_the_layout() {
        let layout = Arc::new(RwLock::new(json!({"data":null})));
        let poisoned = layout.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.write().unwrap();
            panic!("poison the layout so any read of it fails the test");
        })
        .join();
        let mut rows = shown();
        rows.insert(
            "ended".into(),
            json!({"session_id":"ended","mode":"stopped","updated_at":"2026-09-28T00:00:00Z"}),
        );
        let service = LiveStreams::from_source(
            FixtureSource::new(8, vec![]),
            Arc::new(RwLock::new(rows)),
            crate::services::sessions::roster::Sources {
                upstream_layout: Some(layout),
                ..Default::default()
            },
        );
        assert!(service.visible("s1"));
        let mut cached = Some(crate::services::sessions::roster::Ctx::default());
        assert!(!service.visible_with("ended", &mut cached));
    }
    #[test]
    fn status_delivery_requires_a_known_object_and_never_overwrites_remote_rows() {
        let source = FixtureSource::new(8, vec![]);
        let rows = Arc::new(RwLock::new(shown()));
        rows.write().unwrap().insert("null".into(), Value::Null);
        rows.write().unwrap().insert(
            "remote".into(),
            json!({"session_id":"remote","mode":"input","hub":"peer"}),
        );
        let service = LiveStreams::from_source(source, rows.clone(), Default::default());
        let before = rows.read().unwrap().clone();
        for id in ["unknown", "null", "remote"] {
            assert!(
                service
                    .accept_delivery(Delivery {
                        session: id.into(),
                        generation: 0,
                        kind: Kind::StatusLine,
                        data: json!({"cost_usd":41.72})
                    })
                    .is_none()
            );
        }
        assert_eq!(*rows.read().unwrap(), before);
        let event = service
            .accept_delivery(Delivery {
                session: "s1".into(),
                generation: 0,
                kind: Kind::StatusLine,
                data: json!({"cost_usd":41.72}),
            })
            .unwrap();
        assert_eq!(event.topic, "sessions.statusline");
        assert_eq!(
            event.data.unwrap(),
            json!({"sessionId":"s1","statusLine":{"cost_usd":41.72}})
        );
        assert_eq!(rows.read().unwrap()["s1"]["mode"], "input");
        assert_eq!(rows.read().unwrap()["s1"]["status_line"]["cost_usd"], 41.72);
        service.close();
        assert!(
            service
                .accept_delivery(Delivery {
                    session: "s1".into(),
                    generation: 0,
                    kind: Kind::StatusLine,
                    data: json!({"cost_usd":99})
                })
                .is_none()
        );
    }
    #[test]
    fn stale_ready_cannot_activate_replacement_demand() {
        let source = FixtureSource::new(8, vec![]);
        let service =
            LiveStreams::from_source(source, Arc::new(RwLock::new(shown())), Default::default());
        service.set_demand("sessions.conversation.s1", true);
        service.state.lock().unwrap().subscribed = true;
        let old = service.state.lock().unwrap().wanted["s1"].generation;
        let old_ready = service.pending_ready("s1", old, None, None).unwrap();
        service.set_demand("sessions.conversation.s1", false);
        service.set_demand("sessions.conversation.s1", true);
        service.state.lock().unwrap().subscribed = true;
        let replacement = service.state.lock().unwrap().wanted["s1"].generation;
        assert_ne!(old, replacement);
        assert!(service.accept_delivery(old_ready).is_none());
        assert!(!service.state.lock().unwrap().wanted["s1"].active);
        let current = service
            .pending_ready("s1", replacement, None, None)
            .unwrap();
        assert_eq!(
            service.accept_delivery(current).unwrap().data.unwrap()["ready"],
            true
        );
        assert!(service.state.lock().unwrap().wanted["s1"].active);
        service.close();
        assert!(service.state.lock().unwrap().wanted.is_empty());
        service.set_demand("sessions.conversation.s1", true);
        assert!(service.state.lock().unwrap().wanted.is_empty());
    }
    /// With no live log, ready carries the engine's name for what a read would
    /// serve, so a consumer whose read carried the same need not read again.
    /// A live log's ready never carries the name.
    #[tokio::test]
    async fn ready_names_the_stretch_with_no_live_log() {
        let source = FixtureSource::new(8, vec![]);
        source.idle.lock().unwrap().insert("s1".into(), 41);
        source.seqs.lock().unwrap().insert("s2".into(), 3);
        let (_hub, _service, client, mut events) = rig(source.clone(), shown(), None).await;
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            json!({"session_id":"s1","ready":true,"seq":0,"idle_epoch":41})
        );
        client
            .topics(
                [
                    "sessions.conversation.s1".into(),
                    "sessions.conversation.s2".into(),
                ]
                .into(),
            )
            .await
            .unwrap();
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            json!({"session_id":"s2","ready":true,"seq":3,"epoch":EPOCH})
        );
    }
    /// A ready names every reaction, and one that changes later comes on its
    /// own, moving no sequence.
    #[tokio::test]
    async fn reactions_come_with_ready_and_when_they_change() {
        let list = |emoji: &str| ReactionList {
            version: emoji.into(),
            items: vec![claudemon::session::conversation::WireReaction {
                message_id: "m1".into(),
                by: claudemon::session::conversation::Reactor::User,
                emoji: emoji.into(),
            }],
        };
        let source = FixtureSource::new(8, vec![]);
        source.seqs.lock().unwrap().insert("s1".into(), 7);
        source
            .reacted
            .lock()
            .unwrap()
            .insert("s1".into(), list("👍"));
        let (_hub, _service, client, mut events) = rig(source.clone(), shown(), None).await;
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        let ready = next(&mut events).await.data.unwrap();
        assert_eq!((&ready["ready"], &ready["seq"]), (&json!(true), &json!(7)));
        assert_eq!(ready["reactions"], json!(list("👍")));
        let _ = source.delta.send(ConversationDelta {
            items: vec![],
            reactions: Some(list("🎉")),
            ..delta("s1", 7, "")
        });
        let changed = next(&mut events).await.data.unwrap();
        assert_eq!(changed["reactions"], json!(list("🎉")));
        assert_eq!(
            (&changed["seq"], &changed["items"]),
            (&json!(7), &json!([]))
        );
        assert!(changed["ready"].is_null());
    }
    /// Ready says where the engine's live log stood, so a consumer whose own
    /// read ended there need not read again. Asked from the forwarding loop
    /// once the stream is subscribed; a fragment that brings its own ready
    /// puts the log just short of itself.
    #[tokio::test]
    async fn ready_carries_where_the_live_log_stood() {
        let source = FixtureSource::new(8, vec![]);
        source.seqs.lock().unwrap().insert("s1".into(), 7);
        let (hub, service, client, mut events) = rig(source.clone(), shown(), None).await;
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            json!({"session_id":"s1","ready":true,"seq":7,"epoch":EPOCH})
        );
        // The engine's answer is unknown for s2: ready as it always was.
        client
            .topics(
                [
                    "sessions.conversation.s1".into(),
                    "sessions.conversation.s2".into(),
                ]
                .into(),
            )
            .await
            .unwrap();
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            json!({"session_id":"s2","ready":true})
        );
        // A hidden interval ended s2's ready. The next one comes with the
        // next fragment (stamped just short of it) or from the loop's own
        // pass (stamped with the engine's answer): the same sequence.
        source.seqs.lock().unwrap().insert("s2".into(), 10);
        source.epochs.lock().unwrap().insert("s2".into(), EPOCH + 1);
        end_ready(&service, "s2");
        let _ = source.delta.send(ConversationDelta {
            session_id: "s2".into(),
            seq: 12,
            // Another log than s1's: the ready names this one's epoch,
            // whichever way it comes.
            epoch: EPOCH + 1,
            reset: false,
            items: vec![
                ConversationItem::AssistantText {
                    text: "a".into(),
                    message_id: None,
                    timestamp: None,
                    error: None,
                },
                ConversationItem::AssistantText {
                    text: "b".into(),
                    message_id: None,
                    timestamp: None,
                    error: None,
                },
            ],
            reactions: None,
        });
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            json!({"session_id":"s2","ready":true,"seq":10,"epoch":EPOCH + 1})
        );
        assert_eq!(next(&mut events).await.data.unwrap()["seq"], 12);
        client.close();
        until(|| source.delta.receiver_count() == 0).await;
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn disconnect_releases_demand_and_new_subscriber_gets_a_new_ready() {
        let source = FixtureSource::new(8, vec![]);
        let (hub, _, client, mut events) = rig(source.clone(), shown(), None).await;
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        assert_eq!(next(&mut events).await.data.unwrap()["ready"], true);
        client.close();
        until(|| source.delta.receiver_count() == 0).await;
        let replacement = crate::client::Client::connect(&hub.handle()).await.unwrap();
        let mut events = replacement.events();
        replacement
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            json!({"session_id":"s1","ready":true})
        );
        assert_eq!(source.starts.load(Ordering::SeqCst), 2);
        replacement.close();
        until(|| source.delta.receiver_count() == 0).await;
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn demand_owns_one_receiver_and_ready_precedes_already_buffered_delta() {
        let initial = delta("s1", 1, "first");
        let source = FixtureSource::new(8, vec![initial.clone()]);
        let (hub, _, client, mut events) = rig(source.clone(), shown(), None).await;
        assert_eq!(source.delta.receiver_count(), 0);
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            json!({"session_id":"s1","ready":true})
        );
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            serde_json::to_value(initial).unwrap()
        );
        client
            .topics(
                [
                    "sessions.conversation.s1".into(),
                    "sessions.conversation.s2".into(),
                ]
                .into(),
            )
            .await
            .unwrap();
        assert_eq!(next(&mut events).await.data.unwrap()["session_id"], "s2");
        assert_eq!(source.starts.load(Ordering::SeqCst), 1);
        assert_eq!(source.delta.receiver_count(), 1);
        client
            .topics(["sessions.conversation.s2".into()].into())
            .await
            .unwrap();
        until(|| source.delta.receiver_count() == 1).await;
        source.delta.send(delta("s1", 2, "not wanted")).unwrap();
        source.delta.send(delta("s2", 2, "wanted")).unwrap();
        assert_eq!(next(&mut events).await.data.unwrap()["session_id"], "s2");
        client.topics(Default::default()).await.unwrap();
        until(|| source.delta.receiver_count() == 0).await;
        drop(client);
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn broker_rejects_stale_generation_and_hidden_or_unknown_payloads() {
        let source = FixtureSource::new(8, vec![]);
        let (hub, service, client, mut events) = rig(source.clone(), shown(), None).await;
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        next(&mut events).await;
        let old = service.state.lock().unwrap().wanted["s1"].generation;
        client.topics(Default::default()).await.unwrap();
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        assert_eq!(next(&mut events).await.data.unwrap()["ready"], true);
        hub.handle()
            .publish_live_stream(Delivery {
                session: "s1".into(),
                generation: old,
                kind: Kind::Delta,
                data: serde_json::to_value(delta("s1", 99, "stale")).unwrap(),
            })
            .await
            .unwrap();
        source.delta.send(delta("s1", 100, "fresh")).unwrap();
        let event = next(&mut events).await;
        assert_eq!(event.data.unwrap()["seq"], 100);
        service.rows.write().unwrap().remove("s1");
        source.delta.send(delta("s1", 101, "dismissed")).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(80), events.recv())
                .await
                .is_err()
        );
        drop(client);
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn status_lines_merge_known_rows_without_disclosing_hidden_or_unknown_ids() {
        let source = FixtureSource::new(8, vec![]);
        let mut rows = shown();
        rows.insert(
            "hidden".into(),
            json!({"session_id":"hidden","mode":"stopped","updated_at":"2020-01-01T00:00:00Z"}),
        );
        let (hub, service, client, mut events) = rig(source.clone(), rows, None).await;
        client
            .topics(["sessions.statusline".into()].into())
            .await
            .unwrap();
        let status = StatusLine {
            model_display: Some("fixture-model".into()),
            cost_usd: Some(41.72),
            ..Default::default()
        };
        let expected = serde_json::to_value(&status).unwrap();
        for id in ["unknown", "hidden", "s1"] {
            source
                .status
                .send(StatusLineUpdate {
                    session_id: id.into(),
                    cwd: None,
                    status_line: status.clone(),
                })
                .unwrap();
        }
        let event = next(&mut events).await;
        assert_eq!(event.topic, "sessions.statusline");
        assert_eq!(
            event.data.unwrap(),
            json!({"sessionId":"s1","statusLine":expected})
        );
        let rows = service.rows.read().unwrap().clone();
        assert!(!rows.contains_key("unknown"));
        assert_eq!(rows["s1"]["status_line"]["cost_usd"], 41.72);
        assert_eq!(rows["s1"]["statusLine"]["modelDisplay"], "fixture-model");
        assert_eq!(rows["hidden"]["mode"], "stopped");
        assert_eq!(source.delta.receiver_count(), 0);
        assert!(events.try_recv().is_err());
        drop(client);
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn lag_requires_new_ready_without_replaying_buffered_fragments() {
        let source = FixtureSource::new(
            1,
            vec![
                delta("s1", 1, "old-one"),
                delta("s1", 2, "old-two"),
                delta("s1", 3, "old-three"),
            ],
        );
        let (hub, _, client, mut events) = rig(source.clone(), shown(), None).await;
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        until(|| source.starts.load(Ordering::SeqCst) >= 2).await;
        source.delta.send(delta("s1", 100, "after gap")).unwrap();
        let mut ready = false;
        loop {
            let data = next(&mut events).await.data.unwrap();
            if data["ready"] == true {
                ready = true;
                continue;
            }
            assert!(ready, "delta preceded resync boundary");
            assert_eq!(data["seq"], 100);
            assert_eq!(data["reset"], false);
            break;
        }
        drop(client);
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
    /// A fragment that rebuilds the log (`reset`) and brings its own ready:
    /// the log starts over, so the ready stands at 0 in the NEW epoch, and
    /// a reader holding the old log at any sequence cannot mistake it.
    #[tokio::test]
    async fn a_reset_fragment_brings_a_ready_at_the_start_of_its_new_epoch() {
        let source = FixtureSource::new(8, vec![]);
        source.seqs.lock().unwrap().insert("s1".into(), 3);
        let (hub, service, client, mut events) = rig(source.clone(), shown(), None).await;
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        assert_eq!(
            next(&mut events).await.data.unwrap(),
            json!({"session_id":"s1","ready":true,"seq":3,"epoch":EPOCH})
        );
        // A hidden interval ended that ready; the log is then rebuilt, and
        // the engine answers for the rebuilt log from here on.
        source.epochs.lock().unwrap().insert("s1".into(), EPOCH + 7);
        end_ready(&service, "s1");
        let rebuilt = |text: &str| ConversationItem::AssistantText {
            text: text.into(),
            message_id: None,
            timestamp: None,
            error: None,
        };
        let _ = source.delta.send(ConversationDelta {
            session_id: "s1".into(),
            // The same count the old log stood at.
            seq: 3,
            epoch: EPOCH + 7,
            reset: true,
            items: vec![rebuilt("a"), rebuilt("b"), rebuilt("c")],
            reactions: None,
        });
        // The ready comes with the fragment (the log stood at 0) or from
        // the loop's own pass (the engine's answer, the rebuilt log whole):
        // in the new epoch either way, never the old log's.
        let ready = next(&mut events).await.data.unwrap();
        assert_eq!(ready["ready"], true);
        assert_eq!(ready["epoch"], EPOCH + 7);
        assert!(ready["seq"] == 0 || ready["seq"] == 3, "{ready}");
        let fragment = next(&mut events).await.data.unwrap();
        assert_eq!(fragment["reset"], true);
        assert_eq!(fragment["seq"], 3);
        assert_eq!(fragment["epoch"], EPOCH + 7);
        client.close();
        until(|| source.delta.receiver_count() == 0).await;
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
    /// What the ready a fragment brings names, by itself: just short of the
    /// fragment, or the start of a log the fragment rebuilds.
    #[test]
    fn a_fragments_ready_stands_just_before_it_or_at_the_start_of_a_rebuilt_log() {
        let mut fragment = delta("s1", 12, "one item");
        fragment.epoch = 40;
        fragment.reset = false;
        assert_eq!(stood_before(&fragment), (11, Some(40)));
        fragment.reset = true;
        assert_eq!(stood_before(&fragment), (0, Some(40)));
        // Never below zero, whatever a fragment claims.
        fragment.reset = false;
        fragment.seq = 0;
        assert_eq!(stood_before(&fragment), (0, Some(40)));
    }
    /// A lagged stream is invalidated and subscribed again: the ready that
    /// follows says where the engine's log stands NOW, in its epoch, so a
    /// reader whose own read ended short of it reads again for what the lag
    /// dropped.
    #[tokio::test]
    async fn the_ready_after_a_lag_names_where_the_log_stands_now() {
        let source = FixtureSource::new(
            1,
            vec![
                delta("s1", 1, "old-one"),
                delta("s1", 2, "old-two"),
                delta("s1", 3, "old-three"),
            ],
        );
        source.seqs.lock().unwrap().insert("s1".into(), 3);
        let (hub, _, client, mut events) = rig(source.clone(), shown(), None).await;
        client
            .topics(["sessions.conversation.s1".into()].into())
            .await
            .unwrap();
        until(|| source.starts.load(Ordering::SeqCst) >= 2).await;
        let mut readies = 0;
        // Every ready, before the lag was noticed or after it, stands at
        // the engine's answer: none is stamped from a dropped fragment.
        loop {
            let event = tokio::time::timeout(Duration::from_millis(400), events.recv()).await;
            let Ok(Ok(event)) = event else { break };
            let data = event.data.unwrap();
            if data["ready"] == true {
                assert_eq!(
                    data,
                    json!({"session_id":"s1","ready":true,"seq":3,"epoch":EPOCH})
                );
                readies += 1;
            }
        }
        assert!(readies >= 1, "the resubscribed stream announced itself");
        source.delta.send(delta("s1", 4, "after the lag")).unwrap();
        loop {
            let data = next(&mut events).await.data.unwrap();
            if data["ready"] == true {
                assert_eq!(data["epoch"], EPOCH);
                continue;
            }
            assert_eq!(
                (data["seq"].clone(), data["reset"].clone()),
                (json!(4), json!(false))
            );
            break;
        }
        drop(client);
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn upstream_layout_curates_hidden_history_and_new_visibility_gets_ready() {
        let source = FixtureSource::new(8, vec![]);
        let upstream = Arc::new(RwLock::new(json!({"version":1,"data":{"agents":[]}})));
        let rows = BTreeMap::from([(
            "s1".into(),
            json!({"session_id":"s1","mode":"stopped","updated_at":"2026-09-28T00:00:00Z"}),
        )]);
        let (hub, _, client, mut events) = rig(source.clone(), rows, Some(upstream.clone())).await;
        client
            .topics(
                [
                    "sessions.conversation.s1".into(),
                    "sessions.conversation.unknown".into(),
                ]
                .into(),
            )
            .await
            .unwrap();
        until(|| source.delta.receiver_count() == 1).await;
        source.delta.send(delta("s1", 1, "hidden")).unwrap();
        source.delta.send(delta("unknown", 1, "unknown")).unwrap();
        // Both were taken while the layout still hid them.
        until(|| source.delta.is_empty()).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(80), events.recv())
                .await
                .is_err()
        );
        *upstream.write().unwrap() = json!({"version":2,"data":{"agents":[{"sessionId":"s1"}]}});
        let ready = next(&mut events).await;
        assert_eq!(ready.data.unwrap(), json!({"session_id":"s1","ready":true}));
        source.delta.send(delta("s1", 2, "shown")).unwrap();
        assert_eq!(next(&mut events).await.data.unwrap()["seq"], 2);
        drop(client);
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
    }
}
