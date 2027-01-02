//! The selected Session's bounded Conversation: items as the hub sends them,
//! live deltas, and the budgeted rows on screen (`Transcript`).
use std::{collections::VecDeque, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    changed::ChangedFiles,
    made::Made,
    reactions::{Reaction, ReactionList, Reactor},
};
use crate::kernel::chat_item::is_beside;

pub const MAX_ROWS: usize = 2_000;
pub const MAX_TRANSCRIPT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ROW_BYTES: usize = 64 * 1024;
/// The budget of a transcript read back to a message far up it (see
/// [`Transcript::widen`]).
pub const WIDE_ROWS: usize = 10_000;
pub const WIDE_TRANSCRIPT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Item {
    #[serde(default, alias = "type")]
    pub kind: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub tool_use_id: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub steps: Value,
    #[serde(default, alias = "updatedAt")]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub args: Option<String>,
    /// Non-blocking questions on an `assistant_text` item (Codex's async
    /// user input); see [`crate::sessions::questions`].
    #[serde(default)]
    pub questions: Vec<Value>,
    /// The engine cut this result or output to its last characters at this
    /// client's asking (`sessions.conversation {clip, resultChars}`, the
    /// reply's `clipped`): its row is labelled as clipped even when what
    /// arrived fits the row budget. Never on the wire.
    #[serde(skip)]
    pub cut: bool,
    /// The engine's identity for this item: the live log's epoch and the
    /// sequence the item was first pushed at, which fragments folded into
    /// it later never move (a read's `item_ids`; a delta's own sequences).
    /// Unique within one epoch only. `None` from an older hub, or a read
    /// with no live log. Never on the wire.
    #[serde(skip)]
    pub origin: Option<(u64, u64)>,
    /// The sequence the item was first pushed at, whether or not its log is
    /// live: what a match of `sessions.find` names it by. Never on the wire.
    #[serde(skip)]
    pub place: Option<u64>,
    #[serde(default, rename = "async")]
    pub is_async: bool,
    /// A driver notice on an `assistant_text` item: the daemon speaking, not
    /// the agent.
    #[serde(default)]
    pub notice: bool,
    /// The provider's id for the item (Codex's question item, which a reply
    /// names).
    #[serde(default)]
    pub item_id: String,
    /// A `user_message`'s provider-facing id: what a rewind or fork names.
    /// Absent when unknown, and on messages steered into a running turn.
    #[serde(default)]
    pub uuid: String,
    /// What a steered `user_message`'s delivery receipts name it by.
    #[serde(default)]
    pub receipt_uuid: String,
    /// The engine's name for a message, which its reactions carry. Absent on
    /// what is no message, and from an older hub.
    #[serde(default)]
    pub message_id: Option<String>,
    /// A `compaction` item's trigger (`manual` / `auto`) and token counts.
    #[serde(default)]
    pub trigger: Option<String>,
    #[serde(default)]
    pub pre_tokens: Option<u64>,
    #[serde(default)]
    pub post_tokens: Option<u64>,
    /// A `model_switch` item's new selection; an empty or absent field was
    /// left as it was.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, alias = "contextWindow")]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub effort: Option<String>,
    /// A `decision` item: what was settled (`subject`), how (`outcome`), and
    /// the card it answered; see [`crate::conversation::decision`]. Its
    /// questions, with their answers, come in `questions`.
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub rule: String,
    #[serde(default)]
    pub note: String,
    /// What is known of the error an `assistant_text` item tells of: such a
    /// text is a row of its own.
    #[serde(default)]
    pub error: Value,
    /// Of what an agent made or touched: see [`Made`]. Of any shape, since
    /// one field that does not fit loses the whole page.
    #[serde(default)]
    pub title: Value,
    #[serde(default)]
    pub revision: Value,
    #[serde(default)]
    pub repo: Value,
    #[serde(default)]
    pub number: Value,
    #[serde(default)]
    pub key: Value,
    #[serde(default)]
    pub action: Value,
    #[serde(default)]
    pub label: Value,
    #[serde(default)]
    pub provider: Value,
    #[serde(default)]
    pub link: Value,
    /// Of a file that changed: see [`ChangedFiles`].
    #[serde(default)]
    pub path: Value,
    #[serde(default)]
    pub old_path: Value,
    #[serde(default)]
    pub change: Value,
    #[serde(default)]
    pub via: Value,
    #[serde(default)]
    pub shared: Value,
    #[serde(default)]
    pub more: Value,
}

/// What one or more adjacent `model_switch` items set: the divider's label
/// and, in a `Switch` row's `item_id`, the parts a following switch merges
/// into (`model|window|effort`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Switch {
    pub model: String,
    pub context_window: Option<u64>,
    pub effort: String,
}

impl Switch {
    fn encode(&self) -> String {
        format!(
            "{}|{}|{}",
            self.model,
            self.context_window
                .map(|w| w.to_string())
                .unwrap_or_default(),
            self.effort
        )
    }

    fn decode(parts: &str) -> Self {
        let mut it = parts.splitn(3, '|');
        let model = it.next().unwrap_or_default().to_owned();
        let context_window = it.next().and_then(|w| w.parse().ok());
        let effort = it.next().unwrap_or_default().to_owned();
        Self {
            model,
            context_window,
            effort,
        }
    }

    /// `later` on top of this one: what it set wins.
    fn then(mut self, later: Self) -> Self {
        if !later.model.is_empty() {
            self.model = later.model;
        }
        if later.context_window.is_some() {
            self.context_window = later.context_window;
        }
        if !later.effort.is_empty() {
            self.effort = later.effort;
        }
        self
    }

    /// "Switched to Opus 5.5 · 1M · High thinking"; a switch that left the
    /// model names only what it changed ("Thinking level: High").
    pub fn label(&self) -> String {
        let window = self
            .context_window
            .map(crate::launch::model_catalog::context_window_label);
        let effort = (!self.effort.is_empty()).then(|| crate::launch::effort_label(&self.effort));
        if !self.model.is_empty() {
            let mut parts = vec![crate::launch::model_catalog::model_display_name(
                &self.model,
            )];
            // The display name may already carry the window ("Opus 5.5 · 1M").
            if let Some(window) = window.filter(|w| !parts[0].contains(w.as_str())) {
                parts.push(window);
            }
            if let Some(effort) = effort {
                parts.push(format!("{effort} thinking"));
            }
            return format!("Switched to {}", parts.join(" · "));
        }
        match (window, effort) {
            (Some(window), Some(effort)) => {
                format!("Context window: {window} · Thinking level: {effort}")
            }
            (Some(window), None) => format!("Context window: {window}"),
            (None, Some(effort)) => format!("Thinking level: {effort}"),
            (None, None) => String::new(),
        }
    }
}

impl Item {
    pub fn display(self) -> Option<(&'static str, String)> {
        Some(match self.kind.as_str() {
            // What the hub put before the user's words is for the agent: the
            // row (and the pending bubble it settles) is what was typed.
            "user_message" => (
                "You",
                workspacer_kernel::hub_blocks::user_words(&self.text).to_owned(),
            ),
            // The model's shown reasoning: its own role, never merged into
            // the reply, and folded by `item_id` as it streams.
            "reasoning" => ("Thinking", self.text),
            "compaction" => (
                "Compaction",
                crate::sessions::session_controls::compaction_label(
                    self.trigger.as_deref(),
                    self.pre_tokens,
                    self.post_tokens,
                ),
            ),
            // Their own roles, so streamed assistant text never merges into
            // them (or them into it).
            "assistant_text" if self.notice => ("Notice", self.text),
            "assistant_text" if self.is_async || !self.questions.is_empty() => {
                ("Questions", self.text)
            }
            "assistant_text" => ("Assistant", self.text),
            "tool_use" => ("Tool", format!("{}\n{}", self.name, self.input)),
            "tool_result" => (
                if self.is_error {
                    "Tool error"
                } else {
                    "Tool result"
                },
                self.content,
            ),
            "slash_command" => ("Command", {
                let args = self.args.unwrap_or_default();
                match args.trim() {
                    "" => format!("/{}", self.name),
                    args => format!("/{} {args}", self.name),
                }
            }),
            "command_output" => (
                if self.is_error {
                    "Command error"
                } else {
                    "Command output"
                },
                self.output,
            ),
            "model_switch" => (
                "Switch",
                Switch {
                    model: self.model.unwrap_or_default(),
                    context_window: self.context_window,
                    effort: self.effort.unwrap_or_default(),
                }
                .label(),
            ),
            "plan" => (
                "Plan",
                serde_json::to_string_pretty(&self.steps).unwrap_or_default(),
            ),
            "decision" => (
                "Decision",
                crate::conversation::decision::Decision::from_item(&self)?.copy_text(),
            ),
            _ => {
                let made = Made::from_item(&self)?;
                (made.role(), made.copy_text())
            }
        })
    }

    /// Whether two reads tell of the same item of the same log.
    fn same_as(&self, other: &Self) -> bool {
        let epoch = |item: &Self| item.origin.map(|(epoch, _)| epoch);
        // A stopped session's chat has none, and goes on when it is resumed.
        let apart = epoch(self).zip(epoch(other)).is_some_and(|(a, b)| a != b);
        !apart
            && self.place == other.place
            && self.kind == other.kind
            && self.id == other.id
            && self.message_id == other.message_id
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConversationSnapshot {
    pub seq: u64,
    #[serde(default)]
    pub first_seq: u64,
    pub items: Vec<Item>,
}

impl ConversationSnapshot {
    /// A `sessions.conversation` reply read with `clip`: the items, with the
    /// ones its `clipped` list says the engine cut marked as such. `None`
    /// for `clipped` when the reply does not carry the list (an engine that
    /// ignored `clip`, so cut nothing it can vouch for).
    pub fn from_reply(value: Value) -> Result<(Self, Option<usize>), serde_json::Error> {
        let cut: Option<Vec<usize>> = value.get("clipped").and_then(Value::as_array).map(|list| {
            list.iter()
                .filter(|entry| entry.get("result_chars").is_some())
                .filter_map(|entry| entry.get("index")?.as_u64())
                .map(|index| index as usize)
                .collect()
        });
        // Each item's identity, by position, in the live log's epoch.
        let epoch = value.get("epoch").and_then(Value::as_u64);
        let ids: Option<Vec<u64>> = value
            .get("item_ids")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_u64).collect());
        let mut snapshot: Self = serde_json::from_value(value)?;
        if let Some(ids) = ids.filter(|ids| ids.len() == snapshot.items.len()) {
            for (item, id) in snapshot.items.iter_mut().zip(ids) {
                item.origin = epoch.map(|epoch| (epoch, id));
                item.place = Some(id);
            }
        }
        for index in cut.iter().flatten() {
            if let Some(item) = snapshot.items.get_mut(*index) {
                item.cut = true;
            }
        }
        Ok((snapshot, cut.map(|cut| cut.len())))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Delta {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub items: Vec<Item>,
    /// The live log's epoch `seq` counts in, when the hub says.
    #[serde(default)]
    pub epoch: Option<u64>,
    /// Every reaction in the conversation, when one changed: a delta that
    /// only tells of them has no items, and moves no sequence.
    #[serde(default)]
    pub reactions: Option<ReactionList>,
}

impl Delta {
    /// Name each item by its own sequence in the delta's epoch: an item
    /// first pushed in this delta has the engine's identity for it (see
    /// [`Item::origin`]); a fragment folds into a row that keeps its own.
    fn stamp_origins(&mut self) {
        let Some(before) = self.seq.checked_sub(self.items.len() as u64) else {
            return;
        };
        for (n, item) in self.items.iter_mut().enumerate() {
            let seq = before + 1 + n as u64;
            item.origin = self.epoch.map(|epoch| (epoch, seq));
            item.place = Some(seq);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub key: u64,
    pub role: String,
    pub text: String,
    pub truncated: bool,
    pub timestamp: Option<String>,
    pub timestamp_ms: Option<i64>,
    pub tool: Option<crate::conversation::presentation::Tool>,
    /// An earlier call has the same id: some models name each turn's first
    /// call alike.
    pub id_again: bool,
    pub result_id: String,
    /// A `Questions` row's questions, and the provider item they belong to.
    pub questions: Vec<crate::sessions::questions::AsyncQuestion>,
    /// A `Questions` row's provider item, the `Thinking` block it folds, a
    /// `Switch` row's parts (see [`Switch`]), or a steered `You` row's name
    /// in the delivery receipts ([`Row::receipt_uuid`]).
    pub item_id: String,
    /// A `You` row's provider uuid (see [`Item::uuid`]); empty when unknown.
    pub uuid: String,
    /// The engine's identity of the item this row began as (see
    /// [`Item::origin`]): what a reseed keeps the row's key by, however
    /// the items folded into it were coalesced in between.
    pub origin: Option<(u64, u64)>,
    /// Where that item is in the conversation (see [`Item::place`]).
    pub place: Option<u64>,
    /// What was decided on this call, or, on a `Decision` row, on a request
    /// no call in the transcript names.
    pub decision: Option<Box<crate::conversation::decision::Decision>>,
    /// The engine's name for the message; empty on what takes no reaction.
    pub message_id: String,
    /// The reactions its message carries.
    pub reactions: Vec<Reaction>,
    /// An error the engine marked as one: whole, nothing goes on it.
    pub is_error: bool,
    /// What an agent made or touched: the row is its card, and nobody's
    /// words.
    pub made: Option<Box<Made>>,
    /// The files that changed here, which the turn's card lists.
    pub files: Option<Box<ChangedFiles>>,
}

impl Row {
    /// The emoji `by` left on this message.
    pub fn reaction(&self, by: Reactor) -> Option<&str> {
        let own = self.reactions.iter().find(|r| r.by == by)?;
        Some(&own.emoji)
    }

    pub fn same_content(&self, other: &Self) -> bool {
        self.role == other.role
            && self.text == other.text
            && self.truncated == other.truncated
            && self.timestamp == other.timestamp
            && self.timestamp_ms == other.timestamp_ms
            && self.tool == other.tool
            && self.result_id == other.result_id
            && self.questions == other.questions
            && self.item_id == other.item_id
            && self.uuid == other.uuid
            && self.decision == other.decision
            && self.message_id == other.message_id
            && self.reactions == other.reactions
            && self.made == other.made
            && self.files == other.files
    }

    /// What a `You` row's delivery receipts name it by: the uuid it was
    /// sent with, which on one steered into a running turn is not a uuid a
    /// rewind or fork can name.
    pub fn receipt_uuid(&self) -> &str {
        if self.item_id.is_empty() {
            &self.uuid
        } else {
            &self.item_id
        }
    }

    pub fn copy_text(&self) -> String {
        self.tool
            .as_ref()
            .map(|t| {
                let call = format!("{}\n{}\n{}", t.name, t.input, t.output);
                match &self.decision {
                    Some(decision) => format!("{call}\n{}", decision.copy_text()),
                    None => call,
                }
            })
            .unwrap_or_else(|| self.text.clone())
    }

    fn identity(&self) -> String {
        // A thinking block grows as it streams: its item is its identity.
        if self.role == "Thinking" && !self.item_id.is_empty() {
            return format!("Thinking:{}", self.item_id);
        }
        let identity = self
            .tool
            .as_ref()
            .map(|t| t.id.clone())
            .filter(|id| !id.is_empty())
            .or_else(|| self.timestamp.clone())
            .unwrap_or_else(|| crate::conversation::presentation::head(&self.text, 64));
        format!("{}:{identity}", self.role)
    }
    pub fn bytes(&self) -> usize {
        self.text.len()
            + self.timestamp.as_ref().map_or(0, String::len)
            + self.result_id.len()
            + self
                .tool
                .as_ref()
                .map_or(0, crate::conversation::presentation::Tool::bytes)
            + self.item_id.len()
            + self.uuid.len()
            + self.message_id.len()
            + self.decision.as_ref().map_or(0, |d| d.bytes())
            + self.made.as_ref().map_or(0, |made| made.bytes())
            + self.files.as_ref().map_or(0, |files| files.bytes())
            + self
                .questions
                .iter()
                .map(|q| q.title.len() + q.options.iter().map(String::len).sum::<usize>())
                .sum::<usize>()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fold {
    Changed,
    Unchanged,
    Gap,
}

/// Hold a delta that arrived while a conversation read is in flight, folding
/// it into the previous held delta when the two are contiguous. Stream
/// transports send one delta per token chunk, so counting them would overflow
/// any small buffer within a single read and force a resync that the next
/// burst overflows again. Returns how many deltas are held.
pub fn buffer_delta(buffer: &mut Vec<Delta>, delta: Delta) -> usize {
    if let Some(last) = buffer.last_mut()
        && !last.reset
        && !last.ready
        && !delta.reset
        && !delta.ready
        && delta.epoch == last.epoch
        && delta.seq.checked_sub(delta.items.len() as u64) == Some(last.seq)
    {
        last.seq = delta.seq;
        last.items.extend(delta.items);
        last.reactions = delta.reactions.or(last.reactions.take());
    } else {
        buffer.push(delta);
    }
    buffer.len()
}

/// Sequence numbers count raw events, not coalesced rows. Only a full snapshot
/// or a contiguous delta may advance the cursor. This type has no UI/runtime.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub rows: VecDeque<Arc<Row>>,
    pub seq: Option<u64>,
    pub bytes: usize,
    pub omitted: bool,
    /// The daemon retains older items than this window; page back for them.
    pub has_older: bool,
    /// The client's row/byte budget dropped rows from the front.
    pub(crate) trimmed: bool,
    /// The items the rows were folded from, and the daemon's sequence for the
    /// first of them: held only while older pages can still be fetched, so one
    /// lands by folding it together with these (see [`Self::prepend_page`]).
    /// Shared, not copied, with every view published while they are held.
    raw: Vec<Arc<Item>>,
    window_first_seq: Option<u64>,
    pub revision: u64,
    next_key: u64,
    history: bool,
    /// Read back past the usual budget (see [`Self::widen`]).
    wide: bool,
    /// The engine said, of the last whole read, that the session never
    /// wrote a transcript (`never_written`): a Claude session stopped before
    /// its first message, with nothing to `--resume`. An empty read alone
    /// never says so (a transcript only not found reads empty too).
    pub never_written: bool,
    /// The engine said so of the last whole read: the session was deleted
    /// from History.
    pub deleted: bool,
    reactions: ReactionList,
}

impl Transcript {
    /// Hold more than a conversation being read at its end does, to reach a
    /// message someone looked for.
    pub fn widen(&mut self) {
        self.wide = true;
    }

    /// Whether the rows held go back to the item at `place`.
    pub fn reaches(&self, place: u64) -> bool {
        let first = self.rows.iter().find_map(|row| row.place);
        first.is_some_and(|first| first <= place) || (!self.has_older && !self.trimmed)
    }

    /// The row that shows the item at `place`: its own, or the one it was
    /// folded into, which began before it.
    pub fn row_at(&self, place: u64) -> Option<usize> {
        let rows = self.rows.iter().enumerate();
        rows.filter_map(|(ix, row)| Some((row.place.filter(|at| *at <= place)?, ix)))
            .max()
            .map(|(_, ix)| ix)
    }

    /// Take the conversation's reactions as they now are, whole.
    pub fn set_reactions(&mut self, reactions: ReactionList) -> Fold {
        if reactions == self.reactions {
            return Fold::Unchanged;
        }
        self.reactions = reactions;
        for row in self.rows.iter_mut().filter(|r| !r.message_id.is_empty()) {
            let on = self.reactions.on(&row.message_id);
            if on != row.reactions {
                Arc::make_mut(row).reactions = on;
            }
        }
        self.revision += 1;
        Fold::Changed
    }

    pub(crate) fn append_history(&mut self, item: Item) {
        self.history = true;
        self.push(item, false);
    }

    pub fn snapshot(&mut self, snapshot: ConversationSnapshot) {
        self.snapshot_for_transport(snapshot, false);
    }

    /// Apply the same fragment folding on initial reads, resyncs and live updates.
    pub fn snapshot_for_transport(&mut self, snapshot: ConversationSnapshot, streaming: bool) {
        let previous_order = self.rows.clone();
        let mut previous = std::collections::HashMap::<String, VecDeque<Arc<Row>>>::new();
        // Rows the engine named: kept by that name first.
        let mut named = std::collections::HashMap::<(u64, u64), Arc<Row>>::new();
        for row in self.rows.drain(..) {
            if let Some(origin) = row.origin {
                named.insert(origin, row.clone());
            }
            previous.entry(row.identity()).or_default().push_back(row);
        }
        let epochs: std::collections::HashSet<u64> =
            named.keys().map(|(epoch, _)| *epoch).collect();
        let mut kept = std::collections::HashSet::<u64>::new();
        self.bytes = 0;
        self.omitted = snapshot.first_seq > 1;
        self.trimmed = false;
        self.has_older = false;
        self.raw = Vec::new();
        self.window_first_seq = None;
        for item in snapshot.items {
            self.push(item, streaming);
        }
        for (ix, row) in self.rows.iter_mut().enumerate() {
            // Named in an epoch the old rows were named in: only that name
            // matches. Coalescing on either side (a reply's fragments, a
            // result folded into its call) changes the content a row is
            // otherwise matched by, never its name.
            let by_name = row
                .origin
                .filter(|(epoch, _)| epochs.contains(epoch))
                .map(|origin| named.get(&origin).filter(|old| !kept.contains(&old.key)));
            let old = match by_name {
                Some(old) => old.cloned(),
                None => Self::match_unnamed(&mut previous, &previous_order, &kept, row, ix),
            };
            if let Some(old) = old {
                kept.insert(old.key);
                Arc::make_mut(row).key = old.key;
                if **row == *old {
                    *row = old;
                }
            }
        }
        self.seq = Some(snapshot.seq);
        self.revision += 1;
    }

    /// The old row a new one with no usable name takes the key of: the
    /// next of the same identity not already kept, or a streamed reply
    /// that grew in place.
    fn match_unnamed(
        previous: &mut std::collections::HashMap<String, VecDeque<Arc<Row>>>,
        previous_order: &VecDeque<Arc<Row>>,
        kept: &std::collections::HashSet<u64>,
        row: &Row,
        ix: usize,
    ) -> Option<Arc<Row>> {
        let candidates = previous.get_mut(&row.identity());
        if let Some(candidates) = candidates {
            while let Some(old) = candidates.pop_front() {
                if !kept.contains(&old.key) {
                    return Some(old);
                }
            }
        }
        // A timestamp-free streamed reply may grow on reseed. Keep its key
        // only when it remains at the same position and the old row has not
        // already been reused by an exact match.
        let old = previous_order.get(ix)?;
        if row.role != old.role
            || row.tool.is_some()
            || old.tool.is_some()
            || !row.text.starts_with(&old.text)
            || kept.contains(&old.key)
        {
            return None;
        }
        let candidates = previous.get_mut(&old.identity())?;
        while candidates.front().is_some_and(|c| kept.contains(&c.key)) {
            candidates.pop_front();
        }
        if candidates.front()?.key != old.key {
            return None;
        }
        candidates.pop_front()
    }

    /// A limited read: `window_first_seq` is the daemon's sequence for the
    /// first returned item (absent from daemons without paging, whose reads
    /// are complete). Older retained items exist while it exceeds `first_seq`;
    /// paging stops at the client budget, past which History owns the rest.
    ///
    /// What was read back to further up stays, before what this read holds.
    pub fn snapshot_page(
        &mut self,
        mut snapshot: ConversationSnapshot,
        window_first_seq: Option<u64>,
        streaming: bool,
    ) {
        let first_seq = snapshot.first_seq.max(1);
        let mut from = window_first_seq.unwrap_or(first_seq);
        let mut raw: Vec<Arc<Item>> = Vec::new();
        if self.wide
            && let Some(held) = self.window_first_seq
            && let Some(first) = snapshot.items.first().filter(|item| item.place.is_some())
            && let Some(at) = self.raw.iter().position(|item| item.same_as(first))
            && at > 0
        {
            raw = std::mem::take(&mut self.raw);
            raw.truncate(at);
            from = held;
        }
        raw.extend(snapshot.items.drain(..).map(Arc::new));
        snapshot.items = raw.iter().map(|item| Item::clone(item)).collect();
        self.snapshot_for_transport(snapshot, streaming);
        self.hold_window(raw, from, from > first_seq);
    }

    /// Hold the items the rows are of while there are older ones to put before
    /// them, and those of a [`Self::widen`]ed chat for the next whole read.
    fn hold_window(&mut self, raw: Vec<Arc<Item>>, window_first_seq: u64, has_older: bool) {
        self.has_older = !self.trimmed && has_older;
        if self.has_older || self.wide && !self.trimmed {
            self.raw = raw;
            self.window_first_seq = Some(window_first_seq);
        } else {
            self.raw = Vec::new();
            self.window_first_seq = None;
        }
    }

    /// The sequence to page back from (`beforeSeq`): the first item of the
    /// held window. `None` when there is nothing older, or the window is no
    /// longer held whole; the caller then re-reads a larger window instead.
    pub fn page_cursor(&self) -> Option<u64> {
        self.window_first_seq
            .filter(|_| self.has_older && !self.trimmed && !self.raw.is_empty())
    }

    /// The page of items just older than the held window (a `beforeSeq`
    /// read) lands in front of it. The page and the held items are folded
    /// together from scratch, exactly as one wider read would be: a tool call
    /// on one side of the seam still takes its result from the other, and
    /// rows already on screen keep their keys. The live cursor (`seq`) is
    /// untouched; the page's own `seq` describes the log, not what this
    /// transcript has applied. False when the page no longer joins the
    /// window (it was re-read or trimmed while the page was in flight).
    pub fn prepend_page(
        &mut self,
        page: ConversationSnapshot,
        before: u64,
        window_first_seq: Option<u64>,
        streaming: bool,
    ) -> bool {
        if self.page_cursor() != Some(before) {
            return false;
        }
        let Some(page_first) = window_first_seq.filter(|_| !page.items.is_empty()) else {
            // Nothing precedes the window after all.
            let raw = std::mem::take(&mut self.raw);
            self.hold_window(raw, before, false);
            self.revision += 1;
            return true;
        };
        let seq = self.seq;
        let first_seq = page.first_seq.max(1);
        let mut raw: Vec<Arc<Item>> = page.items.into_iter().map(Arc::new).collect();
        raw.append(&mut self.raw);
        let items = raw.iter().map(|item| Item::clone(item)).collect();
        self.snapshot_for_transport(
            ConversationSnapshot {
                seq: seq.unwrap_or(page.seq),
                first_seq: page.first_seq,
                items,
            },
            streaming,
        );
        self.seq = seq;
        // The page starts at `page_first`, so that is where the rows start.
        self.omitted = page_first > 1 || self.trimmed;
        self.hold_window(raw, page_first, page_first > first_seq);
        true
    }

    /// Fold a `sinceSeq` read onto the rows held: a linked machine's poll,
    /// where no push feed exists. The daemon returns the items whose last
    /// update is after `since` (the cursor this transcript holds), and it
    /// folds streamed assistant text and reasoning into its newest item
    /// whatever the session's transport, so the first item returned may be
    /// the newest row grown rather than a new one: it then takes that row's
    /// place instead of adding a row, even when that row was clipped to the
    /// row budget.
    ///
    /// False, leaving the transcript as it was, when the read cannot be
    /// folded: the cursor moved meanwhile, the daemon's counter went back
    /// (its log restarted), or `limit` items came back, so older unseen ones
    /// may be missing. The caller then reads the window whole.
    pub fn fold_since(
        &mut self,
        page: ConversationSnapshot,
        since: u64,
        limit: usize,
        streaming: bool,
    ) -> bool {
        if self.seq != Some(since) || page.seq < since || page.items.len() >= limit {
            return false;
        }
        if page.seq == since {
            return page.items.is_empty();
        }
        let holding = self.window_first_seq.is_some();
        for (ix, item) in page.items.into_iter().enumerate() {
            if ix == 0 && self.grow_tail(&item) {
                let mut raw = self.raw.iter_mut().rev();
                if holding && let Some(last) = raw.find(|held| !is_beside(&held.kind)) {
                    *last = Arc::new(item);
                }
                continue;
            }
            if holding {
                self.raw.push(Arc::new(item.clone()));
            }
            self.push(item, streaming);
        }
        if holding && self.trimmed {
            self.raw = Vec::new();
            self.window_first_seq = None;
        }
        self.seq = Some(page.seq);
        self.revision += 1;
        true
    }

    /// Whether `item` is the newest row grown by fragments the daemon folded
    /// into it (assistant text, or the same reasoning block: the daemon
    /// matches `item_id` exactly, an empty one included); its text then
    /// replaces the row's, which keeps its key. A row clipped to its newest
    /// [`MAX_ROW_BYTES`] cannot be matched by prefix, and only the newest
    /// item grows, so a clipped newest row of the same kind is that item.
    fn grow_tail(&mut self, item: &Item) -> bool {
        if !item.error.is_null() {
            return false;
        }
        let Some((role, text)) = item.clone().display() else {
            return false;
        };
        let item_id = crate::conversation::presentation::head(&item.item_id, 256);
        let message_id = item.message_id.as_deref().unwrap_or_default();
        let Some(ix) = self.last_said(match role {
            "Thinking" => &item_id,
            _ => message_id,
        }) else {
            return false;
        };
        let last = &mut self.rows[ix];
        let same = last.role == role
            && !last.is_error
            && match role {
                "Assistant" => last.message_id == message_id,
                "Thinking" => last.item_id == item_id,
                _ => false,
            };
        if !same || !(last.truncated || text.starts_with(&last.text)) {
            return false;
        }
        self.bytes -= last.bytes();
        let last = Arc::make_mut(last);
        let mut text = text;
        last.truncated = !self.history && truncate(&mut text, MAX_ROW_BYTES);
        last.text = text;
        self.bytes += last.bytes();
        self.enforce_bounds();
        true
    }

    /// The newest row that is no card, for more of the message (or thought)
    /// `id`. A card can stand between two pieces of one, as an engine of
    /// another version may have put it there; only an id then says that they
    /// belong together.
    fn last_said(&self, id: &str) -> Option<usize> {
        let ix = self.rows.iter().rposition(|row| row.made.is_none())?;
        (ix + 1 == self.rows.len() || !id.is_empty()).then_some(ix)
    }

    pub fn delta(&mut self, mut delta: Delta, streaming: bool) -> Fold {
        if delta.ready {
            return Fold::Unchanged;
        }
        // Told apart from the log: they apply wherever its cursor stands.
        let reacted = delta
            .reactions
            .take()
            .map_or(Fold::Unchanged, |list| self.set_reactions(list));
        delta.stamp_origins();
        if delta.reset {
            self.snapshot_for_transport(
                ConversationSnapshot {
                    seq: delta.seq,
                    first_seq: 0,
                    items: delta.items,
                },
                streaming,
            );
            return Fold::Changed;
        }
        let Some(seq) = self.seq else {
            return Fold::Gap;
        };
        if delta.seq <= seq {
            return reacted;
        }
        // Each item carries one sequence number, so a delta that straddles the
        // cursor (a snapshot read mid-batch) applies only its unseen tail.
        let Some(first) = delta.seq.checked_sub(delta.items.len() as u64) else {
            return Fold::Gap;
        };
        if first > seq {
            return Fold::Gap;
        }
        let holding = self.window_first_seq.is_some();
        for item in delta.items.into_iter().skip((seq - first) as usize) {
            if holding {
                self.raw.push(Arc::new(item.clone()));
            }
            self.push(item, streaming);
        }
        // Rows fell off the front: the held window is no longer whole, and a
        // long-lived live session must not hold its items forever.
        if holding && self.trimmed {
            self.raw = Vec::new();
            self.window_first_seq = None;
        }
        self.seq = Some(delta.seq);
        self.revision += 1;
        Fold::Changed
    }

    fn push(&mut self, item: Item, streaming: bool) {
        let cut = item.cut;
        let origin = item.origin;
        let place = item.place;
        let timestamp_ms = item
            .timestamp
            .as_deref()
            .and_then(crate::conversation::timing::parse_timestamp);
        let timestamp = item
            .timestamp
            .clone()
            .map(|s| crate::conversation::presentation::head(&s, 128));
        let result_id = if item.tool_use_id.len() <= 512 {
            item.tool_use_id.clone()
        } else {
            String::new()
        };
        if item.kind == "tool_result"
            && !result_id.is_empty()
            && let Some(row) = self
                .rows
                .iter_mut()
                .rev()
                .find(|r| r.tool.as_ref().is_some_and(|t| t.id == result_id))
        {
            self.bytes -= row.bytes();
            let row = Arc::make_mut(row);
            let tool = row.tool.as_mut().unwrap();
            tool.output = item.content;
            row.truncated |= cut;
            if !self.history {
                row.truncated |= truncate(&mut tool.output, MAX_ROW_BYTES / 2);
            }
            tool.is_error = item.is_error;
            tool.complete = true;
            tool.completed_at_ms = timestamp_ms.or(tool.completed_at_ms);
            self.bytes += row.bytes();
            self.enforce_bounds();
            return;
        }
        let mut decision = crate::conversation::decision::Decision::from_item(&item).map(Box::new);
        let mut files = None;
        if let Some(settled) = &decision {
            // On the call it settled, or replacing the same card's own row:
            // a decision told twice shows once.
            let row = self.rows.iter_mut().rev().find(|r| {
                (!result_id.is_empty() && r.tool.as_ref().is_some_and(|t| t.id == result_id))
                    || (r.tool.is_none()
                        && r.decision.as_ref().is_some_and(|d| {
                            !d.request_id.is_empty()
                                && d.request_id == settled.request_id
                                && d.at_ms == settled.at_ms
                        }))
            });
            if let Some(row) = row {
                self.bytes -= row.bytes();
                Arc::make_mut(row).decision = decision;
                self.bytes += row.bytes();
                self.enforce_bounds();
                return;
            }
        } else if item.kind == "tool_use"
            && !item.id.is_empty()
            && let Some(ix) = self
                .rows
                .iter()
                .rposition(|r| r.role == "Decision" && r.result_id == item.id)
            && let Some(early) = self.rows.remove(ix)
        {
            // A terminal agent writes a call down only after it was allowed.
            self.bytes -= early.bytes();
            decision = early.decision.clone();
            files = early.files.clone();
        }
        let tool = (item.kind == "tool_use").then(|| {
            let mut tool = crate::conversation::presentation::Tool::from_item(&item);
            if self.history {
                tool.input = serde_json::to_string(&item.input).unwrap_or_default();
                tool.clipped = false;
            }
            tool
        });
        // An empty failed result still communicates a failure, including when
        // the matching call was outside the retained conversation window.
        let empty_error = item.is_error
            && ((item.kind == "tool_result" && item.content.is_empty())
                || (item.kind == "command_output" && item.output.is_empty()));
        let questions = crate::sessions::questions::parse(&item.questions);
        let item_id = crate::conversation::presentation::head(&item.item_id, 256);
        let uuid = if item.kind == "user_message"
            && crate::sessions::session_controls::usable_uuid(&item.uuid)
        {
            item.uuid.clone()
        } else {
            String::new()
        };
        let receipt = item.receipt_uuid.clone();
        let message_id = item.message_id.clone().unwrap_or_default();
        let is_error = !item.error.is_null();
        let switch = (item.kind == "model_switch").then(|| Switch {
            model: item.model.clone().unwrap_or_default(),
            context_window: item.context_window,
            effort: item.effort.clone().unwrap_or_default(),
        });
        if let Some(files) = ChangedFiles::from_item(&item) {
            self.put_files(files, &item);
            return;
        }
        let made = Made::from_item(&item).map(Box::new);
        // Told again in the same turn, or told better: one card.
        if let Some(made) = &made
            && let Some(row) = self
                .rows
                .iter_mut()
                .rev()
                .take_while(|r| !matches!(r.role.as_str(), "You" | "Command"))
                .find(|r| r.made.as_ref().is_some_and(|old| old.same_thing(made)))
        {
            self.bytes -= row.bytes();
            let row = Arc::make_mut(row);
            if let Some(old) = &mut row.made {
                old.take((**made).clone());
                row.text = old.copy_text();
            }
            self.bytes += row.bytes();
            self.enforce_bounds();
            return;
        }
        let Some((role, text)) = item.display() else {
            return;
        };
        // Switches in a row (a model, then its thinking level) are one
        // divider: the later one's parts on top of the earlier one's.
        if let Some(switch) = &switch
            && let Some(last) = self.rows.back_mut().filter(|r| r.role == "Switch")
        {
            self.bytes -= last.bytes();
            let last = Arc::make_mut(last);
            let merged = Switch::decode(&last.item_id).then(switch.clone());
            last.text = merged.label();
            last.item_id = merged.encode();
            last.timestamp_ms = timestamp_ms.or(last.timestamp_ms);
            last.timestamp = timestamp.or(last.timestamp.take());
            self.bytes += last.bytes();
            self.enforce_bounds();
            return;
        }
        let (questions, item_id) = match role {
            "Questions" => (questions, item_id),
            "Thinking" => (Vec::new(), item_id),
            "You" if crate::sessions::session_controls::usable_uuid(&receipt) => {
                (Vec::new(), receipt)
            }
            "Switch" => (
                Vec::new(),
                switch.as_ref().map(Switch::encode).unwrap_or_default(),
            ),
            _ => (Vec::new(), String::new()),
        };
        // Reasoning streams as fragments of one item: each appends to the
        // block it belongs to, wherever the reply has got to meanwhile.
        if role == "Thinking"
            && !item_id.is_empty()
            && let Some(row) = self
                .rows
                .iter_mut()
                .rev()
                .take(16)
                .find(|r| r.role == "Thinking" && r.item_id == item_id)
        {
            self.bytes -= row.bytes();
            let row = Arc::make_mut(row);
            row.text.push_str(&text);
            if !self.history {
                row.truncated |= truncate(&mut row.text, MAX_ROW_BYTES);
            }
            row.timestamp_ms = row.timestamp_ms.or(timestamp_ms);
            row.timestamp = row.timestamp.take().or(timestamp);
            self.bytes += row.bytes();
            self.enforce_bounds();
            return;
        }
        // Stream sends are echoed without a timestamp, then the provider's
        // transcript tailer delivers the same turn with its real timestamp.
        // Merge that acknowledgement in place, including full snapshots.
        // Fresh timestamp-less sends and distinct timestamps remain separate.
        if matches!(role, "You" | "Assistant")
            && timestamp.is_some()
            && let Some(row) = self
                .rows
                .iter_mut()
                .rev()
                .take(5)
                .take_while(|r| role != "Assistant" || r.role != "You")
                .find(|r| {
                    r.role == role
                        && r.text == text
                        && (r.timestamp.is_none() || r.timestamp == timestamp)
                })
        {
            self.bytes -= row.bytes();
            let row = Arc::make_mut(row);
            row.timestamp = timestamp;
            row.timestamp_ms = timestamp_ms;
            if row.uuid.is_empty() {
                row.uuid = uuid;
            }
            // The provider's own name for it, unless the first one is
            // already reacted to.
            if !message_id.is_empty() && row.reactions.is_empty() {
                row.reactions = self.reactions.on(&message_id);
                row.message_id = message_id;
            }
            self.bytes += row.bytes();
            self.enforce_bounds();
            return;
        }
        let text = if empty_error {
            "Failed without output".into()
        } else {
            text
        };
        if text.is_empty() && tool.is_none() && questions.is_empty() {
            return;
        }
        // Only stream transports coalesce fragments; PTY transcript blocks are
        // already complete. Accumulated provider chunks replace their prefix.
        if streaming
            && role == "Assistant"
            && !is_error
            // Another message starts its own row, reacted to on its own.
            && let Some(ix) = self.last_said(&message_id)
            && let Some(last) = self
                .rows
                .get_mut(ix)
                .filter(|r| r.role == role && r.message_id == message_id && !r.is_error)
        {
            self.bytes -= last.bytes();
            let last = Arc::make_mut(last);
            last.timestamp_ms = last.timestamp_ms.or(timestamp_ms);
            last.timestamp = last.timestamp.take().or(timestamp.clone());
            if text.starts_with(&last.text) && !last.truncated {
                last.text = text;
            } else {
                last.text.push_str(&text);
            }
            last.truncated |= truncate(&mut last.text, MAX_ROW_BYTES);
            self.bytes += last.bytes();
        } else {
            let mut text = text;
            let truncated = !self.history && truncate(&mut text, MAX_ROW_BYTES);
            let id_again = tool.as_ref().is_some_and(|tool| {
                let earlier = self.rows.iter().filter_map(|row| row.tool.as_ref());
                !tool.id.is_empty() && earlier.into_iter().any(|e| e.id == tool.id)
            });
            let row = Row {
                key: self.next_key,
                role: role.into(),
                text: if let Some(t) = &tool {
                    t.name.clone()
                } else {
                    text
                },
                truncated: truncated || cut || tool.as_ref().is_some_and(|t| t.clipped),
                timestamp,
                timestamp_ms,
                tool,
                id_again,
                result_id,
                questions,
                item_id,
                uuid,
                origin,
                place,
                decision,
                reactions: self.reactions.on(&message_id),
                message_id,
                is_error,
                made,
                files,
            };
            self.bytes += row.bytes();
            self.rows.push_back(Arc::new(row));
            self.next_key += 1;
        }
        self.enforce_bounds();
    }

    /// Files that changed go with what was there when they did, and make no
    /// row: the newest row, or for what the folder showed after a turn, which
    /// can come behind the next message, that turn's last one.
    fn put_files(&mut self, files: ChangedFiles, item: &Item) {
        let mut end = self.rows.len();
        let at = item
            .timestamp
            .as_deref()
            .and_then(crate::conversation::timing::parse_timestamp);
        if let Some(at) = at.filter(|_| item.via == "folder") {
            let later = |row: &Arc<Row>| {
                let sent = row.timestamp_ms;
                let sent = sent.or_else(|| {
                    row.timestamp
                        .as_deref()
                        .and_then(crate::conversation::timing::parse_timestamp)
                });
                row.role == "You" && sent.is_some_and(|sent| sent > at)
            };
            while let Some(next) = self.rows.range(..end).rposition(later) {
                end = next;
            }
        }
        let Some(row) = end.checked_sub(1).and_then(|ix| self.rows.get_mut(ix)) else {
            return;
        };
        self.bytes -= row.bytes();
        let row = Arc::make_mut(row);
        row.files.get_or_insert_default().append(files);
        self.bytes += row.bytes();
        self.enforce_bounds();
    }

    fn enforce_bounds(&mut self) {
        if self.history {
            return;
        }
        let (rows, bytes) = if self.wide {
            (WIDE_ROWS, WIDE_TRANSCRIPT_BYTES)
        } else {
            (MAX_ROWS, MAX_TRANSCRIPT_BYTES)
        };
        while self.rows.len() > rows || self.bytes > bytes {
            self.bytes -= self
                .rows
                .pop_front()
                .expect("over budget implies a row")
                .bytes();
            self.omitted = true;
            self.trimmed = true;
        }
    }
}

/// Preserve a UTF-8 boundary and the newest content. The UI labels clipping.
fn truncate(text: &mut String, limit: usize) -> bool {
    if text.len() <= limit {
        return false;
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    // drain() would leave the original (possibly multi-megabyte) capacity
    // allocated behind a short string, defeating the retained-text budget.
    *text = text[start..].to_owned();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn items(values: Value) -> Vec<Item> {
        serde_json::from_value(values).unwrap()
    }

    /// What an agent made or touched, and kinds of a later version, come
    /// anywhere: `contracts/schemas/chat-item-cases.json`.
    #[test]
    fn nothing_beside_what_is_said_changes_it() {
        let cases = include_str!("../../../../contracts/schemas/chat-item-cases.json");
        let cases: Value = serde_json::from_str(cases).unwrap();
        let all = |key: &str| cases[key].as_array().unwrap().clone();
        let known: Vec<Value> = all("cases").iter().map(|c| c["item"].clone()).collect();
        // One item that does not fit the struct loses its whole page.
        items(json!(
            [known.clone(), all("unknown"), all("unknownFields")].concat()
        ));

        let mut beside: Vec<Value> = known;
        beside.retain(|item| item["link"].is_object());
        beside.extend(all("unknown"));
        assert!(beside.len() > 5);
        for stream in all("streams") {
            let says = stream["says"].as_array().unwrap();
            let says: Vec<_> = says
                .iter()
                .map(|said| {
                    let by = if said["by"] == "user" {
                        "You"
                    } else {
                        "Assistant"
                    };
                    (by, said["text"].as_str().unwrap().to_owned())
                })
                .collect();
            for beside in &beside {
                let of = stream["items"].as_array().unwrap().iter();
                let of = of.map(|item| if item["kind"] == "*" { beside } else { item });
                let of = items(of.cloned().collect());
                let seq = of.len() as u64;
                let mut live = Transcript::default();
                live.snapshot(ConversationSnapshot {
                    seq: 0,
                    first_seq: 0,
                    items: Vec::new(),
                });
                for (nth, item) in of.iter().enumerate() {
                    let delta =
                        json!({"session_id": "s", "seq": nth + 1, "epoch": 1, "items": [item]});
                    live.delta(serde_json::from_value(delta).unwrap(), true);
                }
                let mut read = Transcript::default();
                read.snapshot_for_transport(
                    ConversationSnapshot {
                        seq,
                        first_seq: 1,
                        items: of,
                    },
                    true,
                );
                for transcript in [live, read] {
                    // What has a card says nothing.
                    let cards = transcript.rows.iter().filter(|row| row.made.is_some());
                    let carded = Made::from_item(&items(json!([beside]))[0]).is_some();
                    let wildcards = stream["items"].as_array().unwrap().iter();
                    let wildcards = wildcards.filter(|item| item["kind"] == "*").count();
                    assert_eq!(cards.count(), if carded { wildcards } else { 0 });
                    let rows = transcript.rows.iter().filter(|row| row.made.is_none());
                    let rows: Vec<_> = rows
                        .map(|row| match row.role.as_str() {
                            // Theirs too, with a card.
                            "Questions" => ("Assistant", row.text.clone()),
                            role => (role, row.text.clone()),
                        })
                        .collect();
                    assert_eq!(rows, says, "{} {}", stream["name"], beside["kind"]);
                }
            }
        }
    }

    /// One card for a pull request however often a turn tells of it; another
    /// where a later turn does.
    #[test]
    fn a_turn_has_one_card_for_each_thing() {
        let pull_request = |action: &str, title: &str| {
            json!({"kind": "pull_request", "id": "h/o/r#1", "repo": "o/r", "number": 1,
                "title": title, "action": action,
                "link": {"open": "url", "target": "https://h/o/r/pull/1"}})
        };
        let board = |revision: u64| {
            json!({"kind": "board", "id": "b", "title": "T", "revision": revision,
                "link": {"open": "board", "target": "b"}})
        };
        let mut transcript = Transcript::default();
        transcript.snapshot(ConversationSnapshot {
            seq: 9,
            first_seq: 1,
            items: items(json!([
                {"kind": "user_message", "text": "Go"},
                pull_request("mentioned", "Of a link"),
                pull_request("attached", "Faster"),
                {"kind": "assistant_text", "text": "Made it."},
                pull_request("created", ""),
                board(1),
                board(2),
                {"kind": "user_message", "text": "Again"},
                pull_request("attached", "Faster"),
            ])),
        });
        let rows: Vec<_> = transcript.rows.iter().map(|r| r.role.as_str()).collect();
        let wanted = [
            "You",
            "Pull request",
            "Assistant",
            "Board",
            "Board",
            "You",
            "Pull request",
        ];
        assert_eq!(rows, wanted);
        let made = transcript.rows[1].made.as_deref().unwrap();
        assert!(matches!(
            &made.what,
            crate::conversation::made::What::PullRequest { created: true, title, .. }
                if title == "Faster"
        ));
        let bytes: usize = transcript.rows.iter().map(|row| row.bytes()).sum();
        assert_eq!(transcript.bytes, bytes);
    }

    /// A poll brings the last message grown, with a card already below it.
    #[test]
    fn a_since_poll_grows_the_message_above_a_card() {
        let card = json!({"kind": "agent", "id": "s", "label": "Review", "provider": "codex",
            "link": {"open": "session", "target": "s"}});
        for (id, grows) in [("m1", true), ("", false)] {
            let said =
                |text: &str| json!({"kind": "assistant_text", "text": text, "message_id": id});
            let mut transcript = Transcript::default();
            transcript.snapshot_page(
                ConversationSnapshot {
                    seq: 7,
                    first_seq: 1,
                    items: items(json!([said("Hel"), card])),
                },
                Some(6),
                true,
            );
            let grown = ConversationSnapshot {
                seq: 8,
                first_seq: 1,
                items: items(json!([said("Hello")])),
            };
            assert!(transcript.fold_since(grown, 7, 50, true));
            assert_eq!(transcript.rows.len(), if grows { 2 } else { 3 });
            // The items held for paging back say the same.
            let held: Vec<_> = transcript.raw.iter().map(|i| i.kind.as_str()).collect();
            let wanted = ["assistant_text", "agent", "assistant_text"];
            assert_eq!(held, wanted[..transcript.rows.len()]);
            if grows {
                assert_eq!(transcript.rows[0].text, "Hello");
                assert_eq!(transcript.raw[0].text, "Hello");
            }
        }
    }

    #[test]
    fn a_decision_lands_on_the_call_it_settled_in_either_order() {
        let call = json!({"kind":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}});
        let decided = json!({"kind":"decision","subject":"approval","outcome":"denied",
            "tool_use_id":"t1","request_id":"r1","note":"Not here","timestamp":"2026-01-01T00:00:00Z"});
        let result =
            json!({"kind":"tool_result","tool_use_id":"t1","content":"no","is_error":true});
        for order in [
            json!([call, decided, result]),
            json!([decided, call, result]),
            json!([call, result, decided, decided]),
        ] {
            let mut transcript = Transcript::default();
            transcript.snapshot(ConversationSnapshot {
                seq: 4,
                first_seq: 1,
                items: items(order),
            });
            assert_eq!(transcript.rows.len(), 1);
            let row = &transcript.rows[0];
            assert!(row.tool.as_ref().unwrap().is_error);
            assert_eq!(row.decision.as_ref().unwrap().note, "Not here");
            assert_eq!(transcript.bytes, row.bytes());
        }
    }

    #[test]
    fn a_decision_no_call_names_is_a_row_of_its_own_once() {
        let decided = json!({"kind":"decision","subject":"approval","outcome":"allowed",
            "tool":"Bash","summary":"ls","request_id":"r1","timestamp":"2026-01-01T00:00:00Z"});
        let later = json!({"kind":"decision","subject":"approval","outcome":"denied",
            "tool":"Bash","request_id":"r1","timestamp":"2026-01-02T00:00:00Z"});
        let mut transcript = Transcript::default();
        transcript.snapshot(ConversationSnapshot {
            seq: 3,
            first_seq: 1,
            items: items(json!([decided, decided, later])),
        });
        let texts: Vec<_> = transcript.rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["Allowed once · Bash · ls", "Denied · Bash"]);
    }

    /// A terminal agent writes a call down only after it was allowed, and what
    /// the call before it changed can come in between.
    #[test]
    fn a_call_keeps_the_files_that_came_on_its_decision() {
        let mut transcript = Transcript::default();
        transcript.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items: items(json!([
                {"kind": "user_message", "text": "Go"},
                {"kind": "decision", "subject": "approval", "outcome": "allowed",
                    "tool_use_id": "b", "tool": "Bash"},
                {"kind": "file", "id": "/w/a", "path": "/w/a", "change": "added", "via": "tool"},
                {"kind": "tool_use", "id": "b", "name": "Bash", "input": {"command": "ls"}},
            ])),
        });
        let call = transcript.rows.back().unwrap();
        assert!(call.role == "Tool" && call.decision.is_some());
        assert_eq!(call.files.as_ref().unwrap().files[0].path, "/w/a");
    }

    #[test]
    fn changed_files_go_with_their_turn_wherever_they_come() {
        let file = |path: &str, via: &str, at: u32| {
            json!({"kind": "file", "id": path, "path": path, "change": "modified", "via": via,
                "timestamp": format!("2027-01-01T10:00:{at:02}Z")})
        };
        let said = |kind: &str, text: &str, at: u32| {
            json!({"kind": kind, "text": text,
                "timestamp": format!("2027-01-01T10:00:{at:02}Z")})
        };
        let all = json!([
            // Its turn is not in reach, and nothing holds it.
            file("/w/lost", "tool", 0),
            said("user_message", "Write it", 1),
            {"kind": "tool_use", "id": "t", "name": "Edit", "input": {"file_path": "a"}},
            {"kind": "tool_result", "tool_use_id": "t", "content": "ok"},
            file("/w/a", "tool", 3),
            said("assistant_text", "Done.", 4),
            said("user_message", "Again", 10),
            // The folder was looked at after the next message was sent.
            file("/w/b", "folder", 5),
            file("/w/c", "folder", 12),
        ]);
        let mut whole = Transcript::default();
        whole.snapshot(ConversationSnapshot {
            seq: 9,
            first_seq: 1,
            items: items(all.clone()),
        });
        let held = |transcript: &Transcript| -> Vec<(String, Vec<String>)> {
            let rows = transcript.rows.iter().map(|row| {
                let files = row.files.iter().flat_map(|files| &files.files);
                (row.role.clone(), files.map(|f| f.path.clone()).collect())
            });
            rows.collect()
        };
        let want = [
            ("You", vec![]),
            ("Tool", vec!["/w/a"]),
            ("Assistant", vec!["/w/b"]),
            ("You", vec!["/w/c"]),
        ];
        let want = want.map(|(role, files)| {
            let files = files.into_iter().map(str::to_owned).collect();
            (role.to_owned(), files)
        });
        assert_eq!(held(&whole), want);
        // The same, told one by one.
        let mut live = Transcript::default();
        live.snapshot(ConversationSnapshot {
            seq: 0,
            first_seq: 1,
            items: vec![],
        });
        for (ix, item) in items(all).into_iter().enumerate() {
            let delta = Delta {
                seq: ix as u64 + 1,
                items: vec![item],
                ..Default::default()
            };
            live.delta(delta, false);
        }
        assert_eq!(held(&live), want);
        let counted = whole.rows.iter().map(|row| row.bytes()).sum::<usize>();
        assert_eq!(whole.bytes, counted);
    }

    #[test]
    fn timestamped_provider_echoes_converge_in_snapshots_and_live_deltas() {
        let user = Item {
            kind: "user_message".into(),
            text: "Try spawning an agent".into(),
            ..Default::default()
        };
        let assistant = assistant("Which task should it work on?");
        let stamp = |mut item: Item| {
            item.timestamp = Some("2026-09-30T22:03:27Z".into());
            item
        };
        let mut transcript = Transcript::default();
        transcript.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items: vec![
                user.clone(),
                stamp(user.clone()),
                assistant.clone(),
                stamp(assistant.clone()),
            ],
        });
        assert_eq!(transcript.rows.len(), 2);
        assert!(transcript.rows.iter().all(|r| r.timestamp_ms.is_some()));
        assert_eq!(
            transcript.bytes,
            transcript.rows.iter().map(|r| r.bytes()).sum::<usize>()
        );
        // Sequence cursors still count raw events, even when echoes share a row.
        assert_eq!(
            transcript.delta(
                Delta {
                    seq: 5,
                    items: vec![stamp(assistant)],
                    ..Default::default()
                },
                true
            ),
            Fold::Changed
        );
        assert_eq!(transcript.rows.len(), 2);
        assert_eq!(transcript.seq, Some(5));
        let mut repeated = stamp(user.clone());
        repeated.timestamp = Some("2026-09-30T22:04:27Z".into());
        transcript.delta(
            Delta {
                seq: 6,
                items: vec![repeated],
                ..Default::default()
            },
            true,
        );
        assert_eq!(
            transcript.rows.len(),
            3,
            "a genuine repeat with a new timestamp survives"
        );
        transcript.delta(
            Delta {
                seq: 8,
                items: vec![user.clone(), user],
                ..Default::default()
            },
            true,
        );
        assert_eq!(transcript.rows.len(), 5, "two fresh sends remain distinct");
    }

    /// An older page lands by cursor: folded with the held window, so a tool
    /// call on the page takes its result from the window, live deltas keep
    /// their cursor, and rows on screen keep their keys.
    #[test]
    fn an_older_page_folds_across_the_seam_and_keeps_the_live_cursor() {
        let items =
            |value: serde_json::Value| -> Vec<Item> { serde_json::from_value(value).unwrap() };
        let mut transcript = Transcript::default();
        // The log holds 6 items; the window is its newest two (seq 5..6): a
        // result whose call is on the page before, and the reply after it.
        transcript.snapshot_page(
            ConversationSnapshot {
                seq: 6,
                first_seq: 1,
                items: items(serde_json::json!([
                    {"kind":"tool_result","tool_use_id":"t1","content":"3 files"},
                    {"kind":"assistant_text","text":"Three files changed."}
                ])),
            },
            Some(5),
            false,
        );
        assert!(transcript.has_older);
        assert_eq!(transcript.page_cursor(), Some(5));
        assert!(
            transcript.rows.iter().all(|r| r.tool.is_none()),
            "the call is not in the window, so there is no tool row yet"
        );
        let reply_key = transcript.rows.back().unwrap().key;
        // A live delta arrives before the page does.
        assert_eq!(
            transcript.delta(
                Delta {
                    seq: 7,
                    items: vec![Item {
                        kind: "user_message".into(),
                        text: "Thanks".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                false
            ),
            Fold::Changed
        );
        // A page for some other window is refused and changes nothing.
        let before = transcript.rows.len();
        assert!(!transcript.prepend_page(
            ConversationSnapshot {
                seq: 7,
                first_seq: 1,
                items: items(serde_json::json!([{"kind":"user_message","text":"stale"}])),
            },
            4,
            Some(3),
            false,
        ));
        assert_eq!(transcript.rows.len(), before);
        // The page before seq 5: items 3..4 (the question and the tool call).
        assert!(transcript.prepend_page(
            ConversationSnapshot {
                seq: 9,
                first_seq: 1,
                items: items(serde_json::json!([
                    {"kind":"user_message","text":"What changed?"},
                    {"kind":"tool_use","id":"t1","name":"Bash","input":{"command":"git status"}}
                ])),
            },
            5,
            Some(3),
            false,
        ));
        let texts: Vec<&str> = transcript.rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts.first(), Some(&"What changed?"));
        assert_eq!(texts.last(), Some(&"Thanks"));
        let tool = transcript
            .rows
            .iter()
            .find_map(|r| r.tool.as_ref())
            .expect("the call arrived with the page");
        assert!(tool.complete, "and took its result from the window held");
        assert_eq!(tool.output, "3 files");
        assert_eq!(
            transcript
                .rows
                .iter()
                .find(|r| r.text == "Three files changed.")
                .unwrap()
                .key,
            reply_key,
            "rows already on screen keep their keys"
        );
        // The page's own seq (9) is the log's, not what was applied here.
        assert_eq!(transcript.seq, Some(7));
        assert_eq!(transcript.delta(delta(8, "next"), false), Fold::Changed);
        assert!(transcript.has_older && transcript.omitted);
        assert_eq!(transcript.page_cursor(), Some(3));
        // The last page reaches the first retained item: nothing is older.
        assert!(transcript.prepend_page(
            ConversationSnapshot {
                seq: 9,
                first_seq: 1,
                items: items(serde_json::json!([
                    {"kind":"user_message","text":"first"},
                    {"kind":"assistant_text","text":"second"}
                ])),
            },
            3,
            Some(1),
            false,
        ));
        assert!(!transcript.has_older && !transcript.omitted);
        assert_eq!(transcript.page_cursor(), None);
        assert_eq!(transcript.rows.front().unwrap().text, "first");
        assert_eq!(
            transcript.bytes,
            transcript.rows.iter().map(|r| r.bytes()).sum::<usize>()
        );
    }

    /// A chat read back to its first message, and then whole again by size: the
    /// shorter read takes the place of what it holds only. Of another log, it
    /// is all there is.
    #[test]
    fn a_shorter_read_of_a_chat_read_back_keeps_what_was_further_up() {
        let page = |from: u64, to: u64, epoch: Option<u64>| {
            let ids: Vec<u64> = (from..=to).collect();
            let items = ids
                .iter()
                .map(|n| json!({"kind":"user_message","text":format!("m{n}")}));
            let items: Vec<_> = items.collect();
            let reply = json!({"seq":to,"first_seq":1,"item_ids":ids,"items":items,"epoch":epoch});
            ConversationSnapshot::from_reply(reply).unwrap().0
        };
        let shown = |t: &Transcript| {
            let text = |at: usize| t.rows[at].text.clone();
            (t.rows.len(), text(0), text(t.rows.len() - 1))
        };
        let mut t = Transcript::default();
        t.snapshot_page(page(7, 9, Some(1)), Some(7), false);
        t.widen();
        assert!(t.prepend_page(page(1, 6, Some(1)), 7, Some(1), false));
        assert!(!t.has_older);
        t.snapshot_page(page(5, 12, Some(1)), Some(5), false);
        assert_eq!(shown(&t), (12, "m1".into(), "m12".into()));
        assert!(!t.has_older);
        // Stopped since: its chat has no live log.
        t.snapshot_page(page(11, 12, None), Some(11), false);
        assert_eq!(shown(&t), (12, "m1".into(), "m12".into()));
        // Gone back to m8, and on from there.
        t.snapshot_page(page(6, 8, None), Some(6), false);
        assert_eq!(shown(&t), (8, "m1".into(), "m8".into()));
        t.snapshot_page(page(6, 9, Some(2)), Some(6), false);
        t.snapshot_page(page(7, 9, Some(3)), Some(7), false);
        assert_eq!(shown(&t), (3, "m7".into(), "m9".into()));
        assert!(t.has_older);
    }

    /// A held transcript of eight tool rows and a reply streamed as
    /// fragments the daemon folded into one item.
    fn polled(seq: u64, reply: &str) -> Transcript {
        let mut items: Vec<Item> = (0..8)
            .map(|i| {
                serde_json::from_value(
                    json!({"kind":"tool_use","id":format!("t{i}"),"name":"Read"}),
                )
                .unwrap()
            })
            .collect();
        items.push(assistant(reply));
        let mut transcript = Transcript::default();
        transcript.snapshot_page(
            ConversationSnapshot {
                seq,
                first_seq: 1,
                items,
            },
            None,
            true,
        );
        transcript
    }

    fn texts(transcript: &Transcript) -> Vec<String> {
        transcript.rows.iter().map(|r| r.text.clone()).collect()
    }

    fn since(seq: u64, items: Vec<Item>) -> ConversationSnapshot {
        ConversationSnapshot {
            seq,
            first_seq: 1,
            items,
        }
    }

    /// Sequence numbers count fragments, not items: a poll from the held
    /// cursor gets only what changed after it, and nothing held repeats.
    #[test]
    fn a_since_poll_folds_coalesced_fragments_without_repeating_rows() {
        // "done" arrived as 4 fragments: 8 tools + 4 = seq 12.
        let mut transcript = polled(12, "done");
        let tool: Item =
            serde_json::from_value(json!({"kind":"tool_use","id":"x","name":"Bash"})).unwrap();
        // Then tool x (13) and "finished" in 3 fragments (14..16).
        assert!(transcript.fold_since(since(16, vec![tool, assistant("finished")]), 12, 200, true));
        let rows = texts(&transcript);
        assert_eq!(rows.len(), 11);
        assert_eq!(rows[8..], ["done", "Bash", "finished"]);
        assert_eq!(transcript.seq, Some(16));
        // Caught up: nothing changes.
        let revision = transcript.revision;
        assert!(transcript.fold_since(since(16, vec![]), 16, 200, true));
        assert_eq!(transcript.revision, revision);
    }

    /// The newest item grown by more fragments replaces its row, keeping
    /// its key; so does the same reasoning block.
    #[test]
    fn a_since_poll_grows_the_trailing_item_in_place() {
        let mut transcript = polled(10, "do");
        let key = transcript.rows.back().unwrap().key;
        assert!(transcript.fold_since(since(12, vec![assistant("done")]), 10, 200, true));
        assert_eq!(texts(&transcript).len(), 9);
        let last = transcript.rows.back().unwrap();
        assert_eq!((last.text.as_str(), last.key), ("done", key));

        let think = |text: &str| -> Item {
            serde_json::from_value(json!({"kind":"reasoning","item_id":"r1","text":text})).unwrap()
        };
        assert!(transcript.fold_since(since(13, vec![think("Let me")]), 12, 200, true));
        assert!(transcript.fold_since(since(15, vec![think("Let me look")]), 13, 200, true));
        assert_eq!(texts(&transcript)[9..], ["Let me look"]);
        assert_eq!(
            transcript.bytes,
            transcript.rows.iter().map(|r| r.bytes()).sum::<usize>()
        );
    }

    /// The daemon folds fragments whatever the transport, so a session
    /// that does not stream here still grows its newest row in place.
    #[test]
    fn a_since_poll_grows_the_trailing_item_without_a_stream_transport() {
        let mut transcript = Transcript::default();
        transcript.snapshot_page(since(3, vec![assistant("do")]), None, false);
        let key = transcript.rows[0].key;
        assert!(transcript.fold_since(since(5, vec![assistant("done")]), 3, 200, false));
        assert_eq!(texts(&transcript), ["done"]);
        assert_eq!(transcript.rows[0].key, key);
    }

    /// A reply read with `clip` lists what the engine cut: those results'
    /// rows are labelled though what arrived is within the row budget.
    /// Cut inputs (not asked for) and unknown indexes mark nothing; a reply
    /// without the list is from an engine that ignored `clip`.
    #[test]
    fn items_the_engine_cut_are_labelled_as_clipped() {
        let reply = json!({"seq":4,"first_seq":1,"items":[
            {"kind":"tool_use","id":"t1","name":"Bash","input":{"command":"make"}},
            {"kind":"tool_result","tool_use_id":"t1","content":"...ok"},
            {"kind":"command_output","output":"tail of a long run"},
            {"kind":"command_output","output":"short"}
        ],"clipped":[
            {"index":0,"input_strings":1},
            {"index":1,"result_chars":900000},
            {"index":2,"result_chars":700000},
            {"index":9,"result_chars":1}
        ]});
        let (snapshot, cut) = ConversationSnapshot::from_reply(reply.clone()).unwrap();
        assert_eq!(cut, Some(3));
        let mut transcript = Transcript::default();
        transcript.snapshot(snapshot);
        let labelled = transcript
            .rows
            .iter()
            .map(|row| row.truncated)
            .collect::<Vec<_>>();
        assert_eq!(labelled, [true, true, false]);

        let mut unlisted = reply;
        unlisted.as_object_mut().unwrap().remove("clipped");
        let (snapshot, cut) = ConversationSnapshot::from_reply(unlisted).unwrap();
        assert_eq!(cut, None);
        assert!(snapshot.items.iter().all(|item| !item.cut));
    }

    /// A newest row clipped to the row budget comes back whole and longer:
    /// it is updated in place, keeping the new end, never repeated.
    #[test]
    fn a_since_poll_updates_a_clipped_trailing_row_in_place() {
        let long = "a".repeat(MAX_ROW_BYTES + 1000);
        let mut transcript = polled(10, &long);
        let rows = transcript.rows.len();
        let key = transcript.rows.back().unwrap().key;
        assert!(transcript.rows.back().unwrap().truncated);
        let grown = format!("{long} and the end");
        assert!(transcript.fold_since(since(14, vec![assistant(&grown)]), 10, 200, true));
        assert_eq!(transcript.rows.len(), rows);
        let last = transcript.rows.back().unwrap();
        assert_eq!(last.key, key);
        assert!(last.truncated);
        assert!(last.text.ends_with(" and the end"));
        assert!(last.text.len() <= MAX_ROW_BYTES);
        assert_eq!(
            transcript.bytes,
            transcript.rows.iter().map(|r| r.bytes()).sum::<usize>()
        );
    }

    /// Reasoning without an `item_id` is folded by the daemon all the same
    /// (it matches ids exactly), so it grows the previous reasoning row.
    #[test]
    fn a_since_poll_grows_reasoning_without_an_item_id() {
        let think = |text: &str| -> Item {
            serde_json::from_value(json!({"kind":"reasoning","text":text})).unwrap()
        };
        let mut transcript = Transcript::default();
        transcript.snapshot_page(since(2, vec![think("Let me")]), None, true);
        assert!(transcript.fold_since(since(4, vec![think("Let me look")]), 2, 200, true));
        assert_eq!(texts(&transcript), ["Let me look"]);
        // A reasoning block with its own id stays its own row.
        let other: Item =
            serde_json::from_value(json!({"kind":"reasoning","item_id":"r2","text":"Next"}))
                .unwrap();
        assert!(transcript.fold_since(since(5, vec![other]), 4, 200, true));
        assert_eq!(texts(&transcript), ["Let me look", "Next"]);
    }

    /// A read that cannot be folded leaves the rows held, older pages
    /// included, for the caller to re-read the window: more than a page went
    /// by, the counter went back, or the cursor moved.
    #[test]
    fn a_since_poll_that_does_not_join_changes_nothing() {
        let mut transcript = polled(12, "done");
        let before = texts(&transcript);
        let page: Vec<Item> = (0..3).map(|i| assistant(&format!("p{i}"))).collect();
        assert!(!transcript.fold_since(since(400, page.clone()), 12, 3, true));
        assert!(!transcript.fold_since(since(5, vec![]), 12, 200, true));
        assert!(!transcript.fold_since(since(20, page), 11, 200, true));
        assert_eq!(texts(&transcript), before);
        assert_eq!(transcript.seq, Some(12));
    }

    fn assistant(text: &str) -> Item {
        Item {
            kind: "assistant_text".into(),
            text: text.into(),
            ..Default::default()
        }
    }

    fn delta(seq: u64, text: &str) -> Delta {
        Delta {
            seq,
            items: vec![assistant(text)],
            ..Default::default()
        }
    }

    /// Codex's async questions and driver notices arrive as `assistant_text`
    /// but are rows of their own: streamed text never merges into them, nor
    /// they into it, from a delta or a full snapshot.
    #[test]
    fn async_questions_and_notices_never_merge_with_streamed_text() {
        let items: Vec<Item> = serde_json::from_value(serde_json::json!([
            {"kind":"assistant_text","text":"Looking."},
            {"kind":"assistant_text","text":"Which DB?\n1. Postgres","questions":[{"title":"Which DB?","options":["Postgres"]}],"async":true,"item_id":"q-1"},
            {"kind":"assistant_text","text":" More"},
            {"kind":"assistant_text","text":"An MCP server asked for input","notice":true},
            {"kind":"assistant_text","text":" and more"}
        ]))
        .unwrap();
        let mut live = Transcript::default();
        live.snapshot_for_transport(
            ConversationSnapshot {
                seq: 0,
                first_seq: 1,
                items: Vec::new(),
            },
            true,
        );
        for (n, item) in items.iter().cloned().enumerate() {
            live.delta(
                Delta {
                    seq: n as u64 + 1,
                    items: vec![item],
                    ..Default::default()
                },
                true,
            );
        }
        let mut read = Transcript::default();
        read.snapshot_for_transport(
            ConversationSnapshot {
                seq: 5,
                first_seq: 1,
                items,
            },
            true,
        );
        for transcript in [live, read] {
            let rows = transcript
                .rows
                .iter()
                .map(|r| (r.role.as_str(), r.text.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(
                rows,
                [
                    ("Assistant", "Looking."),
                    ("Questions", "Which DB?\n1. Postgres"),
                    ("Assistant", " More"),
                    ("Notice", "An MCP server asked for input"),
                    ("Assistant", " and more"),
                ]
            );
            let questions = &transcript.rows[1];
            assert_eq!(questions.item_id, "q-1");
            assert_eq!(questions.questions[0].options, ["Postgres"]);
        }
    }

    #[test]
    fn token_deltas_held_during_a_read_fold_into_one() {
        let mut held = Vec::new();
        for seq in 1..=500 {
            assert_eq!(buffer_delta(&mut held, delta(seq, "x")), 1);
        }
        assert_eq!(held[0].seq, 500);
        assert_eq!(held[0].items.len(), 500);
        // A gap or a reset starts a new held delta rather than corrupting the run.
        assert_eq!(buffer_delta(&mut held, delta(502, "y")), 2);
        let reset = Delta {
            reset: true,
            ..delta(1, "z")
        };
        assert_eq!(buffer_delta(&mut held, reset), 3);
        assert_eq!(buffer_delta(&mut held, delta(2, "w")), 4);
    }

    #[test]
    fn held_deltas_straddling_a_snapshot_apply_only_their_unseen_tail() {
        let mut held = Vec::new();
        for (seq, text) in [(3, "c"), (4, "d"), (5, "e")] {
            buffer_delta(&mut held, delta(seq, text));
        }
        let mut t = Transcript::default();
        // The read landed after seq 4 was produced but before seq 5.
        t.snapshot_for_transport(
            ConversationSnapshot {
                seq: 4,
                first_seq: 1,
                items: vec![
                    assistant("a"),
                    assistant("b"),
                    assistant("c"),
                    assistant("d"),
                ],
            },
            true,
        );
        let key = t.rows[0].key;
        assert_eq!(t.delta(held.remove(0), true), Fold::Changed);
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].text, "abcde");
        assert_eq!(t.rows[0].key, key);
        assert_eq!(t.seq, Some(5));
        // A delta starting past the cursor is still a gap.
        assert_eq!(t.delta(delta(7, "g"), true), Fold::Gap);
    }

    #[test]
    fn stream_snapshot_and_reset_preserve_markdown_across_fragments() {
        let parts = vec![
            assistant("Both scouts are running:\n- **Workspacer"),
            assistant(" child:** WS feature scout\n- **Native subagent:** native_scout"),
        ];
        let mut t = Transcript::default();
        t.snapshot_for_transport(
            ConversationSnapshot {
                seq: 2,
                first_seq: 1,
                items: parts.clone(),
            },
            true,
        );
        assert_eq!(t.rows.len(), 1);
        assert_eq!(
            t.rows[0].text,
            "Both scouts are running:\n- **Workspacer child:** WS feature scout\n- **Native subagent:** native_scout"
        );
        let key = t.rows[0].key;
        t.delta(
            Delta {
                seq: 2,
                reset: true,
                items: parts.clone(),
                ..Default::default()
            },
            true,
        );
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].key, key);
        t.snapshot(ConversationSnapshot {
            seq: 2,
            first_seq: 1,
            items: parts,
        });
        assert_eq!(t.rows.len(), 2, "PTY blocks remain separate");
    }

    #[test]
    fn coalesced_snapshot_sequence_is_not_row_count() {
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 100,
            first_seq: 1,
            items: vec![assistant("hello")],
        });
        assert_eq!(t.delta(delta(101, " world"), true), Fold::Changed);
        assert_eq!(t.rows[0].text, "hello world");
        assert_eq!(t.delta(delta(101, " world"), true), Fold::Unchanged);
        assert_eq!(t.delta(delta(103, "lost"), true), Fold::Gap);
        assert_eq!(t.seq, Some(101));
    }

    #[test]
    fn reset_can_move_sequence_backwards_and_accumulated_chunks_replace() {
        let mut t = Transcript::default();
        t.delta(
            Delta {
                seq: 40,
                reset: true,
                items: vec![assistant("old")],
                ..Default::default()
            },
            true,
        );
        t.delta(
            Delta {
                seq: 1,
                reset: true,
                items: vec![assistant("new")],
                ..Default::default()
            },
            true,
        );
        t.delta(delta(2, "new text"), true);
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].text, "new text");
    }

    #[test]
    fn bounded_history_preserves_utf8_and_published_rows() {
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![assistant("hello")],
        });
        let before = t.clone();
        t.delta(delta(2, " world"), true);
        assert_eq!(before.rows[0].text, "hello");
        for _ in 0..3_000 {
            t.push(assistant(&"🦀".repeat(20_000)), false);
        }
        assert!(t.rows.len() <= MAX_ROWS);
        assert!(t.bytes <= MAX_TRANSCRIPT_BYTES);
        assert!(
            t.rows
                .iter()
                .all(|r| r.text.len() <= MAX_ROW_BYTES && r.truncated)
        );
        assert!(t.omitted);
        assert!(t.rows.iter().all(|r| r.text.capacity() <= MAX_ROW_BYTES));
    }

    #[test]
    fn tools_pair_by_id_preserve_empty_errors_and_survive_refresh() {
        let items = vec![
            Item {
                kind: "tool_use".into(),
                id: "a".into(),
                name: "Read".into(),
                input: json!({"file_path":"a.rs"}),
                ..Default::default()
            },
            Item {
                kind: "tool_use".into(),
                id: "b".into(),
                name: "Edit".into(),
                input: json!({"file_path":"b.rs","old_string":"a","new_string":"b"}),
                ..Default::default()
            },
            Item {
                kind: "tool_result".into(),
                tool_use_id: "b".into(),
                content: "".into(),
                is_error: true,
                ..Default::default()
            },
            Item {
                kind: "tool_result".into(),
                tool_use_id: "a".into(),
                content: "1 code".into(),
                ..Default::default()
            },
        ];
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items: items.clone(),
        });
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[0].tool.as_ref().unwrap().output, "1 code");
        assert!(t.rows[1].tool.as_ref().unwrap().is_error);
        assert!(t.rows[1].tool.as_ref().unwrap().complete);
        let before = t.rows[0].clone();
        t.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items,
        });
        assert!(Arc::ptr_eq(&before, &t.rows[0]));
        assert_eq!(t.bytes, t.rows.iter().map(|r| r.bytes()).sum::<usize>());
        assert_eq!(
            t.delta(
                Delta {
                    seq: 5,
                    items: vec![Item {
                        kind: "tool_result".into(),
                        tool_use_id: "evicted".into(),
                        content: "Still visible".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                true
            ),
            Fold::Changed
        );
        assert_eq!(t.rows.back().unwrap().text, "Still visible");
    }

    #[test]
    fn a_later_call_under_the_id_of_an_earlier_one_is_told_apart() {
        let turn = |n: &str| {
            [
                Item {
                    kind: "tool_use".into(),
                    id: "call_0".into(),
                    name: "Bash".into(),
                    ..Default::default()
                },
                Item {
                    kind: "tool_result".into(),
                    tool_use_id: "call_0".into(),
                    content: n.into(),
                    ..Default::default()
                },
            ]
        };
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items: [turn("one"), turn("two")].concat(),
        });
        let calls = t.rows.iter().map(|row| {
            let output = row.tool.as_ref().unwrap().output.as_str();
            (output, row.id_again)
        });
        assert!(calls.eq([("one", false), ("two", true)]));
    }

    #[test]
    fn failed_results_outside_the_window_and_command_stderr_stay_visible() {
        let mut transcript = Transcript::default();
        transcript.snapshot(ConversationSnapshot {
            seq: 3,
            first_seq: 10,
            items: vec![
                Item {
                    kind: "tool_result".into(),
                    tool_use_id: "missing".into(),
                    is_error: true,
                    ..Default::default()
                },
                Item {
                    kind: "command_output".into(),
                    output: "permission denied".into(),
                    is_error: true,
                    ..Default::default()
                },
                Item {
                    kind: "command_output".into(),
                    is_error: true,
                    ..Default::default()
                },
            ],
        });
        assert_eq!(transcript.rows.len(), 3);
        assert_eq!(transcript.rows[0].role, "Tool error");
        assert_eq!(transcript.rows[0].text, "Failed without output");
        assert_eq!(transcript.rows[1].role, "Command error");
        assert_eq!(transcript.rows[1].text, "permission denied");
        assert_eq!(transcript.rows[2].text, "Failed without output");
    }

    #[test]
    fn structured_payloads_obey_the_transcript_budget() {
        let mut t = Transcript::default();
        for n in 0..100 {
            t.push(
                Item {
                    kind: "tool_use".into(),
                    id: n.to_string(),
                    name: "Write".into(),
                    input: json!({"content":"x".repeat(100000)}),
                    ..Default::default()
                },
                false,
            );
            t.push(
                Item {
                    kind: "tool_result".into(),
                    tool_use_id: n.to_string(),
                    content: "y".repeat(100000),
                    ..Default::default()
                },
                false,
            );
        }
        assert!(t.bytes <= MAX_TRANSCRIPT_BYTES);
        assert!(t.omitted);
        assert!(t.rows.iter().all(|r| r.truncated));
        assert_eq!(t.bytes, t.rows.iter().map(|r| r.bytes()).sum::<usize>());
    }

    #[test]
    fn message_times_keep_stream_start_and_join_tool_completion() {
        let start = "2026-09-27T12:00:00Z";
        let end = "2026-09-27T12:00:07Z";
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![Item {
                kind: "assistant_text".into(),
                text: "Hello".into(),
                timestamp: Some(start.into()),
                ..Default::default()
            }],
        });
        t.delta(
            Delta {
                seq: 2,
                items: vec![Item {
                    kind: "assistant_text".into(),
                    text: " world".into(),
                    timestamp: Some(end.into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            true,
        );
        assert_eq!(
            t.rows[0].timestamp_ms,
            crate::conversation::timing::parse_timestamp(start)
        );
        t.push(
            Item {
                kind: "tool_use".into(),
                id: "t1".into(),
                name: "Read".into(),
                timestamp: Some(start.into()),
                ..Default::default()
            },
            false,
        );
        t.push(
            Item {
                kind: "tool_result".into(),
                tool_use_id: "t1".into(),
                content: "result".into(),
                timestamp: Some(end.into()),
                ..Default::default()
            },
            false,
        );
        assert_eq!(
            t.rows[1].timestamp_ms,
            crate::conversation::timing::parse_timestamp(start)
        );
        assert_eq!(
            t.rows[1].tool.as_ref().unwrap().completed_at_ms,
            crate::conversation::timing::parse_timestamp(end)
        );
        let missing: Item =
            serde_json::from_value(json!({"kind":"user_message","text":"legacy"})).unwrap();
        assert!(missing.timestamp.is_none());
    }

    #[test]
    fn reseeding_history_preserves_unchanged_rows_and_streaming_identity() {
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 2,
            first_seq: 1,
            items: vec![assistant("First"), assistant("Second")],
        });
        let before = t.clone();
        t.snapshot(ConversationSnapshot {
            seq: 3,
            first_seq: 1,
            items: vec![assistant("First"), assistant("Second grows")],
        });
        assert!(Arc::ptr_eq(&t.rows[0], &before.rows[0]));
        assert!(!Arc::ptr_eq(&t.rows[1], &before.rows[1]));
        assert_eq!(t.rows[1].key, before.rows[1].key);
        assert_eq!(before.rows[1].text, "Second");
    }

    #[test]
    fn reasoning_fragments_fold_by_item_and_never_into_the_reply() {
        let thinking = |id: &str, text: &str| {
            serde_json::from_value::<Item>(json!({"kind":"reasoning","item_id":id,"text":text}))
                .unwrap()
        };
        let mut t = Transcript::default();
        t.snapshot_for_transport(
            ConversationSnapshot {
                seq: 1,
                first_seq: 1,
                items: vec![thinking("m1:0", "Reading the ")],
            },
            true,
        );
        for (seq, item) in [
            (2, thinking("m1:0", "parser first.")),
            (3, assistant("Here is the fix.")),
            (4, thinking("m1:0", " Then the tests.")),
            (5, assistant(" Done.")),
        ] {
            t.delta(
                Delta {
                    seq,
                    items: vec![item],
                    ..Default::default()
                },
                true,
            );
        }
        let roles: Vec<_> = t.rows.iter().map(|r| r.role.as_str()).collect();
        assert_eq!(roles, ["Thinking", "Assistant"]);
        assert_eq!(t.rows[0].text, "Reading the parser first. Then the tests.");
        assert_eq!(t.rows[1].text, "Here is the fix. Done.");
        assert_eq!(t.bytes, t.rows.iter().map(|r| r.bytes()).sum::<usize>());
        // A reseed keeps the growing block's key.
        let key = t.rows[0].key;
        t.snapshot_for_transport(
            ConversationSnapshot {
                seq: 6,
                first_seq: 1,
                items: vec![thinking(
                    "m1:0",
                    "Reading the parser first. Then the tests. More",
                )],
            },
            true,
        );
        assert_eq!(t.rows[0].key, key);
        // Another block is its own row.
        t.delta(
            Delta {
                seq: 7,
                items: vec![thinking("m2:0", "Second thought")],
                ..Default::default()
            },
            true,
        );
        assert_eq!(t.rows.len(), 2);
    }

    /// A switch is a divider of its own; a model then its thinking level
    /// (two calls, nothing between them) read as one, and a later switch
    /// after a message is another.
    #[test]
    fn model_switches_are_dividers_that_merge_when_adjacent() {
        let items: Vec<Item> = serde_json::from_value(json!([
            {"kind":"user_message","text":"first"},
            {"kind":"model_switch","model":"opus","context_window":1000000},
            {"kind":"model_switch","effort":"high"},
            {"kind":"user_message","text":"second"},
            {"kind":"model_switch","effort":"low","model":null},
            {"kind":"model_switch","contextWindow":200000}
        ]))
        .unwrap();
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 6,
            first_seq: 1,
            items,
        });
        let rows: Vec<_> = t
            .rows
            .iter()
            .map(|r| (r.role.as_str(), r.text.as_str()))
            .collect();
        let opus = crate::launch::model_catalog::model_display_name("opus");
        assert_eq!(
            rows,
            [
                ("You", "first"),
                (
                    "Switch",
                    format!("Switched to {opus} · 1M · High thinking").as_str()
                ),
                ("You", "second"),
                ("Switch", "Context window: 200K · Thinking level: Low"),
            ]
        );
    }

    #[test]
    fn compaction_dividers_and_user_uuids_come_through() {
        let items: Vec<Item> = serde_json::from_value(json!([
            {"kind":"user_message","text":"first","uuid":"6f1c2e1a-0b5e-4bd8-9f7e-2d6a8a1b9c3d"},
            {"kind":"compaction","trigger":"auto","pre_tokens":25000,"post_tokens":2800},
            {"kind":"user_message","text":"steered"},
            {"kind":"user_message","text":"bad id","uuid":"not a uuid"}
        ]))
        .unwrap();
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 4,
            first_seq: 1,
            items,
        });
        assert_eq!(t.rows[0].uuid, "6f1c2e1a-0b5e-4bd8-9f7e-2d6a8a1b9c3d");
        assert_eq!(t.rows[1].role, "Compaction");
        assert_eq!(
            t.rows[1].text,
            "Context compacted (auto) · 25k → 2.8k tokens"
        );
        assert_eq!(t.rows[2].uuid, "");
        assert_eq!(t.rows[3].uuid, "");
        // The transcript tailer's timestamped echo carries the uuid in.
        let echo = Item {
            kind: "user_message".into(),
            text: "steered".into(),
            uuid: "u-2".into(),
            timestamp: Some("2026-10-14T10:00:00Z".into()),
            ..Default::default()
        };
        t.delta(
            Delta {
                seq: 5,
                items: vec![echo],
                ..Default::default()
            },
            true,
        );
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[2].uuid, "u-2");
    }

    /// A read's `item_ids` name each item by the sequence it was first
    /// pushed at, in its log's epoch, and a delta's items are named by
    /// their own sequences. A reseed keeps each row's key by that name,
    /// though the window moved and fragments were coalesced in between, so
    /// no row is remounted; what the content heuristic alone would lose.
    #[test]
    fn rows_keep_their_keys_by_the_engines_item_ids_across_coalescing() {
        let reply = |seq: u64, items: Value, ids: Value, epoch: Option<u64>| {
            let mut reply = json!({"seq":seq,"first_seq":1,"items":items,"item_ids":ids});
            if let Some(epoch) = epoch {
                reply["epoch"] = json!(epoch);
            }
            ConversationSnapshot::from_reply(reply).unwrap().0
        };
        let mut t = Transcript::default();
        // A timestamp-free reply first (1), then a question (2), then a
        // reply streamed as fragments (3 and 4), not coalesced here.
        t.snapshot(reply(
            2,
            json!([{"kind":"assistant_text","text":"earlier"},
                   {"kind":"user_message","text":"q"}]),
            json!([1, 2]),
            Some(7),
        ));
        assert_eq!(t.rows[1].origin, Some((7, 2)));
        for (seq, text) in [(3, "a"), (4, "b")] {
            let mut fragment = delta(seq, text);
            fragment.epoch = Some(7);
            assert_eq!(t.delta(fragment, false), Fold::Changed);
        }
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[2].origin, Some((7, 3)));
        let (question, reply_key) = (t.rows[1].key, t.rows[2].key);
        // A narrower read: the engine folded 4 into 3, and the window no
        // longer starts at 1, so the reply is no longer where it was.
        t.snapshot(reply(
            4,
            json!([{"kind":"user_message","text":"q"},
                   {"kind":"assistant_text","text":"ab"}]),
            json!([2, 3]),
            Some(7),
        ));
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[0].key, question);
        assert_eq!((t.rows[1].text.as_str(), t.rows[1].key), ("ab", reply_key));

        // A rebuilt log numbers from 1 again: its names say nothing of the
        // old epoch's rows, and the content match decides as before.
        t.snapshot(reply(
            4,
            json!([{"kind":"user_message","text":"other"},
                   {"kind":"assistant_text","text":"ab"}]),
            json!([2, 3]),
            Some(8),
        ));
        assert_ne!(t.rows[0].key, question, "another item, another row");
        assert_eq!(t.rows[1].key, reply_key, "the same reply, by its content");

        // An older hub names nothing: matching falls back to content.
        let mut old = Transcript::default();
        old.snapshot(reply(
            1,
            json!([{"kind":"user_message","text":"q"}]),
            json!([]),
            Some(7),
        ));
        assert_eq!(
            old.rows[0].origin, None,
            "ids that do not line up are not used"
        );
        let key = old.rows[0].key;
        old.snapshot(reply(
            1,
            json!([{"kind":"user_message","text":"q"}]),
            json!([1]),
            None,
        ));
        assert_eq!(old.rows[0].origin, None, "no epoch, no name");
        assert_eq!(old.rows[0].key, key);
    }

    /// Held deltas of another epoch are not merged into one: their items
    /// are named in their own epochs.
    #[test]
    fn held_deltas_merge_only_within_one_epoch() {
        let mut held = Vec::new();
        let in_epoch = |seq, epoch| Delta {
            epoch: Some(epoch),
            ..delta(seq, "x")
        };
        assert_eq!(buffer_delta(&mut held, in_epoch(1, 7)), 1);
        assert_eq!(buffer_delta(&mut held, in_epoch(2, 7)), 1);
        assert_eq!(buffer_delta(&mut held, in_epoch(3, 8)), 2);
    }
}
