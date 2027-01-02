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

mod amend;
mod beside;
pub mod changed_files;
mod children;
mod claude_file;
mod codex_file;
mod counts;
mod decisions;
mod doubles;
mod file;
mod follow;
mod idle;
mod import;
mod linked;
mod links;
mod reactions;
mod replay;
pub mod retention;
mod rows;
mod saving;
mod search;
mod source;
mod stored;
mod tail;
mod tasks;
#[cfg(test)]
pub(crate) mod tests;
mod trim;
mod turns;

use std::sync::Arc;

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;

use super::evidence::SessionUse;
use super::launch_preamble::Preambles;
use super::state::PlanStep;

pub use crate::store::chats::child_chat;
pub use claude_file::{by_last_words, claude_says_anything, ClaudeFile, StillThere};
pub use codex_file::{
    call_key, codex_row_items, codex_says_anything, codex_turns, injected_context, turn_end,
    CodexFile, CodexTurns, Told,
};
pub use decisions::{DecidedQuestion, Decision, Outcome, Subject};
pub use file::{record_id, FileReader, Record, TakenBack};
pub use follow::{Following, News, ReadsAlong};
pub use import::{History, Imported};
pub use linked::{
    By, ChatError, ErrorScope, FileChange, Link, Linked, Opens, PullRequestAction, TicketAction,
    Via, Who,
};
pub(crate) use links::is_told_by_message;
pub use reactions::{Message, Reacted, Reaction, ReactionList, Reactor, Refused, WireReaction};
pub use replay::{items_before_user, replay_transcript_plan, transcript_parent_of};
pub(crate) use rows::compaction_item;
pub use rows::{items_from_row, plan_from_row, ApiErrorMarking};
pub(crate) use saving::Memory;
pub use saving::{Deleted, SavedChat, WholeChat};
#[cfg(test)]
pub(crate) use search::tests::{index_all_for_good, search_differs};
pub(crate) use search::{said, Found, Hit, Place, Stop};
pub use source::Step;
pub(crate) use tail::list_children;
pub use tail::spawn_tailer;
pub use tasks::TaskFold;
pub use turns::{Settled, MISSING};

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
/// How far back from the newest item one is looked for that more is heard of.
const RECENT_SCAN: usize = 200;

/// A bounded tail of one session's log; see [`ConversationStore::snapshot_window`].
#[derive(Debug, Clone)]
pub struct ConversationWindow {
    pub seq: u64,
    /// The log's [`LogEpoch`]; `None` for a read-only replay, which is no
    /// live log and has no sequence space a stream continues.
    pub epoch: Option<u64>,
    pub first_seq: u64,
    /// The name of what a saved chat served with no live log (see
    /// [`ConversationStore::idle_epoch`]).
    pub idle_epoch: Option<u64>,
    /// Sequence of `items[0]`; `None` when the window is empty.
    pub window_first_seq: Option<u64>,
    pub items: Vec<ConversationItem>,
    /// Each item's identity, parallel to `items`: the sequence it was first
    /// pushed at, kept when later fragments fold into it. See
    /// [`TailLog::item_ids`].
    pub item_ids: Vec<u64>,
}

/// One structured event parsed out of the transcript, in timeline order.
///
/// Read back from a saved chat (see [`stored`]) by names of its own: on the
/// wire three of these share one kind.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
        /// Set when this tells of an error. Such a text is whole: no other is
        /// added to it, nor it to another.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "linked::known_error"
        )]
        error: Option<Box<ChatError>>,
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
    #[serde(rename(serialize = "assistant_text", deserialize = "assistant_questions"))]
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
    #[serde(rename(serialize = "assistant_text", deserialize = "assistant_notice"))]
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
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<String>,
    },
    /// A page an agent published.
    Board {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        revision: u64,
        #[serde(flatten)]
        linked: Linked,
    },
    /// A pull request an agent made, or one that was attached to the session or
    /// mentioned in a message. Whether it is open is not kept here.
    PullRequest {
        /// `owner/name`.
        repo: String,
        number: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        action: PullRequestAction,
        #[serde(flatten)]
        linked: Linked,
    },
    /// The same for an issue in Jira, Linear or GitHub.
    Ticket {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        action: TicketAction,
        #[serde(flatten)]
        linked: Linked,
    },
    /// A file that changed.
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_path: Option<String>,
        change: FileChange,
        /// Other agents worked in the folder too: it may have been one of them.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        shared: bool,
        /// On the last one of many: how many more there were.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        more: Option<u64>,
        #[serde(flatten)]
        linked: Linked,
    },
    /// Another agent was started from this chat.
    Agent {
        label: String,
        provider: String,
        #[serde(flatten)]
        linked: Linked,
    },
}

/// One non-blocking question inside [`ConversationItem::AssistantQuestions`]
/// (Codex `AsyncUserInputQuestion`). `options` is empty for a free-text
/// question; the user may always answer in their own words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncQuestion {
    pub title: String,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationDelta {
    pub session_id: String,
    /// Per-session sequence of the *last* item in this delta (1-based, counts
    /// items since the log was (re)built). Clients detect gaps by checking
    /// `seq == last_seq + items.len()` and resync from the snapshot endpoint:
    /// also once after an engine picked the chat up, whose numbers begin anew
    /// further up (see [`saving::Before`]).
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
    items: Vec<ConversationItem>,
    seq: u64,
    /// The sequence space `seq` currently counts in; new with every rebuild.
    epoch: LogEpoch,
    /// What comes after the first item is numbered above this, where an
    /// engine before this one may have given numbers that were never written
    /// (see [`saving::Before`]).
    counts_from: u64,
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
    /// Set for a session opened by [`ConversationStore::open_chat`]: such a
    /// log is there before anything is in it.
    opened: bool,
    /// The log is saved as it grows (see [`saving`]).
    saved: Option<saving::Saved>,
    /// What was counted as it entered the log (see [`counts`]).
    used: SessionUse,
    /// What comes next is from another life of the agent than the last item:
    /// text and reasoning without an id of its own starts an item.
    sealed: bool,
    most: Most,
    /// See [`beside`].
    beside: beside::Beside,
}

/// How many items a log holds: [`MAX_CONVERSATION_ITEMS`], but in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Most(usize);

impl Default for Most {
    fn default() -> Self {
        Self(MAX_CONVERSATION_ITEMS)
    }
}

impl Most {
    /// What is read of a file, or written, at once.
    fn part(self) -> usize {
        self.0 / 10
    }

    /// What a saved one holds at most while nothing can be written: beyond it,
    /// its oldest unsaved items are lost.
    fn unsaved(self) -> usize {
        4 * self.0
    }
}

/// Whether a tool call's `input` does not say yet what it does. OpenCode says
/// where a command will run before what it is.
pub(crate) fn says_nothing(input: &serde_json::Value) -> bool {
    let fields = input.as_object();
    fields.is_some_and(|fields| fields.keys().all(|field| field == "cwd"))
}

impl TailLog {
    /// Whether there is a log to read here: one merely opened is not.
    fn begun(&self) -> bool {
        self.seq > 0 || !self.opened
    }

    /// Nobody runs it: it is being read from its files.
    fn is_importing(&self) -> bool {
        self.saved.as_ref().is_some_and(|saved| saved.importing)
    }

    /// Items of the chat below this id are only in the store.
    fn held_from(&self) -> u64 {
        let first = self.item_ids.first().copied().unwrap_or(self.seq + 1);
        let cut = self.saved.as_ref().and_then(saving::Saved::cut);
        first.min(cut.unwrap_or(u64::MAX))
    }

    /// The retained items the agent's present life added.
    fn this_life(&self) -> &[ConversationItem] {
        let from = self.saved.as_ref().map_or(0, |saved| saved.life_from);
        &self.items[self.item_ids.partition_point(|id| *id <= from)..]
    }

    /// The sequences of the next `count` items, which `seq` now stands behind.
    /// A chat's first item is always 1: readers take a higher `first_seq` for
    /// a beginning that is lost.
    fn number(&mut self, count: usize) -> Vec<u64> {
        let mut next = || {
            self.seq = match self.seq {
                0 => 1,
                seq => seq.max(self.counts_from) + 1,
            };
            self.seq
        };
        (0..count).map(|_| next()).collect()
    }

    /// Append items to the in-memory log, enforcing [`MAX_CONVERSATION_ITEMS`]
    /// by draining the oldest. Preserves ordering and the newest items. Each
    /// has its sequence of `numbers` ([`Self::number`]).
    fn extend_bounded(&mut self, new: impl IntoIterator<Item = ConversationItem>, numbers: &[u64]) {
        self.items.extend(new);
        self.item_seqs.extend(numbers);
        self.item_ids.extend(numbers);
        self.let_go_of_oldest();
    }

    /// Of a saved log only items that are on disk go, and readers find them
    /// there; anything else is gone, and said to be.
    fn let_go_of_oldest(&mut self) {
        let saved = self.saved.as_ref();
        let keeps = saved.map_or(self.most.0, |saved| saved.keeps(self.most));
        let overflow = self.items.len().saturating_sub(keeps);
        let (overflow, lost) = match &mut self.saved {
            Some(saved) => saved.evictable(overflow, &self.item_seqs, self.most),
            None => (overflow, overflow > 0),
        };
        self.history_truncated |= lost;
        self.items.drain(0..overflow);
        self.item_seqs.drain(0..overflow);
        self.item_ids.drain(0..overflow);
    }

    /// The sequence of the first item there is, retained here or saved, or
    /// `seq` when there is none. Never derived from the item count — see
    /// [`TailLog::item_seqs`].
    fn first_seq(&self) -> u64 {
        let saved = self.saved.as_ref().and_then(|saved| saved.older);
        saved.unwrap_or_else(|| self.item_seqs.first().copied().unwrap_or(self.seq))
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
    /// Drivers count those ids anew in each life of an agent, so the first
    /// fragment of one never folds into what an earlier life left.
    fn try_coalesce_assistant_text(&mut self, item: &ConversationItem) -> bool {
        let named = matches!(
            item,
            ConversationItem::AssistantText {
                message_id: Some(_),
                ..
            }
        );
        !(self.sealed && !named) && self.try_coalesce(item)
    }

    /// The same whatever life of the agent it is from.
    fn try_coalesce(&mut self, item: &ConversationItem) -> bool {
        let last = self.items.last_mut();
        last.is_some_and(|last| coalesce(last, item))
    }
}

/// Whether `item` is more of the message or thought `last`.
fn goes_on(last: &ConversationItem, item: &ConversationItem) -> bool {
    use ConversationItem as I;
    match (last, item) {
        (
            I::AssistantText {
                message_id: last,
                error: None,
                ..
            },
            I::AssistantText {
                message_id,
                error: None,
                ..
            },
        ) => last == message_id,
        (I::Reasoning { item_id: last, .. }, I::Reasoning { item_id, .. }) => last == item_id,
        _ => false,
    }
}

/// Add `item` to the message or thought `last`, if it goes on there.
pub(crate) fn coalesce(last: &mut ConversationItem, item: &ConversationItem) -> bool {
    use ConversationItem as I;
    if !goes_on(last, item) {
        return false;
    }
    if let (
        I::AssistantText { text: so_far, .. } | I::Reasoning { text: so_far, .. },
        I::AssistantText { text, .. } | I::Reasoning { text, .. },
    ) = (last, item)
    {
        so_far.push_str(text);
    }
    true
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
    /// The sessions whose chat is read from their file as they run.
    reading: follow::AllAlong,
    /// Where the tailer is in the transcript of each terminal session.
    tails: Arc<DashMap<String, tail::Tail>>,
    /// When each session's sub-agent transcripts were last looked over for
    /// their cards.
    children_scanned: Arc<DashMap<String, std::time::Instant>>,
    /// Sessions at rest whose children were looked for since the engine began.
    children_listed: Arc<DashMap<String, (u64, std::time::SystemTime)>>,
    /// Sessions whose chat is being imported: one import at a time each.
    imports: import::Holds,
    all_imports: Arc<import::All>,
    /// How long chats are kept (see [`retention`]).
    keeper: Arc<retention::Keeper>,
    /// Per session, the launch preambles its user messages may carry: every
    /// item that enters a log loses them (see [`super::launch_preamble`]).
    preambles: Arc<DashMap<String, Preambles>>,
    /// Per session, what was decided on its pending requests, so a log that
    /// starts over from the provider's transcript gets them back.
    decisions: Arc<DashMap<String, Vec<Decision>>>,
    /// See [`Self::set_decision_store`].
    decision_store: Arc<std::sync::OnceLock<KeepDecision>>,
    /// See [`Self::set_use_store`].
    use_store: Arc<std::sync::OnceLock<counts::KeepUse>>,
    /// Per session, the reactions on its messages: all the store holds, so
    /// they are known for a session with no live log too.
    reactions: Arc<DashMap<String, Vec<Reaction>>>,
    /// Per session, the message its provider is writing, where it says.
    writing: Arc<DashMap<String, String>>,
    /// The file each session's last read with no live log replayed, for the
    /// name a `ready` gives it (see [`Self::idle_epoch`]). Bounded.
    idle: idle::IdleMemo,
    /// What was there when this engine began, once it is known.
    before: Arc<std::sync::OnceLock<saving::Before>>,
    /// The saved chats, once an engine opened them (see [`saving`]).
    chats: Arc<std::sync::OnceLock<saving::Chats>>,
    /// Sessions whose saved chat was deleted: a driver still winding down must
    /// not start it again.
    deleted: Arc<DashMap<String, ()>>,
    /// This handle is a driver's, and what it pushes comes from its agent
    /// (see [`source`]).
    source: Option<Arc<source::Source>>,
    most: Most,
    derive: beside::Derive,
    /// Per session, the folder it runs in: a tool may name a file by it.
    folders: Arc<DashMap<String, String>>,
}

impl ConversationStore {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(CONV_BROADCAST_CAPACITY);
        Self {
            logs: Arc::new(DashMap::new()),
            tx,
            searches: Arc::new(DashMap::new()),
            reading: Default::default(),
            tails: Arc::new(DashMap::new()),
            children_scanned: Arc::new(DashMap::new()),
            children_listed: Arc::new(DashMap::new()),
            imports: Default::default(),
            all_imports: Default::default(),
            keeper: Default::default(),
            preambles: Arc::new(DashMap::new()),
            decisions: Arc::new(DashMap::new()),
            decision_store: Default::default(),
            use_store: Default::default(),
            reactions: Arc::new(DashMap::new()),
            writing: Arc::new(DashMap::new()),
            idle: idle::IdleMemo::default(),
            before: Default::default(),
            chats: Default::default(),
            deleted: Arc::new(DashMap::new()),
            source: None,
            most: Most::default(),
            derive: beside::Derive::default(),
            folders: Arc::default(),
        }
    }

    /// A store whose logs hold no more than `items`.
    #[cfg(test)]
    pub(crate) fn that_holds(items: usize) -> Self {
        Self {
            most: Most(items),
            ..Self::new()
        }
    }

    /// The name of what a conversation read of `session_id` would serve now
    /// with no live log, or `None` when it has a live log or the engine
    /// cannot say. Equal to the `idle_epoch` of an earlier (or later) such
    /// read only when that read served what one now would; a log that begins
    /// afterwards arrives as its first, `reset`, delta.
    ///
    /// It names the saved chat's revision, unless the file that was read from
    /// has more by now (blocking: a small read).
    pub fn idle_epoch(&self, session_id: &str) -> Option<u64> {
        if self.logs.get(session_id).is_some_and(|log| log.begun()) {
            return None;
        }
        let name = self.saved_name(session_id)?;
        let read = self
            .saved_place(session_id)
            .is_some_and(|place| place.file.is_some());
        let current = || {
            let paths = self.idle.paths(session_id)?;
            let path = paths.last()?;
            // A Codex thread can go on in another file.
            let thread = crate::providers::codex_rollout::thread_in(path);
            let goes_on = thread.is_none_or(|thread| {
                crate::providers::codex_rollout::rollout_for_thread(&thread).as_ref() == Some(path)
            });
            Some(goes_on && self.is_up_to_all(session_id, &paths))
        };
        (!read || current() == Some(true)).then_some(name)
    }

    #[cfg(test)]
    pub(crate) fn idle_memo_len(&self) -> usize {
        self.idle.len()
    }

    /// The saved chat of `session_id` has all of the files at `paths`, the
    /// one it is in last.
    pub fn note_read(&self, session_id: &str, paths: &[std::path::PathBuf]) {
        self.idle.note(session_id, paths);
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

    /// What the live log retains + its current seq. Older items of a saved
    /// chat are not in it: see [`Self::whole_chat`].
    pub fn snapshot(&self, session_id: &str) -> Option<(u64, Vec<ConversationItem>)> {
        self.logs
            .get(session_id)
            .filter(|l| l.begun())
            .map(|l| (l.seq, l.items.clone()))
    }

    /// Look at what [`Self::snapshot`] has, from the last item back for as long
    /// as `goes_on` says.
    pub(crate) fn look_back(
        &self,
        session_id: &str,
        goes_on: impl FnMut(&ConversationItem) -> bool,
    ) {
        if let Some(log) = self.logs.get(session_id).filter(|log| log.begun()) {
            let _ = log.items.iter().rev().all(goes_on);
        }
    }

    /// The agent's last message, when nothing but its own notes came after the
    /// last thing the user said. Of its present life: an earlier one's was
    /// noted then.
    pub fn last_reply(&self, session_id: &str) -> Option<String> {
        let log = self.logs.get(session_id)?;
        log.this_life()
            .iter()
            .rev()
            .take_while(|item| !matches!(item, ConversationItem::UserMessage { .. }))
            .find_map(|item| match item {
                ConversationItem::AssistantText { text, .. } if !text.trim().is_empty() => {
                    Some(text.clone())
                }
                // A turn may end with questions, which are the answer then.
                ConversationItem::AssistantQuestions {
                    text, questions, ..
                } => match text.trim() {
                    "" => questions.first().map(|asked| asked.title.clone()),
                    _ => Some(text.clone()),
                },
                _ => None,
            })
    }

    /// Whether a tool call of the running turn has no result yet. A message
    /// may have been steered into the turn while its tool ran, so the look
    /// goes on past one, up to the last thing the agent said before it. A call
    /// an earlier life of the agent left without a result is not running.
    pub fn tool_running(&self, session_id: &str) -> bool {
        let Some(log) = self.logs.get(session_id) else {
            return false;
        };
        let mut answered = std::collections::HashSet::new();
        let mut steered = false;
        for item in log.this_life().iter().rev() {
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

    /// Like [`Self::snapshot`], plus the sequence of the first item — the
    /// number a caller needs to place the window, and which cannot be derived
    /// from the item count. See [`TailLog::first_seq`].
    pub fn snapshot_windowed(&self, session_id: &str) -> Option<(u64, u64, Vec<ConversationItem>)> {
        self.logs
            .get(session_id)
            .filter(|l| l.begun())
            .map(|l| (l.seq, l.first_seq(), l.items.clone()))
    }

    /// The sequence of the last item pushed to `session_id`'s live log; 0
    /// when it has none. Every later push is broadcast with a higher one.
    pub fn seq(&self, session_id: &str) -> u64 {
        self.logs.get(session_id).map_or(0, |log| log.seq)
    }

    /// Where a session's live log stands: the sequence of its last item and
    /// the epoch that sequence counts in. `None` with no live log.
    pub fn position(&self, session_id: &str) -> Option<(u64, u64)> {
        self.logs
            .get(session_id)
            .filter(|log| log.begun())
            .map(|log| (log.seq, log.epoch.0))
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
    /// `reset` so late joiners adopt history wholesale. No-op for empty items,
    /// and on a driver's handle for what is saved already (see [`source`]).
    ///
    /// Does not wait for the disk: a saved log is written behind it. Only a link
    /// has it look up what the store alone has of the chat's links.
    pub fn push(&self, session_id: &str, mut items: Vec<ConversationItem>) {
        if items.is_empty() {
            return;
        }
        if self.replays_what_is_saved(session_id) {
            self.heard_again(session_id, &items);
            return;
        }
        if let Some(at) = self.said_at() {
            items.iter_mut().for_each(|item| item.happened_at(&at));
        }
        self.strip_launch_preambles(session_id, &mut items);
        let fresh = self.seq(session_id) == 0 && !self.has_saved(session_id);
        self.restore_decisions(session_id, &mut items, fresh);
        let writing = self.writing.get(session_id).map(|id| id.clone());
        let (owner, child) = crate::store::chats::owner(session_id);
        let (delta, used) = {
            let mut log = self
                .logs
                .entry(session_id.to_string())
                .or_insert_with(|| self.log_to_append_to(session_id));
            // Looked at under the log's lock: a delete takes it after the mark.
            if self.deleted.contains_key(owner) {
                drop(log);
                self.logs
                    .remove_if(session_id, |_, _| self.deleted.contains_key(owner));
                return;
            }
            let reset = log.seq == 0;
            let at = (log.epoch.0, log.seq);
            let last = log.items.last().filter(|_| !log.sealed);
            reactions::name_live(&mut items, writing.as_deref(), last, at);
            self.add_beside(session_id, &mut log, &mut items);
            if items.is_empty() {
                // The chat knows it all. A log made for it goes again.
                self.save_soon(session_id, &mut log, None);
                return;
            }
            let numbers = log.number(items.len());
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
                log.extend_bounded(items.iter().cloned(), &numbers);
            }
            log.sealed = false;
            let before = counts::numbers(&log.used);
            self.save_soon(session_id, &mut log, Some(&items));
            let used = (counts::numbers(&log.used) != before).then(|| log.used.clone());
            let delta = ConversationDelta {
                session_id: session_id.to_string(),
                seq: log.seq,
                epoch: log.epoch.0,
                reset,
                items,
                reactions: None,
            };
            (delta, used)
        };
        if let Some(used) = used {
            self.tell_use(session_id, &used);
        }
        // A subagent's chat is read, not followed.
        if child.is_empty() {
            let _ = self.tx.send(delta);
        }
    }

    /// The tool call `call` of the agent's present life was put in the chat
    /// before its input was known: this is it. Whether the chat has the call.
    ///
    /// The item changes where it stands, with its sequence, and no reader is
    /// told: a delta can only add, and a reset would send the whole chat. Who
    /// reads the chat next has it.
    pub fn give_input(&self, session_id: &str, call: &str, input: &serde_json::Value) -> bool {
        if self.replays_what_is_saved(session_id) {
            return false;
        }
        let Some(mut log) = self.logs.get_mut(session_id) else {
            return false;
        };
        let log = &mut *log;
        let life = log.items.len() - log.this_life().len();
        // Only a saved log knows where this life begins, and ids may start over
        // with each: elsewhere it has to be a call that still waits.
        let any = log.saved.is_some();
        let mut items = log.items[life..].iter_mut().enumerate().rev();
        let found = items.find_map(|(nth, item)| match item {
            ConversationItem::ToolUse { id, input, .. } if id == call => Some((nth, input)),
            _ => None,
        });
        let found = found.filter(|(_, held)| any || (says_nothing(held) && !says_nothing(input)));
        let Some((nth, held)) = found else {
            return false;
        };
        if held == input || input.as_object().is_some_and(serde_json::Map::is_empty) {
            return true;
        }
        *held = input.clone();
        if let Some(saved) = &mut log.saved {
            saved.changed.push(log.item_ids[life + nth]);
        }
        self.save_soon(session_id, log, None);
        true
    }

    /// Whether assistant text is the last that was said, which more would go on.
    pub fn ends_in_assistant_text(&self, session_id: &str) -> bool {
        self.logs.get(session_id).is_some_and(|log| {
            matches!(
                beside::last_said(&log.items),
                Some(ConversationItem::AssistantText { .. })
            )
        })
    }

    /// Whether the newest plan in the log has these `steps`.
    pub fn shows_plan(&self, session_id: &str, steps: &[PlanStep]) -> bool {
        self.logs.get(session_id).is_some_and(|log| {
            let newest = log.items.iter().rev().find_map(|item| match item {
                ConversationItem::Plan { steps, .. } => Some(steps),
                _ => None,
            });
            newest.is_some_and(|newest| newest == steps)
        })
    }

    /// Whether the log ends in the error `why`, as a driver reports one of a
    /// turn.
    pub fn ends_in_error(&self, session_id: &str, why: &str) -> bool {
        self.logs.get(session_id).is_some_and(|log| {
            matches!(
                beside::last_said(&log.items),
                Some(ConversationItem::AssistantText { text, message_id: None, error, .. })
                    if text.ends_with(&format!("{why}\n"))
                        && error.as_ref().is_none_or(|e| e.scope == ErrorScope::Turn)
            )
        })
    }

    /// Whether `notice` is among the notices that the log ends in.
    pub fn ends_in_notice(&self, session_id: &str, notice: &str) -> bool {
        self.logs.get(session_id).is_some_and(|log| {
            let said = log.items.iter().rev().filter(|i| i.linked().is_none());
            let notices = said.map_while(|item| match item {
                ConversationItem::AssistantNotice { text, .. } => Some(text),
                _ => None,
            });
            notices.into_iter().any(|text| text == notice)
        })
    }

    /// What the user said last.
    pub fn last_user_message(&self, session_id: &str) -> Option<String> {
        let log = self.logs.get(session_id)?;
        log.items.iter().rev().find_map(|item| match item {
            ConversationItem::UserMessage { text, .. } => Some(text.clone()),
            _ => None,
        })
    }

    /// Add `items` before the message or thought `id` that is being written at
    /// the log's end: more of it goes on where it is then (`reset`). Messages
    /// of the user's may wait behind it; results that got behind it, as nobody
    /// knew yet that it goes on, are put before it too. Whether it is there.
    pub fn push_before(&self, session_id: &str, id: &str, items: Vec<ConversationItem>) -> bool {
        if self.replays_what_is_saved(session_id) {
            return false;
        }
        let (delta, used) = {
            let Some(mut log) = self.logs.get_mut(session_id) else {
                return false;
            };
            let is_it = |item: &ConversationItem| match item {
                ConversationItem::AssistantText { message_id, .. } => {
                    message_id.as_deref() == Some(id)
                }
                ConversationItem::Reasoning { item_id, .. } => {
                    item_id.split(':').next() == Some(id)
                }
                _ => false,
            };
            let waits =
                |item: &ConversationItem| matches!(item, ConversationItem::UserMessage { .. });
            // With what came of them.
            let is_result = |item: &ConversationItem| {
                matches!(item, ConversationItem::ToolResult { .. }) || item.linked().is_some()
            };
            let end = log.items.iter().rev();
            let end = end.take_while(|item| is_it(item) || waits(item) || is_result(item));
            let mut end = log
                .items
                .iter()
                .enumerate()
                .skip(log.items.len() - end.count());
            let Some((kept, _)) = end.find(|(_, item)| is_it(item)) else {
                return false;
            };
            // A link stays with the message of the user's that it follows from.
            // Right behind the one being written it would split that.
            let mut stays = false;
            let end = log.items[kept..].iter().cloned();
            let (results, behind): (Vec<_>, Vec<_>) = end.partition(|item| {
                if item.linked().is_none() {
                    stays = waits(item);
                }
                !stays && is_result(item)
            });
            if results.is_empty() && items.is_empty() {
                return true;
            }
            // The others were counted as they came.
            log.count(&items);
            let items = self.with_derived(session_id, &log.items, items);
            let mut items: Vec<_> = results.into_iter().chain(items).collect();
            self.keep_first(session_id, &mut log, kept);
            self.keep_news(session_id, &mut log, &mut items);
            let numbers = log.number(items.len() + behind.len());
            log.extend_bounded(items.into_iter().chain(behind), &numbers);
            self.save_soon(session_id, &mut log, None);
            let delta = ConversationDelta {
                session_id: session_id.to_string(),
                seq: log.seq,
                epoch: log.epoch.0,
                reset: true,
                items: log.items.clone(),
                reactions: None,
            };
            (delta, log.used.clone())
        };
        self.tell_use(session_id, &used);
        let _ = self.tx.send(delta);
        true
    }

    /// Cut a managed session's log just before the user message whose `uuid`
    /// is given — the provider dropped that turn and everything after it
    /// (Codex `thread/revert`). The rebuilt log goes out as a `reset` delta,
    /// so every client adopts it wholesale. Returns whether the message was
    /// found (nothing changes otherwise). A saved chat is cut in the store too,
    /// and its numbers go on from where they were: they name its items for good.
    pub fn truncate_before_user(&self, session_id: &str, uuid: &str) -> bool {
        let at = |items: &[ConversationItem]| Some(items_before_user(items, uuid)?.len());
        self.cut(session_id, false, at).is_some()
    }

    /// Say something before the user's message `message_id` that became known
    /// only after it: `say` says it, and what was cut for that comes after it
    /// again. At the end if the log has no such message.
    pub(crate) fn before_message(&self, session_id: &str, message_id: &str, say: impl FnOnce()) {
        let is_it = |item: &ConversationItem| matches!(item, ConversationItem::UserMessage { message_id: Some(id), .. } if id == message_id);
        let later = self.cut(session_id, true, |items| items.iter().position(is_it));
        say();
        let Some((later, writing, waiting)) = later else {
            return;
        };
        self.end_message(session_id, true);
        let back = self.logs.get_mut(session_id).map(|mut log| {
            // What follows from these is among them.
            let delta = self.let_in(session_id, &mut log, later);
            log.beside.writing = writing;
            log.beside.waiting = waiting;
            (delta, log.used.clone())
        });
        let Some((delta, used)) = back else { return };
        self.tell_use(session_id, &used);
        if let Some(delta) = delta {
            self.broadcast(delta);
        }
    }

    /// Cut a log before the item `at` names. Returns what it loses, whether
    /// that ends in a message that is being written, and what waited for it.
    /// `again`: what it loses enters again, and is not to count twice.
    fn cut(
        &self,
        session_id: &str,
        again: bool,
        at: impl FnOnce(&[ConversationItem]) -> Option<usize>,
    ) -> Option<(Vec<ConversationItem>, bool, Vec<ConversationItem>)> {
        let (delta, lost) = {
            let mut log = self.logs.get_mut(session_id)?;
            let kept = at(&log.items)?;
            let lost = log.items[kept..].to_vec();
            if again {
                log.uncount(&lost);
            }
            let writing = std::mem::take(&mut log.beside.writing);
            let waiting = std::mem::take(&mut log.beside.waiting);
            let delta = self.keep_first(session_id, &mut log, kept);
            (delta, (lost, writing, waiting))
        };
        let _ = self.tx.send(delta);
        Some(lost)
    }

    /// Cut the log, its lock held by the caller, after its first `kept` items.
    fn keep_first(&self, session_id: &str, log: &mut TailLog, kept: usize) -> ConversationDelta {
        log.items.truncate(kept);
        if let Some(&cut) = log.item_ids.get(kept).filter(|_| log.saved.is_some()) {
            log.item_seqs.truncate(kept);
            log.item_ids.truncate(kept);
            if let Some(saved) = &mut log.saved {
                saved.cut_from(cut);
            }
            self.save_soon(session_id, log, None);
        } else if log.saved.is_none() {
            // A reset restarts the sequence space at the retained items.
            let kept = kept as u64;
            log.seq = kept;
            log.item_seqs = (1..=kept).collect();
            log.item_ids = (1..=kept).collect();
        }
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
    }

    /// Drop a session's accumulated conversation log. Called when a session ends
    /// so the full transcript (kept in memory for late-joiner snapshots) is
    /// reclaimed instead of living for the daemon's lifetime. A saved chat is
    /// read from the store from then on; one with something not written yet
    /// keeps its log until it is. Of any other nothing is left here.
    pub fn forget(&self, session_id: &str) {
        self.forget_children(session_id);
        // An import lets go of its log itself.
        if self.is_importing(session_id) {
            return;
        }
        self.end_message(session_id, false);
        if !self.end_saved(session_id) && self.logs.remove(session_id).is_some() {
            crate::memory::release_soon();
        }
        self.tails.remove(session_id);
        // A later replay or resume reads them back from the store.
        self.preambles.remove(session_id);
        self.decisions.remove(session_id);
        self.writing.remove(session_id);
        self.folders.remove(session_id);
    }
}

impl Default for ConversationStore {
    fn default() -> Self {
        Self::new()
    }
}
