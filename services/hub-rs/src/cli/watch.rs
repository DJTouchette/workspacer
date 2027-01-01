//! What a session is doing, and waiting for it to finish or need the user.
use super::{
    target::{Target, exit, stop},
    transcript,
};
use crate::client::Client;
use crate::services::sessions::whole_chat;
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
use workspacer_kernel::turn::{TurnEnd, TurnOutcome};
use workspacer_kernel::{events, methods};

/// How long a hub that dropped the connection is tried again for.
const RECONNECT_BUDGET: Duration = Duration::from_secs(60);
/// The longest between two looks when no event comes.
const LOOK: Duration = Duration::from_secs(3);
/// Events come in bursts: one look serves them all.
const SETTLE: Duration = Duration::from_millis(200);
/// How long an idle session with an unanswered message is given to begin.
const BEGIN_BUDGET: Duration = Duration::from_secs(20);

/// What a client shows for a session (**Display state** in the ubiquitous
/// language), in the words the CLI uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Starting,
    Working,
    NeedsApproval,
    NeedsAnswer,
    /// At work, and its browser holds a page until the user allows the site.
    NeedsSite,
    Idle,
    /// Stopped by its hub closing or for being idle: a message resumes it.
    Paused,
    Ended,
    /// Never got to start.
    Failed,
}
impl State {
    /// `open`: the hub's `sessionOpen` document, which tells a session its
    /// hub paused from one somebody ended.
    pub fn of(row: &Value, open: &Value) -> Self {
        let id = row["sessionId"].as_str().unwrap_or("");
        let said = |key: &str| row[key].as_str().is_some_and(|text| !text.is_empty());
        if row["mode"] == "stopped" || row["status"] == "ended" {
            return if said("startFailed") || row["resumeRefused"] == true {
                Self::Failed
            } else if open["ended"][id].is_null()
                && (crate::services::sessions::session_open::idle_stopped(row)
                    || !open["open"][id].is_null())
            {
                Self::Paused
            } else {
                Self::Ended
            };
        }
        match row["mode"].as_str() {
            Some("approval") => Self::NeedsApproval,
            Some("question") => Self::NeedsAnswer,
            _ if row["starting"] == true => Self::Starting,
            Some("responding") if row["browserAsk"].is_object() => Self::NeedsSite,
            Some("responding") => Self::Working,
            Some("input") => Self::Idle,
            _ => Self::Starting,
        }
    }
    pub fn words(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Working => "working",
            Self::NeedsApproval => "needs approval",
            Self::NeedsAnswer => "needs answer",
            Self::NeedsSite => "needs site",
            Self::Idle => "idle",
            Self::Paused => "paused",
            Self::Ended => "ended",
            Self::Failed => "failed",
        }
    }
    /// How the session's last turn ended, where that is what it is at.
    pub fn left(self, row: &Value) -> Option<TurnEnd> {
        matches!(self, Self::Idle | Self::Paused | Self::Ended)
            .then(|| TurnEnd::read(&row["lastTurn"]))
            .flatten()
    }
    /// [`Self::words`], with a turn that did not finish named as the lists
    /// name it.
    pub fn says(self, row: &Value) -> &'static str {
        match self.left(row).map(|turn| turn.outcome) {
            Some(TurnOutcome::Failed | TurnOutcome::SignIn) => "failed",
            Some(TurnOutcome::Limit) => "limit",
            Some(TurnOutcome::Interrupted) => "interrupted",
            Some(TurnOutcome::Blocked) => "blocked",
            Some(TurnOutcome::Stopped) if self == Self::Idle => "stopped",
            _ => self.words(),
        }
    }
    pub fn needs_you(self) -> bool {
        matches!(
            self,
            Self::NeedsApproval | Self::NeedsAnswer | Self::NeedsSite
        )
    }
    pub fn busy(self) -> bool {
        self.needs_you() || matches!(self, Self::Starting | Self::Working)
    }
    pub fn over(self) -> bool {
        matches!(self, Self::Ended | Self::Failed)
    }
}

/// How waiting for a session ended.
#[derive(Debug, Clone)]
pub(super) enum Outcome {
    Finished,
    Failed(String),
    /// Its row, with the pending request.
    NeedsYou(Value),
    TimedOut,
}
impl Outcome {
    pub fn code(&self) -> i32 {
        match self {
            Self::Finished => 0,
            Self::Failed(_) => exit::FAILED,
            Self::NeedsYou(_) => exit::NEEDS_YOU,
            Self::TimedOut => exit::TIMED_OUT,
        }
    }
    pub fn word(&self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Failed(_) => "failed",
            Self::NeedsYou(_) => "needs-you",
            Self::TimedOut => "timed-out",
        }
    }
}
/// The most serious of several exit codes: failed, needs you, timed out.
pub(super) fn worst(codes: impl IntoIterator<Item = i32>) -> i32 {
    let rank = |code: &i32| match *code {
        exit::FAILED => 3,
        exit::NEEDS_YOU => 2,
        exit::TIMED_OUT => 1,
        _ => 0,
    };
    codes.into_iter().max_by_key(rank).unwrap_or(0)
}

/// A connection that survives the hub restarting, for reads only: nothing it
/// repeats has an effect.
pub(super) struct Watch<'a> {
    target: &'a Target,
    topics: BTreeSet<String>,
    client: Client,
    events: tokio::sync::broadcast::Receiver<crate::protocol::Event>,
}
impl<'a> Watch<'a> {
    /// `following`: the session whose transcript is read as it is written.
    pub async fn open(target: &'a Target, following: Option<&str>) -> Result<Self> {
        let topics = std::iter::once(events::SESSIONS_SNAPSHOT.to_owned())
            .chain(following.map(|id| format!("{}{id}", events::SESSIONS_CONVERSATION_PREFIX)))
            .collect();
        let client = target.connect().await?;
        let events = Self::subscribe(&client, &topics).await?;
        Ok(Self {
            target,
            topics,
            client,
            events,
        })
    }
    async fn subscribe(
        client: &Client,
        topics: &BTreeSet<String>,
    ) -> Result<tokio::sync::broadcast::Receiver<crate::protocol::Event>> {
        let events = client.events();
        client.topics(topics.clone()).await?;
        Ok(events)
    }
    pub async fn read(&mut self, method: &str, params: Value) -> Result<Value> {
        loop {
            match self.client.call(method, params.clone()).await {
                // The hub's own refusal is an answer.
                Err(error) if self.client.disconnect_reason().is_none() => return Err(error),
                Err(_) => self.reconnect().await?,
                Ok(value) => return Ok(value),
            }
        }
    }
    async fn reconnect(&mut self) -> Result<()> {
        let deadline = Instant::now() + RECONNECT_BUDGET;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if let Ok(client) = self.target.connect().await
                && let Ok(events) = Self::subscribe(&client, &self.topics).await
            {
                (self.client, self.events) = (client, events);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(stop(
                    exit::NO_HUB,
                    format!(
                        "lost the hub at {}; its agents may still be running",
                        self.target.url
                    ),
                ));
            }
        }
    }
    /// Until something may have changed, or `deadline`.
    pub async fn changed(&mut self, deadline: Option<Instant>) {
        let left = deadline.map_or(LOOK, |at| at.saturating_duration_since(Instant::now()));
        // A closed channel is noticed by the next read.
        let _ = tokio::time::timeout(left.min(LOOK), self.events.recv()).await;
        tokio::time::sleep(SETTLE.min(left)).await;
        self.events = self.events.resubscribe();
    }
    pub async fn row(&mut self, id: &str) -> Result<Value> {
        self.read(methods::SESSIONS_SNAPSHOT, json!({"sessionId":id}))
            .await
    }
    pub async fn conversation(&mut self, id: &str, since: Option<u64>) -> Result<Value> {
        let mut params = json!({"sessionId":id});
        if let Some(since) = since {
            params["sinceSeq"] = since.into();
        }
        self.read(methods::SESSIONS_CONVERSATION, params).await
    }
    /// The conversation of `id` from its first item on.
    pub async fn whole_conversation(&mut self, id: &str) -> Result<Value> {
        let mut chat = self.conversation(id, None).await?;
        while let Some(before) = whole_chat::before(&chat) {
            let older = json!({"sessionId":id,"beforeSeq":before});
            let older = self.read(methods::SESSIONS_CONVERSATION, older).await?;
            whole_chat::put_before(&mut chat, older)?;
        }
        Ok(chat)
    }
    pub fn close(&self) {
        self.client.close();
    }
}

/// The agent's last words in `read`, a conversation, if it has said anything.
pub(super) fn last_reply(read: Value) -> Option<String> {
    match crate::mcp::conversation::reduce(read, true, true, None)["lastMessage"].take() {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// Whether the agent said `item`, not Workspacer in a notice.
fn from_the_agent(item: &Value) -> bool {
    item["kind"] == "assistant_text" && item["notice"] != true
}

/// Whether the last message in `items` has been dealt with: `Some(Err)` when
/// the turn ended in an error. A tool's result is not an answer: a turn cut
/// short ends on one too.
fn answered(items: &[Value]) -> Option<std::result::Result<(), String>> {
    let after = items
        .iter()
        .rposition(|item| {
            matches!(
                item["kind"].as_str(),
                Some("user_message" | "slash_command")
            )
        })
        .map(|at| &items[at + 1..])?;
    let last = after
        .iter()
        .rev()
        .find(|item| item["kind"] == "tool_result" || from_the_agent(item))?;
    if last["kind"] == "tool_result" {
        return None;
    }
    Some(match transcript::error(last) {
        Some(why) => Err(why.to_owned()),
        None => Ok(()),
    })
}

/// When the last message in `items` was sent (epoch ms).
fn sent_at(items: &[Value]) -> Option<i64> {
    let message = items.iter().rev().find(|item| {
        matches!(
            item["kind"].as_str(),
            Some("user_message" | "slash_command")
        )
    })?;
    chrono::DateTime::parse_from_rfc3339(message["timestamp"].as_str()?)
        .ok()
        .map(|at| at.timestamp_millis())
}

/// When the engine says the last turn ended.
fn turn_at(row: &Value) -> i64 {
    row["lastTurn"]["at"].as_i64().unwrap_or(i64::MIN)
}

/// How the turn waited for ended, by the engine's own record of it.
fn verdict(turn: &TurnEnd) -> Outcome {
    match turn.outcome {
        TurnOutcome::Finished => Outcome::Finished,
        _ => Outcome::Failed(turn.why().to_owned()),
    }
}

/// Whether `row` is from before the turn in `items`. It is read before the
/// transcript: a short turn can begin and end in between, and how it ended is
/// on the next row.
fn row_is_behind(row: &Value, items: &[Value]) -> bool {
    sent_at(items).is_some_and(|sent| turn_at(row) < sent)
}

/// Whether the transcript has had its chance to show how the turn ended. The
/// engine reports a finished turn on its row, and the reply can reach the
/// transcript a moment later. A turn may also have said nothing.
fn told(turn: &TurnEnd, items: &[Value], idle: Duration) -> bool {
    turn.outcome != TurnOutcome::Finished || answered(items).is_some() || idle > LOOK
}

/// Whether `text` is among the messages in `items`.
fn reached(items: &[Value], text: &str) -> bool {
    items.iter().any(|item| {
        matches!(
            item["kind"].as_str(),
            Some("user_message" | "slash_command")
        ) && item["text"]
            .as_str()
            .is_some_and(|said| said.contains(text.trim()))
    })
}

/// Whether the message is among those in `items`, by its uuid or its words.
fn shown(items: &[Value], (text, uuid): &(String, String)) -> bool {
    items
        .iter()
        .any(|item| item["uuid"] == **uuid || item["receipt_uuid"] == **uuid)
        || reached(items, text)
}

/// Whether the agent has yet to finish with message `uuid`, by the receipts
/// it reports: held, begun, or not reported by an agent that reports others.
fn outstanding(row: &Value, uuid: &str) -> bool {
    let receipts = row["messageReceipts"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    match receipts.iter().find(|receipt| receipt["uuid"] == uuid) {
        Some(ours) => matches!(ours["state"].as_str(), Some("queued" | "started")),
        None => !receipts.is_empty(),
    }
}

/// What `items` holds of the turn that answers a message, by its words and its
/// uuid: a later message with a turn of its own is not part of it. All of them
/// when that cannot be told apart, or when nothing was said before that one.
fn turn_of<'a>(items: &'a [Value], row: &Value, (text, uuid): &(String, String)) -> &'a [Value] {
    let message = |item: &Value| {
        matches!(
            item["kind"].as_str(),
            Some("user_message" | "slash_command")
        )
    };
    let is = |item: &Value, uuid: &Value| {
        uuid.is_string() && (item["uuid"] == *uuid || item["receipt_uuid"] == *uuid)
    };
    let ours = json!(uuid);
    let Some(at) = items
        .iter()
        .position(|item| message(item) && is(item, &ours))
        .or_else(|| {
            items
                .iter()
                .position(|item| message(item) && reached(std::slice::from_ref(item), text))
        })
    else {
        return items;
    };
    // One sent during a turn is shown before the rest of that turn's reply.
    let own_turn = |item: &Value| {
        row["messageReceipts"].as_array().is_some_and(|receipts| {
            receipts
                .iter()
                .any(|receipt| receipt["mid_turn"] != true && is(item, &receipt["uuid"]))
        })
    };
    let turn = items[at + 1..]
        .iter()
        .position(|item| message(item) && own_turn(item))
        .map_or(&items[at..], |next| &items[at..=at + next]);
    if turn.iter().any(from_the_agent) {
        turn
    } else {
        items
    }
}

/// Whether `read` numbers its entries from another start than `epoch` did.
fn counts_anew(epoch: Option<u64>, read: &Value) -> bool {
    epoch.is_some_and(|epoch| read["epoch"].as_u64().is_some_and(|now| now != epoch))
}

/// Follows one session's turn from look to look.
pub(super) struct Turn {
    pub id: String,
    /// Only what the transcript holds after this counts, in the numbering
    /// that `epoch` names: a hub that restarts numbers its entries anew.
    since: Option<u64>,
    epoch: Option<u64>,
    /// The message whose answer is waited for: its words and its uuid.
    message: Option<(String, String)>,
    /// The agent's last words in the turn, once it has finished.
    pub reply: Option<String>,
    worked: bool,
    idle_since: Option<Instant>,
    /// The request seen at the last look: one a rule settles at once is
    /// gone by the next.
    asked: bool,
}
impl Turn {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            since: None,
            epoch: None,
            message: None,
            reply: None,
            worked: false,
            idle_since: None,
            asked: false,
        }
    }
    /// Count only what comes after `read`, the conversation as it was.
    pub fn after(mut self, read: &Value) -> Self {
        (self.since, self.epoch) = (read["seq"].as_u64(), read["epoch"].as_u64());
        self
    }
    /// The same turn, waited for from the start.
    pub fn again(&self) -> Self {
        Self {
            since: self.since,
            epoch: self.epoch,
            message: self.message.clone(),
            ..Self::new(&self.id)
        }
    }
    /// Whether `other` waits for the answer to the same message.
    pub fn same(&self, other: &Self) -> bool {
        self.id == other.id && self.message == other.message
    }
    /// Whether the last look found a request that waits for the user.
    pub fn asks(&self) -> bool {
        self.asked
    }
    /// Wait for the answer to this message, not to one that got there first.
    pub fn to(mut self, text: &str, uuid: &str) -> Self {
        self.message = Some((text.to_owned(), uuid.to_owned()));
        self
    }
    /// One look: how the turn ended, or `None` while it goes on.
    pub async fn look(&mut self, watch: &mut Watch<'_>) -> Result<Option<Outcome>> {
        let row = watch.row(&self.id).await?;
        let state = State::of(&row, &Value::Null);
        if state.needs_you() {
            return Ok(std::mem::replace(&mut self.asked, true).then_some(Outcome::NeedsYou(row)));
        }
        self.asked = false;
        match state {
            State::Working => {
                self.worked = true;
                self.idle_since = None;
                return Ok(None);
            }
            State::Starting => return Ok(None),
            State::Failed => {
                let why = row["startFailed"]
                    .as_str()
                    .filter(|why| !why.is_empty())
                    .unwrap_or("its conversation could not be resumed");
                return Ok(Some(Outcome::Failed(why.to_owned())));
            }
            _ => {}
        }
        // A message the agent holds starts another turn.
        let queued = row["messageReceipts"]
            .as_array()
            .is_some_and(|receipts| receipts.iter().any(|r| r["state"] == "queued"));
        if state == State::Idle && queued {
            return Ok(None);
        }
        let mut read = watch.conversation(&self.id, self.since).await?;
        if counts_anew(self.epoch, &read) {
            (self.since, self.epoch) = (None, None);
            read = watch.conversation(&self.id, None).await?;
        }
        let all = read["items"].as_array().map_or(&[][..], Vec::as_slice);
        let items = match &self.message {
            Some(message) => turn_of(all, &row, message),
            None => all,
        };
        self.reply = last_reply(json!({"seq":read["seq"],"items":items}));
        let interrupted = row["messageReceipts"]
            .as_array()
            .and_then(|receipts| receipts.iter().max_by_key(|r| r["at"].as_i64()))
            .is_some_and(|last| last["state"] == "cancelled");
        // The agent may show a message in other words, so one it does not show
        // is only waited for as long as a turn that has not begun.
        // One sent during another turn is shown before that turn's reply, so
        // only its receipt tells whose reply that is.
        let ours = self.message.as_ref();
        let waiting = state == State::Idle && ours.is_some_and(|(_, uuid)| outstanding(&row, uuid));
        let reached = ours.is_none_or(|ours| shown(items, ours));
        // The engine's own word on the last turn, when that is this one: no
        // other message had a turn since, and it ended after ours was sent.
        let last = items.last() == all.last() && !waiting;
        let begun = self.worked && reached
            || sent_at(items).is_some_and(|sent| reached && turn_at(&row) >= sent);
        let idle = *self.idle_since.get_or_insert_with(Instant::now);
        if last
            && begun
            && let Some(turn) = TurnEnd::read(&row["lastTurn"])
            && (state != State::Idle || told(&turn, items, idle.elapsed()))
        {
            return Ok(Some(verdict(&turn)));
        }
        let answer = answered(items).filter(|_| !waiting && reached);
        if state == State::Idle
            && answer == Some(Ok(()))
            && row_is_behind(&row, items)
            && idle.elapsed() <= LOOK
        {
            return Ok(None);
        }
        match (state, answer) {
            (_, Some(Err(why))) => Ok(Some(Outcome::Failed(why))),
            (_, answer) if interrupted && answer != Some(Ok(())) => Ok(Some(Outcome::Failed(
                "it was interrupted before it finished".into(),
            ))),
            // Ended by somebody in the middle of its turn.
            (State::Ended, _) if self.worked => Ok(Some(Outcome::Failed(
                "it was stopped before it finished".into(),
            ))),
            (_, Some(Ok(()))) => Ok(Some(Outcome::Finished)),
            (State::Ended, None) => Ok(Some(Outcome::Failed("it ended without a reply".into()))),
            // Idle with nothing to show: a turn that said nothing, or one
            // that has not begun.
            (_, None) => {
                let idle = self.idle_since.get_or_insert_with(Instant::now);
                Ok((self.worked && !waiting && idle.elapsed() > LOOK
                    || idle.elapsed() > BEGIN_BUDGET)
                    .then_some(Outcome::Finished))
            }
        }
    }
    /// Look until the turn ends or `deadline`.
    pub async fn finish(
        &mut self,
        watch: &mut Watch<'_>,
        deadline: Option<Instant>,
    ) -> Result<Outcome> {
        loop {
            if let Some(outcome) = self.look(watch).await? {
                return Ok(outcome);
            }
            if deadline.is_some_and(|at| Instant::now() >= at) {
                return Ok(Outcome::TimedOut);
            }
            watch.changed(deadline).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_session_reads_paused_only_while_a_message_resumes_it() {
        let row = json!({"sessionId":"a","mode":"stopped","status":"ended"});
        let of = |row: &Value, open: Value| State::of(row, &open);
        assert_eq!(of(&row, Value::Null), State::Ended);
        assert_eq!(of(&row, json!({"open":{"a":1}})), State::Paused);
        assert_eq!(
            of(&row, json!({"open":{"a":1},"ended":{"a":2}})),
            State::Ended
        );
        let mut idle = row.clone();
        idle["stop_reason"] = "idle".into();
        assert_eq!(of(&idle, Value::Null), State::Paused);
        let ended = json!({"open":{"a":1},"ended":{"a":2}});
        assert_eq!(of(&idle, ended), State::Ended);
        let mut failed = row.clone();
        failed["startFailed"] = "unknown option".into();
        assert_eq!(of(&failed, json!({"open":{"a":1}})), State::Failed);
    }
    #[test]
    fn a_running_session_reads_by_its_mode() {
        for (mode, state) in [
            ("responding", State::Working),
            ("input", State::Idle),
            ("approval", State::NeedsApproval),
            ("question", State::NeedsAnswer),
            ("unknown", State::Starting),
        ] {
            assert_eq!(State::of(&json!({"mode":mode}), &Value::Null), state);
        }
        assert_eq!(
            State::of(&json!({"mode":"input","starting":true}), &Value::Null),
            State::Starting
        );
    }
    #[test]
    fn a_page_held_for_its_site_needs_the_user() {
        let row = json!({"mode":"responding","browserAsk":{"id":"1","site":"https://a.test"}});
        let state = State::of(&row, &Value::Null);
        assert_eq!(state, State::NeedsSite);
        assert!(state.needs_you() && state.busy());
    }
    #[test]
    fn a_message_sent_while_another_is_answered_is_waited_for() {
        let news = json!({"kind":"user_message","text":"[fleet] Worker finished"});
        let reply = json!({"kind":"assistant_text","message_id":"m","text":"noted"});
        assert!(!reached(&[news.clone(), reply.clone()], "go"));
        let user = json!({"kind":"user_message","text":"go"});
        assert!(reached(&[news, reply.clone(), user], " go\n"));
        assert!(!reached(&[reply], "noted"));
    }
    #[test]
    fn the_answer_to_a_message_is_not_the_one_to_the_next() {
        let user = |uuid: &str, text: &str| json!({"kind":"user_message","uuid":uuid,"text":text});
        let said = |text: &str| json!({"kind":"assistant_text","message_id":text,"text":text});
        let ours = ("go".to_owned(), "a".to_owned());
        let row = |news: Value| json!({"messageReceipts":[{"uuid":"a","state":"completed"},news]});
        let reply = |row: &Value, items: &[Value]| {
            last_reply(json!({"seq":9,"items":turn_of(items, row, &ours)}))
        };
        let next = row(json!({"uuid":"b","state":"completed"}));
        let during = row(json!({"uuid":"b","state":"completed","mid_turn":true}));
        // The next message has already been answered by the time of the look.
        let after = [
            user("a", "go"),
            said("done"),
            user("b", "[fleet] go on"),
            said("noted"),
        ];
        assert_eq!(reply(&next, &after).as_deref(), Some("done"));
        assert_eq!(reply(&next, &after[1..]).as_deref(), Some("noted"));
        // One sent into the turn is shown in the middle of its reply.
        assert_eq!(reply(&during, &after).as_deref(), Some("noted"));
        let before = [
            user("b", "news"),
            said("noted"),
            user("a", "go"),
            said("done"),
        ];
        assert_eq!(reply(&next, &before).as_deref(), Some("done"));
        let together = [user("a", "go"), user("b", "news"), said("done")];
        assert_eq!(reply(&next, &together).as_deref(), Some("done"));
        // An error in the next turn is not this one's.
        let mut failed = after.to_vec();
        failed[3] = json!({"kind":"assistant_text","text":"overloaded"});
        assert!(answered(&failed).unwrap().is_err());
        assert_eq!(answered(turn_of(&failed, &next, &ours)), Some(Ok(())));
    }
    #[test]
    fn a_finished_turn_waits_a_moment_for_its_reply_to_be_shown() {
        let user = json!({"kind":"user_message","text":"go"});
        let reply = json!({"kind":"assistant_text","message_id":"m","text":"done"});
        let turn = |outcome| TurnEnd::read(&json!({"outcome":outcome,"at":5})).unwrap();
        let finished = turn("finished");
        let now = Duration::ZERO;
        // The row was ahead of the transcript.
        assert!(!told(&finished, &[], now));
        assert!(!told(&finished, std::slice::from_ref(&user), now));
        assert!(told(&finished, &[user.clone(), reply], now));
        // It said nothing.
        assert!(told(&finished, &[user], LOOK * 2));
        // Why it failed is on the row itself.
        assert!(told(&turn("failed"), &[], now));
    }
    #[test]
    fn a_row_from_before_the_message_does_not_say_how_its_turn_ended() {
        let sent = "2026-01-01T00:00:10Z";
        let items = [
            json!({"kind":"user_message","text":"go","timestamp":sent}),
            json!({"kind":"assistant_text","text":"half"}),
        ];
        let at = sent_at(&items).unwrap();
        let row = |at: i64| json!({"lastTurn":{"outcome":"finished","at":at}});
        assert!(row_is_behind(&row(at - 1), &items));
        assert!(row_is_behind(&json!({}), &items));
        assert!(!row_is_behind(&row(at + 1), &items));
    }
    #[test]
    fn a_hub_that_restarted_is_read_from_the_start() {
        assert!(counts_anew(Some(7), &json!({"seq":2,"epoch":8})));
        assert!(!counts_anew(Some(7), &json!({"seq":9,"epoch":7})));
        // Nothing to compare: a paused agent's transcript has none.
        assert!(!counts_anew(None, &json!({"seq":2,"epoch":8})));
        assert!(!counts_anew(Some(7), &json!({"seq":2,"epoch":null})));
        let turn = Turn::new("a")
            .after(&json!({"seq":9,"epoch":7}))
            .to("go", "u");
        let again = turn.again();
        assert_eq!((again.since, again.epoch), (Some(9), Some(7)));
        assert!(again.same(&turn));
        assert!(!again.same(&Turn::new("a").to("go", "another")));
    }
    #[test]
    fn a_message_is_outstanding_until_its_receipt_settles() {
        let row = |receipts: Value| json!({"messageReceipts": receipts});
        assert!(!outstanding(&json!({}), "a"), "an agent without receipts");
        let news = json!({"uuid":"b","state":"completed"});
        assert!(outstanding(&row(json!([news])), "a"));
        for (state, waits) in [
            ("queued", true),
            ("started", true),
            ("completed", false),
            ("cancelled", false),
        ] {
            let ours = json!({"uuid":"a","state":state});
            assert_eq!(outstanding(&row(json!([ours, news])), "a"), waits);
        }
    }
    #[test]
    fn a_turn_is_answered_by_what_follows_the_last_message() {
        let user = json!({"kind":"user_message","text":"go"});
        let reply = json!({"kind":"assistant_text","message_id":"m","text":"done"});
        let error = json!({"kind":"assistant_text","text":"API error"});
        assert_eq!(answered(&[]), None);
        assert_eq!(answered(std::slice::from_ref(&reply)), None);
        assert_eq!(answered(&[user.clone(), reply.clone()]), Some(Ok(())));
        assert_eq!(answered(&[user.clone(), reply.clone(), user.clone()]), None);
        assert_eq!(
            answered(&[user.clone(), reply.clone(), error.clone()]),
            Some(Err("API error".into()))
        );
        // An earlier failure the agent got past.
        assert_eq!(
            answered(&[user.clone(), error, reply.clone()]),
            Some(Ok(()))
        );
        // Nor does Workspacer answer for the agent.
        let notice = json!({"kind":"assistant_text","notice":true,"text":"Pi stopped."});
        assert_eq!(answered(&[user.clone(), notice.clone()]), None);
        assert_eq!(
            answered(&[user.clone(), reply.clone(), notice]),
            Some(Ok(()))
        );
        // Stopped with a tool just run: nobody was answered.
        let tool = json!({"kind":"tool_result","content":"ok"});
        assert_eq!(answered(&[user, reply, tool]), None);
    }
    #[test]
    fn a_turn_that_did_not_finish_is_named_and_fails_the_wait() {
        let row = |mode: &str, outcome: &str| json!({"sessionId":"a","mode":mode,"lastTurn":{"outcome":outcome,"at":5}});
        for (outcome, idle, over, ok) in [
            ("finished", "idle", "ended", true),
            ("failed", "failed", "failed", false),
            ("sign_in", "failed", "failed", false),
            ("limit", "limit", "limit", false),
            ("stopped", "stopped", "ended", false),
            ("interrupted", "interrupted", "interrupted", false),
            ("blocked", "blocked", "blocked", false),
        ] {
            for (mode, word) in [("input", idle), ("stopped", over)] {
                let row = row(mode, outcome);
                let state = State::of(&row, &Value::Null);
                assert_eq!(state.says(&row), word, "{mode} {outcome}");
            }
            let turn = TurnEnd::read(&row("input", outcome)["lastTurn"]).unwrap();
            assert_eq!(verdict(&turn).code() == 0, ok, "{outcome}");
        }
        let working = row("responding", "failed");
        assert_eq!(State::of(&working, &Value::Null).says(&working), "working");
        let turn = TurnEnd::read(&json!({"outcome":"failed","reason":"API Error: 529","at":5}));
        match verdict(&turn.unwrap()) {
            Outcome::Failed(why) => assert_eq!(why, "API Error: 529"),
            other => panic!("{other:?}"),
        }
    }
    #[test]
    fn several_agents_report_the_most_serious_code() {
        assert_eq!(worst([]), 0);
        assert_eq!(worst([0, 124, 0]), 124);
        assert_eq!(worst([124, 4, 0]), 4);
        assert_eq!(worst([4, 1, 124]), 1);
    }
}
