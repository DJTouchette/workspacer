//! Daemon-owned conversation parsing.
//!
//! Tails each session's JSONL transcript incrementally (byte offset + partial
//! line carry) and broadcasts structured `ConversationDelta`s, so clients
//! (the hub republishes them as `sessions.conversation.<id>` for native and
//! the phone) render the conversation without ever re-reading or re-parsing
//! the transcript themselves.
//!
//! This is the *content* channel. Hooks remain the *control* channel (mode,
//! approvals, questions); the statusLine stream remains the telemetry channel.

mod decisions;
mod head;
mod idle;
mod reactions;
mod replay;
mod rows;
mod tail;
mod tasks;
#[cfg(test)]
pub(crate) mod tests;

use std::sync::Arc;

use dashmap::DashMap;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

use super::launch_preamble::Preambles;
use super::state::PlanStep;

pub use decisions::{DecidedQuestion, Decision, Outcome, Subject};
pub use idle::{idle_name, stamp as replay_stamp, RowFacts};
pub use reactions::{Message, Reacted, Reaction, ReactionList, Reactor, Refused, WireReaction};
pub(crate) use replay::{cached_replay, remember_replay, REPLAY_TAIL_BYTES};
pub use replay::{
    items_before_user, replay_transcript, replay_transcript_before, replay_transcript_plan,
    replay_transcript_shared, transcript_parent_of, Replay, ReplayedLog,
};
pub(crate) use rows::compaction_item;
pub use rows::{items_from_row, plan_from_row, ApiErrorMarking};
/// A replayed file's (path, length, mtime).
pub type ReplayKeyOf = replay::ReplayKey;
pub use tail::spawn_tailer;
pub use tasks::TaskFold;

const CONV_BROADCAST_CAPACITY: usize = 1024;
/// Cap on the conversation items retained in memory per session. A live
/// session's `items` vec is its biggest allocation; without a bound a single
/// pathologically long session (thousands of tool calls) grows it without limit
/// for the daemon's life — a slow memory leak. 5000 comfortably covers a very
/// long session (even a heavy day rarely exceeds a few hundred tool calls +
/// messages) while capping the worst case. Oldest items drain first (front-drop,
/// like `OutputBuffer`'s byte ring in `session/store.rs`); `seq` keeps counting
/// the true total so gap detection / resync stay correct — a late joiner
/// adopting the snapshot simply gets the most-recent window.
const MAX_CONVERSATION_ITEMS: usize = 5000;
/// How far back from the newest item the dedupe lookups
/// ([`ConversationStore::has_reasoning`], [`ConversationStore::compacted_this_turn`])
/// look. A completed item lands within a turn of its deltas.
const RECENT_SCAN: usize = 200;

/// A bounded tail of one session's log; see [`ConversationStore::snapshot_window`].
#[derive(Debug, Clone)]
pub struct ConversationWindow {
    pub seq: u64,
    /// The log's [`LogEpoch`]; `None` for a read-only replay, which is no
    /// live log and has no sequence space a stream continues.
    pub epoch: Option<u64>,
    pub first_seq: u64,
    /// Sequence of `items[0]`; `None` when the window is empty.
    pub window_first_seq: Option<u64>,
    pub items: Vec<ConversationItem>,
    /// Each item's identity, parallel to `items`: the sequence it was first
    /// pushed at, kept when later fragments fold into it. See
    /// [`TailLog::item_ids`].
    pub item_ids: Vec<u64>,
}

/// One structured event parsed out of the transcript, in timeline order.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConversationItem {
    UserMessage {
        text: String,
        /// The provider's own id for this user message, when it has one a
        /// later control can name: Claude's message uuid (the stream driver
        /// stamps it on every frame it sends; transcript rows carry it), which
        /// is what `rewind_files` and `--resume-session-at` take. Omitted when
        /// unknown, so older clients never see the field.
        #[serde(skip_serializing_if = "Option::is_none")]
        uuid: Option<String>,
        /// The uuid its delivery receipts name it by, when `uuid` cannot
        /// (a message steered into a running turn).
        #[serde(skip_serializing_if = "Option::is_none")]
        receipt_uuid: Option<String>,
        /// What a reaction names this message by (see [`reactions`]): the
        /// uuid above, or one the engine gave it. Set as it enters a log.
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    AssistantText {
        text: String,
        /// What a reaction names this message by (see [`reactions`]): the
        /// provider's own message id, the same in the stream and in its
        /// transcript, or one the engine gave it. Absent on an error the
        /// driver put here. Text with another id is another message.
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    /// Assistant text that also asks the user questions WITHOUT blocking the
    /// turn — Codex's `request_user_input_async` (an `agentMessage` item with
    /// `delivery: "async"` and `questions`). Serialized under the SAME kind as
    /// [`Self::AssistantText`] so a client that knows nothing of `questions`
    /// still renders `text` (Codex pre-renders the questions and their
    /// options into it). The user answers with an ordinary message; `item_id`
    /// is the Codex item the answer refers to.
    ///
    /// Its own variant, not two more fields on `AssistantText`, so streamed
    /// text can never coalesce into it (or it into streamed text) and drop the
    /// questions — the conversation store only folds `AssistantText` runs.
    #[serde(rename = "assistant_text")]
    AssistantQuestions {
        text: String,
        questions: Vec<AsyncQuestion>,
        /// Always true: marks the questions as non-blocking.
        #[serde(rename = "async")]
        is_async: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    /// A notice from the driver itself (not the agent) — e.g. that an MCP
    /// server asked for input Workspacer cannot show. Same `assistant_text`
    /// kind so any client renders it, flagged `notice: true` so a client that
    /// coalesces streamed text keeps it a message of its own.
    #[serde(rename = "assistant_text")]
    AssistantNotice {
        text: String,
        /// Always true.
        notice: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    /// The agent's current plan / checklist (Claude's `TodoWrite`, Codex's
    /// `update_plan`). Last-write-wins full replacement — clients keep the
    /// newest one they see. Fields inlined (not the shared `Plan` struct) so the
    /// serialized shape is unambiguous: `{ kind: "plan", steps: [...],
    /// updatedAt?: <rfc3339> }`.
    Plan {
        steps: Vec<PlanStep>,
        #[serde(rename = "updatedAt", skip_serializing_if = "Option::is_none")]
        updated_at: Option<String>,
    },
    /// A slash-command run. Claude Code echoes the invocation into the
    /// transcript as `<command-name>/foo</command-name>` (+ optional
    /// `<command-args>`); the stream driver also emits one directly when the
    /// user's sent text names a known command. `name` is stored without the
    /// leading slash. Clients render this as a command card, not a user bubble.
    SlashCommand {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        args: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    /// The model's reasoning, as far as the provider shows it: Claude's
    /// thinking blocks (`thinking_delta`s; redacted or signature-only blocks
    /// carry no text and produce nothing) and Codex's reasoning summaries
    /// (raw reasoning content only when no summary exists). Never merged into
    /// `assistant_text`.
    ///
    /// Streams as FRAGMENTS: every item with the same `item_id` appends to
    /// the one before it, the way consecutive `assistant_text` items do. The
    /// retained log folds a fragment into a trailing item with the same id,
    /// so a snapshot normally holds one item per reasoning block. Clients
    /// that do not know the kind ignore it.
    Reasoning {
        item_id: String,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    /// The user switched the session's model, context window or thinking
    /// level here (`POST /sessions/:id/model`, once the provider accepted
    /// it): the daemon's own marker, not the agent's. Each field is what the
    /// switch set; an absent one was left as it was. Clients that do not know
    /// the kind ignore it.
    ModelSwitch {
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        context_window: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    /// A pending request was settled here: the engine's own record, not the
    /// agent's (see [`decisions`]). Clients that do not know the kind ignore
    /// it.
    Decision(Decision),
    /// The provider compacted the conversation here: everything before this
    /// item was summarized out of the model's context. `trigger` is
    /// `"manual"` or `"auto"` when the provider says (Claude does; Codex does
    /// not); token counts are the context size before/after when reported.
    Compaction {
        #[serde(skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pre_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        post_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    /// Local output of a slash command (`<local-command-stdout>` /
    /// `-stderr>` rows), ANSI-stripped. Arrives separately from the
    /// invocation; clients attach it to the nearest preceding SlashCommand
    /// (mirroring how ToolResult joins ToolUse).
    CommandOutput {
        output: String,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
}

/// One non-blocking question inside [`ConversationItem::AssistantQuestions`]
/// (Codex `AsyncUserInputQuestion`). `options` is empty for a free-text
/// question; the user may always answer in their own words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AsyncQuestion {
    pub title: String,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationDelta {
    pub session_id: String,
    /// Per-session sequence of the *last* item in this delta (1-based, counts
    /// items since the log was (re)built). Clients detect gaps by checking
    /// `seq == last_seq + items.len()` and resync from the snapshot endpoint.
    pub seq: u64,
    /// Which sequence space `seq` counts in: see [`LogEpoch`].
    pub epoch: u64,
    /// True when the log was rebuilt from scratch (transcript replaced or
    /// truncated). Clients must discard prior state and adopt `items` wholesale.
    pub reset: bool,
    pub items: Vec<ConversationItem>,
    /// The session's reactions, when this delta tells of a change to them: it
    /// then carries no items and `seq` stands where it stood.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactions: Option<ReactionList>,
}

/// One life of a log's sequence space. `seq` restarts whenever a log is
/// rebuilt (a transcript replaced, a Codex revert, a session forgotten and
/// seen again), so two readers holding the same `seq` agree on what the log
/// holds only when they also hold the same epoch. Within one epoch the log
/// only grows, and every change advances `seq`.
///
/// Unique across logs and across engine restarts: a counter that starts at
/// this process's start time in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogEpoch(u64);

impl Default for LogEpoch {
    fn default() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: std::sync::LazyLock<AtomicU64> = std::sync::LazyLock::new(|| {
            let started = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |since| since.as_micros() as u64);
            AtomicU64::new(started.max(1))
        });
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Default)]
struct TailLog {
    path: String,
    offset: u64,
    /// Bytes after the last newline — kept as raw bytes so a UTF-8 sequence
    /// split across reads survives intact.
    partial: Vec<u8>,
    items: Vec<ConversationItem>,
    seq: u64,
    /// The sequence space `seq` currently counts in; new with every rebuild.
    epoch: LogEpoch,
    /// The sequence each retained item carries — parallel to `items`.
    ///
    /// `seq` counts everything ever pushed, including fragments coalesced into
    /// an existing item and items since evicted, so the first item's sequence is
    /// NOT `seq - items.len() + 1`. Stream providers emit one item per token
    /// chunk and `try_coalesce_assistant_text` folds them, which makes the two
    /// counts diverge by hundreds inside a single turn. Consumers that
    /// reconstructed the window from the item count therefore looked far to the
    /// right of the real one: `?since=` returned the whole retained
    /// conversation on every poll, and the TUI's snapshot/delta continuity check
    /// could never agree, leaving it refetching a snapshot per delta forever.
    ///
    /// A coalesced fragment updates its item's entry, so an item counts as new
    /// for any `since` before the last fragment folded into it — which is what a
    /// client polling mid-stream needs.
    item_seqs: Vec<u64>,
    /// Each retained item's identity — parallel to `items`: the sequence it
    /// was first pushed at. Unlike [`Self::item_seqs`] a coalesced fragment
    /// never moves it, so a reader can key per-item state (an expanded card,
    /// an answer's anchor) on it across reads, wider or narrower, however
    /// many fragments were folded in between. Unique within one [`LogEpoch`]
    /// only: a rebuild numbers from 1 again.
    item_ids: Vec<u64>,
    history_truncated: bool,
    /// Folded TaskCreate/TaskUpdate state — the task-tool counterpart of the
    /// TodoWrite plan, carried across batches because task edits are
    /// incremental (unlike TodoWrite's full rewrites).
    tasks: TaskFold,
    /// The tailer's place in the rows, to tell a message written twice.
    rows: rows::RowReader,
    main_backlog: bool,
    /// When this session's sub-agent transcripts were last looked over for
    /// their cards.
    children_scanned_at: Option<std::time::Instant>,
}

impl TailLog {
    /// Append items to the in-memory log, enforcing [`MAX_CONVERSATION_ITEMS`]
    /// by draining the oldest. Preserves ordering and the newest items. Note it
    /// does NOT touch `seq`: the caller bumps that by the number of items pushed
    /// so it stays a true running count even as older items are dropped.
    /// Append items, stamping each with its own sequence, and evict from the
    /// front past the cap. `first_of` is the sequence of the first appended item.
    fn extend_bounded(&mut self, new: impl IntoIterator<Item = ConversationItem>, first_of: u64) {
        let before = self.items.len();
        self.items.extend(new);
        for i in 0..(self.items.len() - before) {
            self.item_seqs.push(first_of + i as u64);
            self.item_ids.push(first_of + i as u64);
        }
        if self.items.len() > MAX_CONVERSATION_ITEMS {
            self.history_truncated = true;
            let overflow = self.items.len() - MAX_CONVERSATION_ITEMS;
            self.items.drain(0..overflow);
            self.item_seqs.drain(0..overflow);
            self.item_ids.drain(0..overflow);
        }
    }

    /// Start the log over: a resume re-tails from a new transcript path, so the
    /// previous life's items are void.
    ///
    /// `item_seqs` must go with `items`. Clearing one without the other leaves
    /// `first_seq()` reporting a sequence from the previous life — larger than
    /// the `seq` we just restarted at, which is incoherent. `items_skip` then
    /// saturates to zero and `?since=` hands back the whole retained window on
    /// every poll: the exact symptom the per-item sequences exist to remove.
    /// `extend_bounded` drains both vectors equally, so the skew never heals.
    fn reset_log(&mut self) {
        self.items.clear();
        self.item_seqs.clear();
        self.item_ids.clear();
        self.seq = 0;
        self.epoch = LogEpoch::default();
        self.history_truncated = false;
        // Another transcript has other children.
        self.children_scanned_at = None;
    }

    /// The sequence of the first retained item, or `seq` when nothing is
    /// retained. Never derived from the item count — see [`TailLog::item_seqs`].
    fn first_seq(&self) -> u64 {
        self.item_seqs.first().copied().unwrap_or(self.seq)
    }

    /// Fold a streamed assistant-text delta into the trailing item when the log
    /// already ends in assistant text. Returns whether it was absorbed.
    ///
    /// Stream-transport providers emit one item per *token chunk*, so without
    /// this a single ordinary reply becomes hundreds of `AssistantText`
    /// entries. [`MAX_CONVERSATION_ITEMS`] is sized in messages — "a heavy day
    /// rarely exceeds a few hundred tool calls + messages" — so counting
    /// fragments instead makes it start evicting the front of the conversation
    /// partway through a single long turn. A client resyncing from
    /// `/conversation` would then adopt a history whose beginning (the user's
    /// original prompt, the early tool calls) is already gone, starting
    /// mid-sentence inside a recent reply.
    ///
    /// Only contiguous text of one message merges: a tool use or a user message
    /// landing between two chunks ends the run, which is the turn boundary.
    /// Timestamps keep the first chunk's — when the message started.
    ///
    /// Reasoning fragments fold the same way, but only into a trailing
    /// reasoning item with the SAME `item_id`, so two thinking blocks stay two.
    fn try_coalesce_assistant_text(&mut self, item: &ConversationItem) -> bool {
        match (item, self.items.last_mut()) {
            (
                ConversationItem::AssistantText {
                    text, message_id, ..
                },
                Some(ConversationItem::AssistantText {
                    text: prev,
                    message_id: prev_id,
                    ..
                }),
            ) if message_id == prev_id => {
                prev.push_str(text);
                true
            }
            (
                ConversationItem::Reasoning { item_id, text, .. },
                Some(ConversationItem::Reasoning {
                    item_id: prev_id,
                    text: prev,
                    ..
                }),
            ) if item_id == prev_id => {
                prev.push_str(text);
                true
            }
            _ => false,
        }
    }
}

/// Stores a decision made on a session.
type KeepDecision = Box<dyn Fn(&str, &Decision) + Send + Sync>;

/// Shared handle: the tailer task writes, API handlers read/subscribe.
#[derive(Clone)]
pub struct ConversationStore {
    logs: Arc<DashMap<String, TailLog>>,
    tx: broadcast::Sender<ConversationDelta>,
    /// Sessions whose transcript the tailer has not found yet, and when it may
    /// next look through every project folder (see [`tail`]).
    searches: Arc<DashMap<String, tail::Search>>,
    /// Per session, the launch preambles its user messages may carry: every
    /// item that enters a log loses them (see [`super::launch_preamble`]).
    preambles: Arc<DashMap<String, Preambles>>,
    /// Per session, what was decided on its pending requests, so a log that
    /// starts over from the provider's transcript gets them back.
    decisions: Arc<DashMap<String, Vec<Decision>>>,
    /// See [`Self::set_decision_store`].
    decision_store: Arc<std::sync::OnceLock<KeepDecision>>,
    /// Per session, the reactions on its messages: all the store holds, so
    /// they are known for a session with no live log too.
    reactions: Arc<DashMap<String, Vec<Reaction>>>,
    /// Per session, the message its provider is writing, where it says.
    writing: Arc<DashMap<String, String>>,
    /// The file each session's last read with no live log replayed, for the
    /// name a `ready` gives it (see [`Self::idle_epoch`]). Bounded.
    idle: idle::IdleMemo,
}

impl ConversationStore {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(CONV_BROADCAST_CAPACITY);
        Self {
            logs: Arc::new(DashMap::new()),
            tx,
            searches: Arc::new(DashMap::new()),
            preambles: Arc::new(DashMap::new()),
            decisions: Arc::new(DashMap::new()),
            decision_store: Default::default(),
            reactions: Arc::new(DashMap::new()),
            writing: Arc::new(DashMap::new()),
            idle: idle::IdleMemo::default(),
        }
    }

    /// The name of what a conversation read of `session_id` would serve now
    /// with no live log, or `None` when it has a live log or the engine
    /// cannot say. Equal to the `idle_epoch` of an earlier (or later) such
    /// read only when the row facts and the replayed file's (path, length,
    /// mtime) are the same, so when that read served what one now would; a
    /// log that begins afterwards arrives as its first, `reset`, delta. See
    /// the `idle` module.
    ///
    /// Only a session a read has replayed a file for can be named: the memo
    /// holds that file's path, never the choice a read would make.
    pub fn idle_epoch(&self, store: &super::SessionStore, session_id: &str) -> Option<u64> {
        if self.logs.contains_key(session_id) {
            return None;
        }
        let facts = RowFacts::of(store, session_id);
        let path = self.idle.path(session_id)?;
        let source = idle::stamp(std::path::Path::new(&path))?;
        // A log that began after the check above makes this name moot: the
        // ready then reports that log, and its first fragment follows.
        Some(idle_name(session_id, &facts, &source))
    }

    #[cfg(test)]
    pub(crate) fn idle_memo_len(&self) -> usize {
        self.idle.len()
    }

    /// A read with no live log served a replay of `source` with the row as
    /// `facts`: remember the file for the `ready`, and name the reply.
    pub fn note_replayed(
        &self,
        session_id: &str,
        facts: &RowFacts,
        source: &replay::ReplayKey,
    ) -> u64 {
        self.idle.note(session_id, &source.0);
        idle_name(session_id, facts, source)
    }

    /// What `session_id`'s driver was handed to prepend (and the fork sources
    /// its transcript copies), so its replayed user messages show only what
    /// the user typed. Set before the driver starts.
    pub fn set_launch_preambles(&self, session_id: &str, preambles: Preambles) {
        if preambles.is_empty() {
            self.preambles.remove(session_id);
        } else {
            self.preambles.insert(session_id.to_string(), preambles);
        }
    }

    /// The preambles set for `session_id`, if any.
    pub fn launch_preambles(&self, session_id: &str) -> Option<Preambles> {
        self.preambles.get(session_id).map(|known| known.clone())
    }

    /// Take the launch preamble off every user message in `items`: the exact
    /// recorded prefixes, else the guarded header for this session id.
    fn strip_launch_preambles(&self, session_id: &str, items: &mut [ConversationItem]) {
        if !items
            .iter()
            .any(|item| matches!(item, ConversationItem::UserMessage { .. }))
        {
            return;
        }
        match self.preambles.get(session_id) {
            Some(known) => known.strip_items(session_id, items),
            None => Preambles::default().strip_items(session_id, items),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ConversationDelta> {
        self.tx.subscribe()
    }

    /// Full parsed history + current seq for one session (for clients joining
    /// mid-session or recovering from a missed delta).
    pub fn snapshot(&self, session_id: &str) -> Option<(u64, Vec<ConversationItem>)> {
        self.logs.get(session_id).map(|l| (l.seq, l.items.clone()))
    }

    /// The agent's last message, when nothing but its own notes came after the
    /// last thing the user said.
    pub fn last_reply(&self, session_id: &str) -> Option<String> {
        let log = self.logs.get(session_id)?;
        log.items
            .iter()
            .rev()
            .take_while(|item| !matches!(item, ConversationItem::UserMessage { .. }))
            .find_map(|item| match item {
                ConversationItem::AssistantText { text, .. } if !text.trim().is_empty() => {
                    Some(text.clone())
                }
                _ => None,
            })
    }

    /// Whether a tool call of the running turn has no result yet. A message
    /// may have been steered into the turn while its tool ran, so the look
    /// goes on past one, up to the last thing the agent said before it.
    pub fn tool_running(&self, session_id: &str) -> bool {
        let Some(log) = self.logs.get(session_id) else {
            return false;
        };
        let mut answered = std::collections::HashSet::new();
        let mut steered = false;
        for item in log.items.iter().rev() {
            match item {
                ConversationItem::UserMessage { .. } => steered = true,
                ConversationItem::AssistantText { .. } if steered => return false,
                ConversationItem::ToolResult { tool_use_id, .. } => {
                    answered.insert(tool_use_id.as_str());
                }
                ConversationItem::ToolUse { id, .. } if !answered.contains(id.as_str()) => {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Whether the bounded log already let go of this session's oldest items.
    pub fn history_truncated(&self, session_id: &str) -> bool {
        self.logs
            .get(session_id)
            .is_some_and(|l| l.history_truncated)
    }

    /// Like [`snapshot`], plus the sequence of the first retained item — the
    /// number a caller needs to place the window, and which cannot be derived
    /// from the item count. See [`TailLog::first_seq`].
    pub fn snapshot_windowed(&self, session_id: &str) -> Option<(u64, u64, Vec<ConversationItem>)> {
        self.logs
            .get(session_id)
            .map(|l| (l.seq, l.first_seq(), l.items.clone()))
    }

    /// The newest `limit` items (after `since`, when given), plus the sequence
    /// of the first returned item so a client can tell whether older retained
    /// items remain. Only the returned items are cloned. `None` limit returns
    /// every matching item.
    /// `since` filters by each item's last update sequence: coalesced assistant
    /// text advances its sequence without adding an item, so array positions
    /// cannot be used as cursors.
    /// `before` ends the window just short of that sequence: a client pages
    /// back by passing the `window_first_seq` it holds, and gets the `limit`
    /// items that precede it, each exactly once. (Only the newest item is
    /// ever coalesced, so the sequence of a window's first item is stable.)
    pub fn snapshot_window(
        &self,
        session_id: &str,
        since: Option<u64>,
        before: Option<u64>,
        limit: Option<usize>,
    ) -> Option<ConversationWindow> {
        self.logs.get(session_id).map(|l| {
            let end = before.map_or(l.items.len(), |before| {
                l.item_seqs.partition_point(|seq| *seq < before)
            });
            let start = since.map_or(0, |since| l.item_seqs.partition_point(|seq| *seq <= since));
            let start = match limit {
                Some(limit) => start.max(end.saturating_sub(limit)),
                None => start,
            }
            .min(end);
            ConversationWindow {
                seq: l.seq,
                epoch: Some(l.epoch.0),
                first_seq: l.first_seq(),
                window_first_seq: (start < end).then(|| l.item_seqs[start]),
                items: l.items[start..end].to_vec(),
                item_ids: l.item_ids[start..end].to_vec(),
            }
        })
    }

    /// Project under the log lock: never clone arbitrary tool inputs/results.
    pub fn summary_source(&self, session_id: &str) -> super::summary_source::SummarySource {
        match self.logs.get(session_id) {
            Some(l) => super::summary_source::project(
                session_id,
                l.seq,
                l.first_seq(),
                l.history_truncated,
                l.items.iter().zip(l.item_seqs.iter().copied()),
            ),
            None => super::summary_source::project(session_id, 0, 0, false, std::iter::empty()),
        }
    }

    /// Whether the retained log already holds reasoning for `item_id`, so a
    /// provider's completed reasoning item does not repeat what its deltas
    /// already streamed.
    pub fn has_reasoning(&self, session_id: &str, item_id: &str) -> bool {
        self.logs.get(session_id).is_some_and(|l| {
            l.items.iter().rev().take(RECENT_SCAN).any(
                |i| matches!(i, ConversationItem::Reasoning { item_id: id, .. } if id == item_id),
            )
        })
    }

    /// Whether a compaction boundary was recorded since the latest user
    /// message, so a provider that reports one compaction twice (Codex's
    /// deprecated `thread/compacted` beside its `contextCompaction` item)
    /// leaves a single boundary.
    pub fn compacted_this_turn(&self, session_id: &str) -> bool {
        self.logs.get(session_id).is_some_and(|l| {
            l.items
                .iter()
                .rev()
                .take(RECENT_SCAN)
                .take_while(|i| !matches!(i, ConversationItem::UserMessage { .. }))
                .any(|i| matches!(i, ConversationItem::Compaction { .. }))
        })
    }

    /// The sequence of the last item pushed to `session_id`'s live log; 0
    /// when it has none. Every later push is broadcast with a higher one.
    pub fn seq(&self, session_id: &str) -> u64 {
        self.logs.get(session_id).map_or(0, |log| log.seq)
    }

    /// Where a session's live log stands: the sequence of its last item and
    /// the epoch that sequence counts in. `None` with no live log.
    pub fn position(&self, session_id: &str) -> Option<(u64, u64)> {
        self.logs.get(session_id).map(|log| (log.seq, log.epoch.0))
    }

    pub fn has_conversation(&self, session_id: &str) -> bool {
        self.logs
            .get(session_id)
            .is_some_and(|l| !l.items.is_empty())
    }

    /// Append items for a *managed* session — one not backed by a transcript
    /// file (e.g. the OpenCode / Codex adapters drive their conversation from a
    /// live event stream). Maintains the same per-session seq + broadcast
    /// contract as the transcript tailer, so existing clients consume managed
    /// and Claude sessions identically. The first push for a session carries
    /// `reset` so late joiners adopt history wholesale. No-op for empty items.
    pub fn push(&self, session_id: &str, mut items: Vec<ConversationItem>) {
        if items.is_empty() {
            return;
        }
        self.strip_launch_preambles(session_id, &mut items);
        self.restore_decisions(session_id, &mut items, self.seq(session_id) == 0);
        let writing = self.writing.get(session_id).map(|id| id.clone());
        let delta = {
            let mut log = self.logs.entry(session_id.to_string()).or_default();
            let reset = log.seq == 0;
            let at = (log.epoch.0, log.seq);
            reactions::name_live(&mut items, writing.as_deref(), log.items.last(), at);
            let first_of = log.seq + 1;
            log.seq += items.len() as u64;
            // The delta broadcast below is unchanged either way — live clients
            // still stream token by token. Only the retained log folds, so an
            // item means a message again for anything adopting the snapshot.
            if items.len() == 1 && log.try_coalesce_assistant_text(&items[0]) {
                // Absorbed into the trailing item: no new entry, but that item
                // is now newer than it was, so a client polling from before this
                // fragment must still be given it.
                let now = log.seq;
                if let Some(last) = log.item_seqs.last_mut() {
                    *last = now;
                }
            } else {
                log.extend_bounded(items.iter().cloned(), first_of);
            }
            ConversationDelta {
                session_id: session_id.to_string(),
                seq: log.seq,
                epoch: log.epoch.0,
                reset,
                items,
                reactions: None,
            }
        };
        let _ = self.tx.send(delta);
    }

    /// Whether the log ends in assistant text, which more would fold into.
    pub fn ends_in_assistant_text(&self, session_id: &str) -> bool {
        self.logs.get(session_id).is_some_and(|log| {
            matches!(
                log.items.last(),
                Some(ConversationItem::AssistantText { .. })
            )
        })
    }

    /// Cut a managed session's log just before the user message whose `uuid`
    /// is given — the provider dropped that turn and everything after it
    /// (Codex `thread/revert`). The rebuilt log goes out as a `reset` delta,
    /// so every client adopts it wholesale. Returns whether the message was
    /// found (nothing changes otherwise).
    pub fn truncate_before_user(&self, session_id: &str, uuid: &str) -> bool {
        let delta = {
            let Some(mut log) = self.logs.get_mut(session_id) else {
                return false;
            };
            let Some(kept) = items_before_user(&log.items, uuid) else {
                return false;
            };
            log.items = kept;
            // A reset restarts the sequence space at the retained items, the
            // way a transcript rebuild (`reset_log`) does.
            let kept = log.items.len() as u64;
            log.seq = kept;
            log.item_seqs = (1..=kept).collect();
            log.item_ids = (1..=kept).collect();
            // The same count may come round again with different items.
            log.epoch = LogEpoch::default();
            ConversationDelta {
                session_id: session_id.to_string(),
                seq: log.seq,
                epoch: log.epoch.0,
                reset: true,
                items: log.items.clone(),
                reactions: None,
            }
        };
        let _ = self.tx.send(delta);
        true
    }

    /// Drop a session's accumulated conversation log. Called when a session ends
    /// so the full transcript (kept in memory for late-joiner snapshots) is
    /// reclaimed instead of living for the daemon's lifetime. Late `/conversation`
    /// snapshot requests after this simply return None (the session is gone).
    pub fn forget(&self, session_id: &str) {
        if self.logs.remove(session_id).is_some() {
            crate::memory::release_soon();
        }
        // A later replay or resume reads them back from the store.
        self.preambles.remove(session_id);
        self.decisions.remove(session_id);
        self.writing.remove(session_id);
    }
}

impl Default for ConversationStore {
    fn default() -> Self {
        Self::new()
    }
}
