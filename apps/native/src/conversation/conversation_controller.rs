//! The Conversation context's part of the controller loop: reading the
//! selected session's timeline (and a subagent's), paging older items in,
//! folding live deltas, and holding transcripts for a quick switch back.
use anyhow::Result;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::controller::*;
use crate::conversation::reactions::ReactionList;
use crate::conversation::state::ReadBackEnd;
use crate::conversation::transcript::{
    ConversationSnapshot, Delta, Fold, MAX_ROWS, MAX_TRANSCRIPT_BYTES, Transcript,
};
use crate::kernel::methods;
use crate::sessions::state::ChildTarget;
use crate::wire::dto::conversation::PageHeader;

/// A settled transcript left by a switch (to another session, or between a
/// parent and its subagent) in this connection epoch. Going back shows it at
/// once while the usual fenced read reconciles it in place.
pub(crate) struct Held {
    pub(crate) epoch: u64,
    pub(crate) transcript: Transcript,
    /// A session's conversation window, so its reconciling read keeps any
    /// pages the user had loaded.
    pub(crate) limit: usize,
}

/// Children held for quick return (newest last), and their retained text.
pub(crate) const MAX_HELD_CHILDREN: usize = 8;
/// Sessions held for quick return (most recently shown last).
pub(crate) const MAX_HELD_SESSIONS: usize = 16;

/// The retained text of the held children, and separately of the held
/// sessions.
pub(crate) const MAX_HELD_BYTES: usize = 16 * 1024 * 1024;

/// Drop the oldest held transcripts until `held` fits its count and bytes.
pub(crate) fn trim_held<K>(held: &mut std::collections::VecDeque<(K, Held)>, count: usize) {
    while held.len() > count
        || held.iter().map(|(_, h)| h.transcript.bytes).sum::<usize>() > MAX_HELD_BYTES
    {
        held.pop_front();
    }
}

/// What a conversation read or a `ready` names about where the hub's log
/// stood (see the hub's `live_streams` module doc). Two name the same
/// reading only when they are equal: the same `seq` in the same live-log
/// `epoch`, or, with no live log on either side, the same `idle_epoch`.
/// A read that named an epoch never matches a ready that did not, nor the
/// other way round, and one that names neither matches nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogMark {
    Live { seq: u64, epoch: u64 },
    Idle(u64),
}

impl LogMark {
    pub(crate) fn of(value: &Value) -> Option<Self> {
        match value.get("epoch").and_then(Value::as_u64) {
            Some(epoch) => Some(Self::Live {
                seq: value.get("seq").and_then(Value::as_u64)?,
                epoch,
            }),
            None => value
                .get("idle_epoch")
                .and_then(Value::as_u64)
                .map(Self::Idle),
        }
    }

    /// Whether what came after `self` is all there is between it and `now`:
    /// not in a log that was begun anew, which may have some of it again.
    fn goes_on_to(self, now: Self) -> bool {
        match (self, now) {
            (Self::Live { epoch, .. }, Self::Live { epoch: now, .. }) => epoch == now,
            (Self::Idle(_), Self::Idle(_)) => true,
            _ => false,
        }
    }
}

/// The read the transcript shown was folded from: what it named, the
/// selection it was read for, and the transcript's revision just after.
/// A ready is judged against this, never a read of another selection (a
/// held transcript shown on a switch back) or another window (a child's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadMark {
    mark: LogMark,
    selection: u64,
    revision: u64,
}

impl ControllerLoop {
    /// Record the read just folded into the transcript shown.
    fn mark_read(&mut self, mark: Option<LogMark>) {
        self.read_mark = mark.map(|mark| ReadMark {
            mark,
            selection: self.selection,
            revision: self.view.conversation.transcript.revision,
        });
    }

    pub(crate) fn child_running(&self) -> bool {
        let Some(target) = &self.view.sessions.child else {
            return false;
        };
        self.sessions
            .get(&target.parent)
            .and_then(|s| s.subagents.iter().find(|c| c.is(target.agent.as_str())))
            .is_some_and(|c| {
                matches!(
                    c.status.as_deref(),
                    Some(
                        "running"
                            | "responding"
                            | "streaming"
                            | "working"
                            | "thinking"
                            | "background"
                    )
                )
            })
    }

    pub(crate) fn fetch_child(&mut self) {
        let Some(target) = self.view.sessions.child.clone() else {
            return;
        };
        if !self.view.shell.connected || self.child_pending {
            return;
        }
        self.child_pending = true;
        self.last_child = Instant::now();
        let backend = self.backend.clone();
        let (epoch, selection) = (self.epoch, self.selection);
        let mut params = json!({"sessionId":target.parent,"agentId":target.agent});
        // Read in this visit, on this connection: only what came after. A
        // child just entered is read whole, also over the rows held for it.
        if self.child_seen.is_some()
            && self.transcript_epoch == self.epoch
            && let Some(seq) = self.view.conversation.transcript.seq
        {
            params["sinceSeq"] = json!(seq);
        }
        self.push_in_flight(Box::pin(async move {
            let result = backend
                .call(methods::SESSIONS_SUBAGENT_CONVERSATION, params)
                .await;
            Completion::Child(epoch, selection, result)
        }));
    }

    /// Enter or leave a subagent's conversation. Entering selects the parent
    /// first; the selection fence then drops any in-flight parent read, and
    /// parent deltas are ignored until the reader returns. A transcript held
    /// from an earlier switch shows at once; the read still runs and folds
    /// into it with the same identity-stable keys as a reseed.
    pub(crate) async fn view_child(&mut self, target: Option<ChildTarget>) {
        if target == self.view.sessions.child {
            return;
        }
        let other_parent = target
            .as_ref()
            .filter(|t| self.view.sessions.selected.as_ref() != Some(&t.parent));
        if other_parent.is_some_and(|t| !self.sessions.contains_key(&t.parent)) {
            return;
        }
        self.hold_transcript();
        if let Some(target) = &target
            && self.view.sessions.selected.as_ref() != Some(&target.parent)
        {
            self.select(Some(target.parent.clone())).await;
            // The parent's own held rows, if that just showed them, stay
            // held for the way back from its child.
            self.hold_transcript();
        }
        let entering = target.is_some();
        let held = self.take_held(target.as_ref());
        if let Some(held) = &held {
            self.transcript_epoch = held.epoch;
        }
        self.selection += 1;
        self.view.sessions.child = target;
        self.child_seen = None;
        self.view.conversation.loading = held.is_none();
        self.view.conversation.loading_older = false;
        self.view.conversation.read_back = None;
        if !entering {
            self.conversation_limit = held.as_ref().map_or(CONVERSATION_PAGE, |h| h.limit);
        }
        self.view.conversation.transcript = held.map(|h| h.transcript).unwrap_or_default();
        self.conversation_pending = false;
        self.child_pending = false;
        self.buffered.clear();
        self.buffered_bytes = 0;
        if entering {
            self.fetch_child();
        } else {
            self.fetch_conversation();
        }
        self.dirty = true;
        self.urgent = true;
        // Only a read actually sent is waited on.
        self.switch_read = if entering {
            self.child_pending
        } else {
            self.conversation_pending
        };
    }

    /// Keep the settled transcript being left by a switch. One still
    /// loading, never read, or read on an earlier connection is not kept.
    pub(crate) fn hold_transcript(&mut self) {
        if self.view.conversation.loading
            || self.view.conversation.transcript.seq.is_none()
            || self.transcript_epoch != self.epoch
        {
            return;
        }
        // One read far back is not worth holding: the next visit starts at
        // the end again.
        if self.view.conversation.transcript.bytes > MAX_TRANSCRIPT_BYTES {
            return;
        }
        let held = Held {
            epoch: self.epoch,
            transcript: self.view.conversation.transcript.clone(),
            limit: self.conversation_limit,
        };
        match self.view.sessions.child.clone() {
            None => {
                if let Some(id) = self.view.sessions.selected.clone() {
                    self.held_sessions.retain(|(key, _)| *key != id);
                    self.held_sessions.push_back((id, held));
                    trim_held(&mut self.held_sessions, MAX_HELD_SESSIONS);
                }
            }
            Some(child) => {
                self.held_children.retain(|(key, _)| *key != child);
                self.held_children.push_back((child, held));
                trim_held(&mut self.held_children, MAX_HELD_CHILDREN);
            }
        }
    }

    /// The held transcript for the selected session (`None`) or the child
    /// about to show, only from this connection epoch and only for that
    /// exact owner.
    pub(crate) fn take_held(&mut self, target: Option<&ChildTarget>) -> Option<Held> {
        let epoch = self.epoch;
        self.held_children.retain(|(_, h)| h.epoch == epoch);
        self.held_sessions.retain(|(_, h)| h.epoch == epoch);
        match target {
            Some(target) => {
                let ix = self.held_children.iter().position(|(k, _)| k == target)?;
                self.held_children.remove(ix).map(|(_, h)| h)
            }
            None => {
                let id = self.view.sessions.selected.as_ref()?;
                let ix = self.held_sessions.iter().position(|(k, _)| k == id)?;
                self.held_sessions.remove(ix).map(|(_, h)| h)
            }
        }
    }

    pub(crate) fn older_pending(&self) -> bool {
        self.older_read == Some((self.epoch, self.selection))
    }

    /// Read the page just older than the window held. Live deltas keep
    /// applying meanwhile: the page lands in front and moves no cursor.
    pub(crate) fn fetch_older(&mut self, before: u64, limit: usize) {
        if !self.view.shell.connected || self.view.sessions.child.is_some() {
            self.view.conversation.loading_older = false;
            return;
        }
        let Some(id) = self
            .view
            .sessions
            .selected
            .clone()
            // A launch shown ahead of its receipt has nothing to page.
            .filter(|id| !self.launching(id))
        else {
            self.view.conversation.loading_older = false;
            return;
        };
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let selection = self.selection;
        self.older_read = Some((epoch, selection));
        let clip = self.clip_results;
        self.older_clipped = clip;
        self.older_limit = limit;
        self.push_in_flight(Box::pin(async move {
            Completion::Older(
                epoch,
                selection,
                before,
                backend
                    .conversation_before(id.as_str(), before, limit, clip)
                    .await,
            )
        }));
    }

    /// Read back to the item asked for, a page at a time: called again as
    /// each read lands, until the rows reach it or nothing more helps. Never
    /// in one read, which a linked window's connection could not carry.
    pub(crate) fn read_back(&mut self) {
        const STEP: usize = 400;
        /// Items read before the one asked for, so it is not at the very top
        /// and what it was folded into is there.
        const MARGIN: usize = 40;
        const MAX_STALLS: u32 = 3;
        let conversation = &mut self.view.conversation;
        let Some(back) = conversation.read_back.as_mut().filter(|b| b.end.is_none()) else {
            return;
        };
        if conversation.loading
            || self.conversation_pending
            || self.older_read == Some((self.epoch, self.selection))
        {
            return;
        }
        let transcript = &mut conversation.transcript;
        let cursor = transcript.page_cursor();
        if cursor.is_some() && back.from == cursor {
            back.stalls += 1;
        } else {
            back.stalls = 0;
        }
        let end = if transcript.reaches(back.place) {
            Some(ReadBackEnd::Reached)
        } else if self.view.sessions.child.is_some()
            || !self.view.shell.connected
            || !self.cursor_paging
            || back.stalls >= MAX_STALLS
        {
            Some(ReadBackEnd::Failed)
        } else if cursor.is_none() && (back.from.is_some() || back.restarted) {
            Some(ReadBackEnd::TooFar)
        } else {
            None
        };
        self.dirty = true;
        if end.is_some() {
            back.end = end;
            self.urgent = true;
            return;
        }
        back.from = cursor;
        back.restarted |= cursor.is_none();
        transcript.widen();
        conversation.loading_older = true;
        match cursor {
            Some(before) => {
                // Every item takes at least one place, so this many cover it.
                let items = usize::try_from(before.saturating_sub(back.place));
                let items = items.unwrap_or(usize::MAX).min(back.from_end);
                let limit = items.saturating_add(MARGIN).clamp(CONVERSATION_PAGE, STEP);
                self.fetch_older(before, limit);
            }
            None => {
                // Rows were dropped at the top as the chat went on, so there
                // is nowhere to page from: start over at the end.
                self.conversation_limit = CONVERSATION_PAGE;
                self.remote_resync = true;
                self.fetch_conversation();
            }
        }
    }

    /// Whether the transcript shown now already stands where a `ready` says
    /// the hub's log stood, so the read after `ready` is skipped: settled,
    /// folded from a read of this very selection, and
    ///
    /// - with a live log on both sides, in the same epoch, at the same
    ///   sequence (deltas folded on since move it, as they move the log);
    /// - with none on either, read from what the ready names, and untouched
    ///   since.
    fn stands_at(&self, stood: Option<LogMark>) -> bool {
        let conversation = &self.view.conversation;
        let (Some(stood), Some(read)) = (stood, self.read_mark) else {
            return false;
        };
        if conversation.loading
            || self.view.sessions.child.is_some()
            || read.selection != self.selection
        {
            return false;
        }
        match (read.mark, stood) {
            (LogMark::Live { epoch: read, .. }, LogMark::Live { seq, epoch }) => {
                read == epoch && conversation.transcript.seq == Some(seq)
            }
            (LogMark::Idle(read_idle), LogMark::Idle(idle)) => {
                read_idle == idle && conversation.transcript.revision == read.revision
            }
            _ => false,
        }
    }

    /// The shown session stopped while shown: its conversation is read
    /// again. An empty read taken while it ran cannot say whether it never
    /// wrote a transcript (the engine vouches for that only once it has
    /// stopped), so the pane and its hint would otherwise keep the running
    /// session's reading until something else re-read it.
    pub(crate) fn read_on_stop(&mut self) {
        let selected = self.view.sessions.selected.clone();
        let stopped = selected
            .as_ref()
            .and_then(|id| self.sessions.get(id))
            .map(crate::sessions::session::Session::stopped);
        let live = match (&selected, stopped) {
            (Some(id), Some(false)) => Some(id.clone()),
            _ => None,
        };
        let was_live = std::mem::replace(&mut self.shown_live, live);
        if was_live.is_none()
            || was_live != selected
            || stopped != Some(true)
            || self.view.sessions.child.is_some()
            || !self.view.conversation.transcript.rows.is_empty()
        {
            return;
        }
        self.reread_conversation();
    }

    /// Read the whole window as it is now: a read on its way was asked
    /// before what makes this one needed.
    pub(crate) fn reread_conversation(&mut self) {
        if self.conversation_pending {
            self.resync_after_read = true;
        } else {
            self.remote_resync = true;
            self.fetch_conversation();
        }
    }

    pub(crate) fn fetch_conversation(&mut self) {
        if !self.view.shell.connected
            || self.conversation_pending
            || self.view.sessions.child.is_some()
        {
            return;
        }
        let Some(id) = self.view.sessions.selected.clone() else {
            return;
        };
        // A launch shown ahead of its receipt has nothing to read yet.
        if self.launching(&id) {
            return;
        }
        self.conversation_pending = true;
        self.buffered.clear();
        self.buffered_bytes = 0;
        self.resync_after_read = false;
        self.ready_position = None;
        self.ready_reactions = None;
        self.reset_pending = false;
        self.last_conversation = Instant::now();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let selection = self.selection;
        // A linked machine's poll asks only for what changed after the
        // cursor held, and folds it on. The first read, a wider one for
        // older pages, and a resync read the whole window.
        let resync = std::mem::take(&mut self.remote_resync);
        self.conversation_since = if crate::topology::federation::host_of(id.as_str()).is_some()
            && !resync
            && !self.view.conversation.loading
            && !self.view.conversation.loading_older
        {
            self.view.conversation.transcript.seq
        } else {
            None
        };
        let since = self.conversation_since;
        // Reconciliation and gap repairs re-read the same window, never the
        // whole retained log.
        let limit = self.conversation_limit;
        let clip = self.clip_results;
        self.conversation_clipped = clip;
        self.push_in_flight(Box::pin(async move {
            let result = match since {
                Some(since) => {
                    backend
                        .conversation_since(id.as_str(), since, CONVERSATION_PAGE, clip)
                        .await
                }
                None => backend.conversation(id.as_str(), Some(limit), clip).await,
            };
            Completion::Conversation(epoch, selection, result)
        }));
    }

    /// A conversation delta for the selected session: applied, buffered
    /// behind a read in flight, or answered with a fresh read.
    pub(crate) fn conversation_event(&mut self, data: Value) {
        // Sized only while a read is in flight: that backlog is all it bounds.
        let size = if self.conversation_pending {
            data.to_string().len()
        } else {
            0
        };
        // Where a `ready` says the log stood, when it says.
        let stood = LogMark::of(&data);
        // A `ready` names every reaction, or none.
        let reactions =
            (data.get("ready") == Some(&Value::Bool(true))).then(|| ReactionList::of(&data));
        if let Ok(delta) = serde_json::from_value::<Delta>(data) {
            if delta.ready {
                self.push_ready = true;
                let reactions = reactions.unwrap_or_default();
                if self.conversation_pending {
                    // Newer than the read's own, or the same.
                    self.ready_reactions = Some(reactions);
                } else {
                    self.view.conversation.transcript.set_reactions(reactions);
                }
                // A subscribe ack alone does not establish the
                // provider's demand/SSE path. Reseed after ready so
                // updates between the first read and readiness are
                // observed even when there is no subsequent delta. One
                // exception: the ready names exactly what the read ends (or
                // ended) at (see [`LogMark`]), so there is no such update.
                if self.conversation_pending {
                    match stood {
                        // Judged when the read lands.
                        Some(stood) if !self.resync_after_read => self.ready_position = Some(stood),
                        _ => {
                            self.ready_position = None;
                            self.resync_after_read = true;
                        }
                    }
                } else if !self.stands_at(stood) {
                    self.fetch_conversation();
                }
            } else if self.conversation_pending {
                if delta.reset {
                    self.buffered.clear();
                    self.resync_after_read = true;
                    self.reset_pending = true;
                } else if !self.reset_pending {
                    // Keep a streaming reply moving while the read is in
                    // flight. The read's snapshot replaces this, then the
                    // held deltas are folded onto it again.
                    if !self.view.conversation.loading {
                        let streaming = self.streaming();
                        self.view
                            .conversation
                            .transcript
                            .delta(delta.clone(), streaming);
                    }
                    if !self.resync_after_read {
                        self.buffered_bytes += size;
                        // Contiguous token chunks fold into one held delta,
                        // so only a 2 MiB backlog or a run of unrelated
                        // deltas forces a re-read.
                        if crate::conversation::transcript::buffer_delta(&mut self.buffered, delta)
                            > 64
                            || self.buffered_bytes > 2 * 1024 * 1024
                        {
                            self.buffered.clear();
                            self.resync_after_read = true;
                        }
                    }
                }
            } else {
                self.push_ready = true;
                // RPC completions and events use different queues.
                // Even a reset received before a reply on the wire
                // may be processed after it here. Always read after
                // resets, including when no read appears pending.
                if delta.reset {
                    self.view.conversation.loading = true;
                    self.fetch_conversation();
                } else if self
                    .view
                    .conversation
                    .transcript
                    .delta(delta, self.streaming())
                    == Fold::Gap
                {
                    self.fetch_conversation();
                }
            }
        }
    }

    /// Whether a read that asked for clipped results has to be made again,
    /// whole. A reply that holds items and does not list what was cut is
    /// from a hub or engine that does not know `clip`: reads on this
    /// connection ask for results whole from here on. Such a one may still
    /// have honoured `resultChars` its own way, keeping each long result's
    /// start and not saying so; a reply holding a result that long is not
    /// used. One whose results are all shorter had nothing to cut, and is.
    /// A reply with no items says nothing either way (an engine that knows
    /// `clip` once answered a session with no log without the list).
    fn unclipped(&mut self, asked: bool, reply: &Value) -> bool {
        if !asked || reply.get("clipped").is_some() {
            return false;
        }
        let Some(items) = reply
            .get("items")
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
        else {
            return false;
        };
        self.clip_results = false;
        let long = |item: &Value| {
            ["content", "output"].iter().any(|key| {
                item.get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.len() >= crate::wire::backend::RESULT_CHARS)
            })
        };
        items.iter().any(long)
    }

    pub(crate) fn streaming(&self) -> bool {
        self.view
            .sessions
            .selected
            .as_ref()
            .and_then(|id| self.sessions.get(id))
            .is_some_and(|s| s.transport.is_stream())
    }

    pub(crate) fn child_read(&mut self, result: Result<Value>) -> bool {
        self.child_pending = false;
        let was_loading = std::mem::replace(&mut self.view.conversation.loading, false);
        // The read a switch waits on, a loader's or the one behind held rows.
        self.urgent |= was_loading | std::mem::take(&mut self.switch_read);
        let Some(target) = self.view.sessions.child.clone() else {
            return false;
        };
        let snapshot = result.and_then(|value| {
            anyhow::ensure!(!value.is_null(), "Subagent transcript is not available yet");
            anyhow::ensure!(
                PageHeader::parse(&value).belongs_to(target.parent.as_str(), target.agent.as_str()),
                "Subagent transcript belongs to another session"
            );
            // Echoed when these are only the items after it: a hub or engine
            // that does not know `sinceSeq` sends the whole transcript.
            let since = value.get("since").and_then(Value::as_u64);
            Ok((since, ConversationSnapshot::from_reply(value)?.0))
        });
        match snapshot {
            Ok((Some(_), rest)) => {
                let fold = self.view.conversation.transcript.delta(
                    Delta {
                        seq: rest.seq,
                        items: rest.items,
                        ..Default::default()
                    },
                    false,
                );
                if fold == Fold::Gap {
                    // Not a continuation of these rows: read it whole.
                    self.child_seen = None;
                    self.fetch_child();
                    return false;
                }
                let failed = self
                    .view
                    .shell
                    .notice
                    .starts_with("Conversation unavailable:");
                if fold == Fold::Unchanged && !was_loading && !failed {
                    return false;
                }
                if failed {
                    self.view.shell.notice.clear();
                }
            }
            Ok((None, snapshot)) => {
                let seen = Some((snapshot.seq, snapshot.items.len()));
                if seen == self.child_seen
                    && !was_loading
                    && !self
                        .view
                        .shell
                        .notice
                        .starts_with("Conversation unavailable:")
                {
                    return false;
                }
                self.child_seen = seen;
                // Same fold and identity-stable keys as a parent reseed,
                // so polling keeps the reader's place.
                self.view
                    .conversation
                    .transcript
                    .snapshot_for_transport(snapshot, false);
                self.transcript_epoch = self.epoch;
                // A sub-agent's transcript is no reading of the session's log.
                self.read_mark = None;
                if self
                    .view
                    .shell
                    .notice
                    .starts_with("Conversation unavailable:")
                {
                    self.view.shell.notice.clear();
                }
            }
            Err(e) => self.view.shell.notice = format!("Conversation unavailable: {e}"),
        }
        self.dirty = true;
        true
    }

    pub(crate) fn older_page_read(&mut self, before: u64, result: Result<Value>) -> bool {
        self.older_read = None;
        self.dirty = true;
        // A full read began meanwhile: it owns the transcript, and
        // clears `loading_older` itself when it lands.
        if self.conversation_pending {
            return false;
        }
        self.view.conversation.loading_older = false;
        let Ok(value) = result else {
            return false;
        };
        if self.unclipped(self.older_clipped, &value) {
            // Read it again, whole.
            self.view.conversation.loading_older = true;
            self.fetch_older(before, self.older_limit);
            return false;
        }
        let header = PageHeader::parse(&value);
        if header.before != Some(before) {
            // No echo: this hub ignored the cursor and sent its
            // newest page. Page the old way from here on.
            self.cursor_paging = false;
            self.conversation_limit += CONVERSATION_PAGE;
            self.view.conversation.loading_older = true;
            self.fetch_conversation();
            return false;
        }
        let window_first_seq = header.window_first_seq;
        if let Ok((page, _)) = ConversationSnapshot::from_reply(value) {
            let streaming = self.streaming();
            if self.view.conversation.transcript.prepend_page(
                page,
                before,
                window_first_seq,
                streaming,
            ) {
                // Reconciling reads re-read the window by size, in one reply:
                // no more of it than a transcript usually holds.
                let limit = self.conversation_limit + self.older_limit;
                self.conversation_limit =
                    if self.view.conversation.transcript.bytes > MAX_TRANSCRIPT_BYTES {
                        CONVERSATION_PAGE
                    } else {
                        limit.min(MAX_ROWS)
                    };
            }
        }
        true
    }

    pub(crate) fn conversation_read(&mut self, result: Result<Value>) -> bool {
        self.conversation_pending = false;
        let since = self.conversation_since.take();
        self.log_first_reply("conversation", self.last_conversation);
        if let Ok(value) = &result
            && self.unclipped(self.conversation_clipped, value)
        {
            // Read it again, whole: nothing of this reply is shown.
            self.remote_resync = since.is_none();
            self.fetch_conversation();
            return false;
        }
        let was_loading = std::mem::replace(&mut self.view.conversation.loading, false);
        self.view.conversation.loading_older = false;
        // Where this read says the log stands, when it says.
        let read_at = result.as_ref().ok().and_then(LogMark::of);
        // A `ready` overtook this read. Unless the read ended exactly where
        // that `ready` said the log stood, something may sit between them.
        if self
            .ready_position
            .take()
            .is_some_and(|stood| Some(stood) != read_at)
        {
            self.resync_after_read = true;
        }
        // What came after the rows held, but of another log than theirs.
        if since.is_some()
            && let (Some(held), Some(now)) = (self.read_mark, read_at)
            && held.selection == self.selection
            && !held.mark.goes_on_to(now)
        {
            self.remote_resync = true;
            self.fetch_conversation();
            return false;
        }
        let header = result.as_ref().map(PageHeader::parse).unwrap_or_default();
        let reactions = result.as_ref().map(ReactionList::of).unwrap_or_default();
        let reactions = self.ready_reactions.take().unwrap_or(reactions);
        let window_first_seq = header.window_first_seq;
        match result.and_then(|v| {
            ConversationSnapshot::from_reply(v)
                .map(|(snapshot, _)| snapshot)
                .map_err(Into::into)
        }) {
            Ok(snapshot) => {
                // Sequence counters restart on reset. A buffered reset
                // and an in-flight snapshot cannot be ordered by seq:
                // either may describe the old generation. Read again
                // after observing the reset rather than overwrite newer
                // state with the reset's earlier retained window.
                if self.resync_after_read {
                    // A conversation that has shown nothing yet, whose first
                    // read a `ready` (or a long run of deltas) overtook
                    // with no reset seen: the snapshot is a true reading of
                    // this log, at worst short of what came since. Its rows
                    // go out now, and the read after the barrier reconciles
                    // behind them like any other, instead of the reader
                    // waiting a second round trip on a loader.
                    let unseeded = was_loading && self.view.conversation.transcript.seq.is_none();
                    if unseeded && !self.reset_pending && since.is_none() {
                        let streaming = self.streaming();
                        self.view.conversation.transcript.set_reactions(reactions);
                        self.view.conversation.transcript.snapshot_page(
                            snapshot,
                            window_first_seq,
                            streaming,
                        );
                        self.view.conversation.transcript.never_written = header.never_written;
                        self.view.conversation.transcript.deleted = header.deleted;
                        self.transcript_epoch = self.epoch;
                        self.mark_read(read_at);
                        if self
                            .view
                            .shell
                            .notice
                            .starts_with("Conversation unavailable:")
                        {
                            self.view.shell.notice.clear();
                        }
                        self.urgent = true;
                        self.switch_read = false;
                        self.fetch_conversation();
                        return true;
                    }
                    // Only a reset hides the live transcript; an
                    // overflowed buffer re-reads behind the stream. An
                    // unseeded conversation behind a reset is still
                    // loading: the read it now waits on is the one whose
                    // rows go out at once, and no empty settled view is
                    // shown in between.
                    self.view.conversation.loading = self.reset_pending || unseeded;
                    self.urgent |= was_loading && !self.view.conversation.loading;
                    self.fetch_conversation();
                    self.dirty = true;
                    return false;
                }
                // The read a loading conversation was waiting on, or the
                // one a switch shown from held rows was: its rows go out
                // now, not at the next frame tick.
                self.urgent |= was_loading | std::mem::take(&mut self.switch_read);
                let streaming = self.streaming();
                let transcript = &mut self.view.conversation.transcript;
                transcript.set_reactions(reactions);
                match since {
                    Some(since) => {
                        if !transcript.fold_since(snapshot, since, CONVERSATION_PAGE, streaming) {
                            // It does not join the rows held: read the
                            // window whole, older pages included.
                            self.remote_resync = true;
                            self.fetch_conversation();
                            return true;
                        }
                    }
                    None => {
                        transcript.snapshot_page(snapshot, window_first_seq, streaming);
                        transcript.never_written = header.never_written;
                        transcript.deleted = header.deleted;
                    }
                }
                self.transcript_epoch = self.epoch;
                if self
                    .view
                    .shell
                    .notice
                    .starts_with("Conversation unavailable:")
                {
                    self.view.shell.notice.clear();
                }
                let mut gap = false;
                for delta in self.buffered.drain(..) {
                    if self.view.conversation.transcript.delta(delta, streaming) == Fold::Gap {
                        gap = true;
                        break;
                    }
                }
                // After the held deltas: an idle reading is the transcript
                // as the read left it, and any delta since moves it on.
                self.mark_read(read_at);
                if gap {
                    self.fetch_conversation();
                }
            }
            Err(e) => {
                // So does the error a loader (or a switch) was waiting on.
                self.urgent |= was_loading | std::mem::take(&mut self.switch_read);
                self.push_ready = false;
                self.view.shell.notice = format!("Conversation unavailable: {e}");
            }
        }
        true
    }
}
