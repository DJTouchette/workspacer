//! What the session service asks of Fleet, owned here so Sessions does not
//! depend on Fleet's implementation (see `docs/architecture/domain-model.md`,
//! section 6). Fleet implements [`FleetHooks`] (`services::fleet::hooks`)
//! and the hub injects it through `services::Services::fleet_hooks`.
//!
//! Each port is optional, as each Fleet part is: a hub without a config
//! directory keeps no dispatch records and no replacement state, and one
//! without an engine has no wakes or workflow artifacts. A missing port means
//! the session service skips that step, exactly as it did when it held the
//! Fleet services directly.
use anyhow::Result;
use claudemon::{
    daemon::embedded::EmbeddedClient,
    session::{Delivery, MessageSender},
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// The Fleet side of a session's lifecycle, as Sessions sees it.
pub(crate) trait FleetHooks: Send + Sync {
    /// Dispatch records: the task history of dispatched workers.
    fn task_history(&self) -> Option<Arc<dyn TaskHistory>>;
    /// Wakes: completion and idle deliveries to a session's manager.
    fn wakes(&self) -> Option<Arc<dyn WakeObserver>>;
    /// Manager replacement: lineage guards and where a message goes now.
    fn lineage(&self) -> Option<Arc<dyn ManagerLineage>>;
    /// Workflow artifacts merged into a session's row.
    fn workflow_artifacts(&self) -> Option<Arc<dyn WorkflowRows>>;
    /// The header an agent-to-agent message carries, naming its sender.
    fn sender_header(&self, from: &str, label: &str) -> String;
    /// Sessions is up: what Fleet sends to a session goes through `send`.
    fn attach_send(&self, send: HubSend) {
        let _ = send;
    }
    /// The Lookout: the hub's fleet event log and the one Lookout session.
    fn lookout(&self) -> Option<Arc<dyn LookoutObserver>> {
        None
    }
}

/// What became of a message the hub itself sent.
pub(crate) enum HubSent {
    Delivered,
    /// Definitely not delivered: it can be sent again.
    Refused(anyhow::Error),
    /// May have arrived: never repeated automatically.
    Uncertain(anyhow::Error),
}

/// Sends the hub's own message (session id, text) the way
/// `sessions.sendMessage` does, resuming a session paused for idleness.
pub(crate) type HubSend = Arc<dyn Fn(String, String) -> BoxFuture<'static, HubSent> + Send + Sync>;

/// The sidebar rows the session projection does not hold, read on demand.
pub(crate) type RetainedRows = Arc<dyn Fn() -> Vec<Value> + Send + Sync>;

/// What the Lookout learns from Sessions: every local row (never a Peer's),
/// the user's triage decisions and the hub's resurfacing, hidden sessions,
/// and the user's own messages to the Lookout session. Every call may block
/// (it persists), so callers run it off the async runtime.
pub(crate) trait LookoutObserver: Send + Sync {
    /// One observed local row, and its lineage root (the session itself for
    /// a root), as triage walks the ancestry.
    fn observe(&self, row: &Value, root: &str);
    /// A row read at startup: remembered, never logged.
    fn learn(&self, row: &Value);
    /// Where to read the sidebar rows the projection does not hold (stopped
    /// sessions read from the engine's history), as `sessions.snapshots`
    /// lists them.
    fn attach_retained(&self, rows: RetainedRows) {
        let _ = rows;
    }
    /// A triage change to `id` (in the lineage of `root`): `resurfaced` when
    /// the hub brought it back, otherwise the `action` (`pin`, `unpin`,
    /// `later`, `done`, `restore`) of `by_session` (the Lookout's session
    /// when it made the change through `lookout.triage`, `None` for the
    /// user), with the `reason` it gave.
    fn triaged(
        &self,
        id: &str,
        root: &str,
        action: &str,
        resurfaced: bool,
        by_session: Option<&str>,
        reason: Option<&str>,
    );
    /// One bulk triage call (`sessionTriage.doneMany` / `.restoreMany`)
    /// applied `action` to these lineage roots: logged as one event.
    fn triaged_many(&self, action: &str, roots: &[String]) {
        let _ = (action, roots);
    }
    /// The lineage root triage keys `id` under, given the root its ancestry
    /// walk found: the Lookout's own session is never one (`None` for the
    /// Lookout itself; a session under it is its own root).
    fn lineage_root(&self, id: &str, walked: &str) -> Option<String> {
        let _ = id;
        Some(walked.to_owned())
    }
    /// Sessions hidden (archived) or forgotten.
    fn forget(&self, ids: &[String]);
    /// How the Lookout stands, as `lookout.status` answers; null when unknown.
    fn status(&self) -> Value {
        Value::Null
    }
    /// Whether `id` is one of the Lookout's conversations: the current one
    /// or any a reset replaced (resumed or not). A Peer reaches them only
    /// through `lookout.tell`.
    fn is_conversation(&self, id: &str) -> bool {
        let _ = id;
        false
    }
    /// Whether `id` is one of the Lookout's conversations but not the
    /// current one.
    fn is_former(&self, id: &str) -> bool {
        let _ = id;
        false
    }
    /// The session of `row`, not the user, sends `text` to the Lookout. An
    /// error says why it was not taken.
    fn agent_message(&self, row: &Value, text: &str) -> Result<()> {
        let _ = (row, text);
        anyhow::bail!("this hub has no assistant")
    }
    /// The user (not an agent, not the hub) sends `text` to `target`. When
    /// `target` is the Lookout, returns the text to deliver (with what
    /// happened since it last looked prefixed) and the event seq it shows.
    /// Nothing is marked read until [`LookoutObserver::delivered`].
    fn user_message(&self, target: &str, text: &str) -> Option<LookoutDelivery>;
    /// The send of a [`LookoutObserver::user_message`] succeeded: the
    /// Lookout has seen up to `seq`, and the user wrote `text` (their own
    /// words, without what the hub put before them) to it.
    fn delivered(&self, target: &str, seq: i64, text: &str);
    /// Whether the messages of session `id` can carry reactions: the one gate
    /// for `sessions.react`. Off unless Fleet says otherwise.
    fn takes_reactions(&self, id: &str) -> bool {
        let _ = id;
        false
    }
    /// The user left, changed or took back a reaction on a message of a
    /// session that takes them. It starts no turn: the agent is told with
    /// the user's next message.
    fn reacted(&self, reaction: UserReaction) {
        let _ = reaction;
    }
    /// Before the user's (not an agent's, not a Peer's) message to `target`
    /// is sent: where it goes. For one of the Lookout's conversations this
    /// waits for a reset in progress; a message to a former Lookout
    /// conversation goes to the current one, and one to the current
    /// Lookout, when its conversation must start afresh (idle past
    /// `agents.lookout.freshAfterIdleHours`, or its folder changed), goes
    /// to the fresh conversation this starts. Keep the route until the send
    /// is done: a reset waits for it. An error: where the message would go
    /// is not known, so it is not sent at all.
    fn route_user_message(
        &self,
        target: &str,
    ) -> futures_util::future::BoxFuture<'static, anyhow::Result<LookoutRoute>> {
        let _ = target;
        Box::pin(async { Ok(LookoutRoute::default()) })
    }
}

/// The user's reaction to one message, as it now stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserReaction {
    pub message_id: String,
    /// The message itself, and when it was written.
    pub text: String,
    pub at: Option<i64>,
    /// `None`: taken back.
    pub emoji: Option<String>,
    /// What it replaces.
    pub previous: Option<String>,
}

/// Where the user's message goes ([`LookoutObserver::route_user_message`]).
#[derive(Default)]
pub(crate) struct LookoutRoute {
    /// The session to send it to instead of the one named, if another.
    pub target: Option<String>,
    /// Held until the send is done (a reset waits for it).
    pub hold: Option<Box<dyn std::any::Any + Send + Sync>>,
}

/// The user's message to the Lookout, as it is to be delivered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LookoutDelivery {
    pub text: String,
    pub seq: i64,
}

/// Dispatch records observe every projected row. Both calls block (fsync).
pub(crate) trait TaskHistory: Send + Sync {
    fn observe_batch(&self, rows: &[Value]) -> Result<()>;
    /// A manual reparent moves `from`'s records to `to`.
    fn adopt(&self, from: &str, to: &str) -> Result<()>;
    /// `to` continues `from` in another provider: what `from` owns and what
    /// it was dispatched to do are `to`'s now.
    fn continue_as(&self, from: &str, to: &str) -> Result<()>;
}

/// Wakes watch the rows Sessions publishes.
pub(crate) trait WakeObserver: Send + Sync {
    /// Seed from the first projection without delivering anything.
    fn prime(&self, rows: &[Value]);
    /// `id` worked since its last observed row, whatever its next one says: a
    /// turn can start and end between two reads of the projection.
    fn worked(&self, id: &str);
    fn observe(&self, row: &Value, now_ms: i64);
    fn forget(&self, id: &str);
    /// Before `forget`: `id` is closed, or goes on as `switched`. A hub that
    /// dispatched it here is told so.
    fn report_leaving<'a>(
        &'a self,
        _id: &'a str,
        _switched: Option<&'a str>,
    ) -> futures_util::future::BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    /// `author`, which the assistant of a linked machine started here, writes
    /// to `to`. `false`: that is not that assistant.
    fn tell_assistant<'a>(
        &'a self,
        _author: &'a str,
        _to: &'a str,
        _text: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    /// `id` is about to be stopped, by the user or (`false`) by an agent.
    fn stopping(&self, _id: &str, _by_user: bool) {}
    /// `from` is over because its work goes on as the session of `row`.
    fn continued(&self, from: &str, _row: &Value) {
        self.forget(from);
    }
    /// How the children of `id` stand, when the closing app left some of
    /// their work untold: put before the user's next message to it, whose
    /// outcome [`WakeObserver::children_told`] reports.
    fn children_note(&self, _id: &str) -> Option<String> {
        None
    }
    fn children_told(&self, _id: &str, _delivered: bool) {}
}

/// Held while a manual lineage edit (close, reparent) runs.
pub(crate) type LineageGuard = Box<dyn std::any::Any + Send>;

/// Manager replacement state and its tracked message delivery.
pub(crate) trait ManagerLineage: Send + Sync {
    /// Refuse, or hold off, replacement operations on `ids` while the guard
    /// lives.
    fn manual_admission(&self, ids: &[&str]) -> Result<LineageGuard>;
    /// Record a manual reparent before lifecycle persistence is awaited.
    fn note_manual_reparent(
        &self,
        from: &str,
        to: &str,
        workers: &[String],
        successor: Value,
    ) -> Result<()>;
    /// The session a message to `id` reaches now (its successor, if any).
    fn wake_target(&self, id: &str) -> Result<String>;
    /// Send through the replacement-aware tracker, which may hold the
    /// message for a successor. `Err` means its own bookkeeping failed around
    /// the send, so the message may have gone out.
    #[allow(clippy::too_many_arguments)]
    fn send<'a>(
        &'a self,
        engine: &'a EmbeddedClient,
        target: &'a str,
        text: &'a str,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<&'a str>,
        images: &'a [String],
    ) -> BoxFuture<'a, Result<TrackedSend>>;
}

/// What became of one tracked send.
pub(crate) enum TrackedSend {
    /// Accepted (or durably held): the `sessions.sendMessage` wire result.
    Accepted(Value),
    /// Definitely not delivered: the engine's HTTP status and its words.
    Rejected(u16, String),
    /// May have been delivered; never replayed automatically.
    Uncertain(String),
}

/// Where workflow artifact scans deliver a row update: session id, the
/// identity the scan saw, the update, and events to publish after it.
pub(crate) type WorkflowSink =
    Arc<dyn Fn(String, Value, Value, Vec<Value>) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Workflow artifacts projected onto session rows.
pub(crate) trait WorkflowRows: Send + Sync {
    fn enrich(&self, row: Value) -> Value;
    /// What a scan was keyed on; an update for another identity is stale.
    fn identity(&self, row: &Value) -> Value;
    /// Merge a scan's update into the current row.
    fn merge(&self, row: Value, update: &Value) -> Value;
    fn set_sink(&self, sink: WorkflowSink);
}
