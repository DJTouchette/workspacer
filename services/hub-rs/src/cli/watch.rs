//! What a session is doing, and waiting for it to finish or need the user.
use super::{
    target::{Target, exit, stop},
    transcript,
};
use crate::client::Client;
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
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
            } else if crate::services::sessions::session_open::idle_stopped(row)
                || (!open["open"][id].is_null() && open["ended"][id].is_null())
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
            Self::Idle => "idle",
            Self::Paused => "paused",
            Self::Ended => "ended",
            Self::Failed => "failed",
        }
    }
    pub fn needs_you(self) -> bool {
        matches!(self, Self::NeedsApproval | Self::NeedsAnswer)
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
    pub fn close(&self) {
        self.client.close();
    }
}

/// Whether the last message in `items` has been dealt with: `Some(Err)` when
/// the turn ended in an error.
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
    let last = after.iter().rev().find(|item| {
        matches!(
            item["kind"].as_str(),
            Some("assistant_text" | "tool_result")
        )
    })?;
    Some(match transcript::error(last) {
        Some(why) => Err(why.to_owned()),
        None => Ok(()),
    })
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

/// When the agent finished with message `uuid`, by its receipt.
fn settled(row: &Value, uuid: &str) -> Option<i64> {
    row["messageReceipts"]
        .as_array()?
        .iter()
        .find(|receipt| receipt["uuid"] == uuid && receipt["state"] == "completed")?["at"]
        .as_i64()
}

/// How many of `items` there are before the first message sent after `at`:
/// what follows that one answers it, and not what was finished with at `at`.
fn until(items: &[Value], at: i64) -> usize {
    let later = |item: &Value| {
        matches!(
            item["kind"].as_str(),
            Some("user_message" | "slash_command")
        ) && item["timestamp"]
            .as_str()
            .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
            .is_some_and(|time| time.timestamp_millis() > at)
    };
    items.iter().position(later).unwrap_or(items.len())
}

/// Follows one session's turn from look to look.
pub(super) struct Turn {
    pub id: String,
    /// Only what the transcript holds after this counts.
    pub since: Option<u64>,
    /// The message whose answer is waited for: its words and its uuid.
    message: Option<(String, String)>,
    /// The message the turn is for, and when the agent finished with it.
    uuid: Option<String>,
    settled: Option<i64>,
    worked: bool,
    idle_since: Option<Instant>,
    /// The request seen at the last look: one a rule settles at once is
    /// gone by the next.
    asked: bool,
}
impl Turn {
    pub fn new(id: &str, since: Option<u64>) -> Self {
        Self {
            id: id.to_owned(),
            since,
            message: None,
            uuid: None,
            settled: None,
            worked: false,
            idle_since: None,
            asked: false,
        }
    }
    /// Wait for the answer to this message, not to one that got there first.
    pub fn to(mut self, text: &str, uuid: &str) -> Self {
        self.message = Some((text.to_owned(), uuid.to_owned()));
        self.started_by(uuid)
    }
    /// The message this turn is for, so that its reply can be told from the
    /// reply to a later one.
    pub fn started_by(mut self, uuid: &str) -> Self {
        self.uuid = Some(uuid.to_owned());
        self
    }
    /// Drop from the conversation `read` what was said after this turn.
    pub fn trim(&self, read: &mut Value) {
        if let (Some(at), Some(items)) = (self.settled, read["items"].as_array_mut()) {
            items.truncate(until(items, at));
        }
    }
    /// One look: how the turn ended, or `None` while it goes on.
    pub async fn look(&mut self, watch: &mut Watch<'_>) -> Result<Option<Outcome>> {
        let row = watch.row(&self.id).await?;
        let state = State::of(&row, &Value::Null);
        self.settled = self.uuid.as_deref().and_then(|uuid| settled(&row, uuid));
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
        let read = watch.conversation(&self.id, self.since).await?;
        let items = read["items"].as_array().map_or(&[][..], Vec::as_slice);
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
        let answer = answered(items)
            .filter(|_| !waiting && ours.is_none_or(|(text, _)| reached(items, text)));
        match (state, answer) {
            (_, answer) if interrupted && answer != Some(Ok(())) => Ok(Some(Outcome::Failed(
                "it was interrupted before it finished".into(),
            ))),
            // Ended by somebody in the middle of its turn.
            (State::Ended, _) if self.worked => Ok(Some(Outcome::Failed(
                "it was stopped before it finished".into(),
            ))),
            (_, Some(Ok(()))) => Ok(Some(Outcome::Finished)),
            (_, Some(Err(why))) => Ok(Some(Outcome::Failed(why))),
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
    fn a_message_sent_while_another_is_answered_is_waited_for() {
        let news = json!({"kind":"user_message","text":"[fleet] Worker finished"});
        let reply = json!({"kind":"assistant_text","message_id":"m","text":"noted"});
        assert!(!reached(&[news.clone(), reply.clone()], "go"));
        let user = json!({"kind":"user_message","text":"go"});
        assert!(reached(&[news, reply.clone(), user], " go\n"));
        assert!(!reached(&[reply], "noted"));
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
    fn a_reply_ends_before_a_message_sent_once_it_was_done() {
        let row = json!({"messageReceipts":[
            {"uuid":"a","state":"completed","at":2000},{"uuid":"b","state":"started","at":3000}]});
        assert_eq!(settled(&row, "a"), Some(2000));
        assert_eq!(settled(&row, "b"), None);
        assert_eq!(settled(&json!({}), "a"), None);
        let user = |at: &str| json!({"kind":"user_message","timestamp":at});
        let reply = json!({"kind":"assistant_text","timestamp":"1970-01-01T00:00:09Z"});
        let (ours, during) = (user("1970-01-01T00:00:01Z"), user("1970-01-01T00:00:01.5Z"));
        let later = user("1970-01-01T00:00:02.5Z");
        let read = [&ours, &reply, &later, &reply].map(Value::clone);
        assert_eq!(until(&read, 2000), 2);
        // Read in the middle of the turn, so what follows may be its end.
        let read = [&ours, &reply, &during, &reply].map(Value::clone);
        assert_eq!(until(&read, 2000), 4);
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
        assert_eq!(answered(&[user, error, reply]), Some(Ok(())));
    }
    #[test]
    fn several_agents_report_the_most_serious_code() {
        assert_eq!(worst([]), 0);
        assert_eq!(worst([0, 124, 0]), 124);
        assert_eq!(worst([124, 4, 0]), 4);
        assert_eq!(worst([4, 1, 124]), 1);
    }
}
