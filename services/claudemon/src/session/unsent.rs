//! Messages for Claude and Codex that were taken from the user, on their way to
//! the agent: written down before the API answers, and kept until the agent is
//! known to have them. An engine that is stopped, updated or killed in between
//! leaves them to the next one, which sends what was never sent to an agent
//! that still runs, and else shows in the chat what it did not get.
//!
//! (The other providers' drivers keep theirs in the agent's own record.)

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use workspacer_kernel::user_request::is_claude_meta;

use super::conversation::{ConversationItem, ConversationStore};
use super::pasted::{letters, plain};
use super::prompt_cache::now_ms;
use super::provider_status::MessageReceipt;
use super::state::{Provider, SessionMode, SessionState, Transport};
use super::SessionStore;
use crate::providers::adapter::session_adapter;
use crate::providers::{
    may_not_have_got, never_got, rfc3339_of_ms, save_chat, say, stopped_before,
};
use crate::store::history::HistoryFacts;
use crate::store::Db;

/// How far a message came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Waiting = 0,
    /// On the connection to the agent, or taken by it.
    Handed = 1,
    /// Typed into the agent's terminal.
    Typed = 2,
    /// The agent began with it, as its hook told.
    Begun = 3,
}

impl Step {
    pub(crate) fn from_number(number: i64) -> Self {
        match number {
            0 => Self::Waiting,
            1 => Self::Handed,
            3 => Self::Begun,
            _ => Self::Typed,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Message {
    pub(crate) id: String,
    pub(crate) text: String,
    /// When the user sent it, or the agent may have begun with it (epoch ms).
    pub(crate) at: i64,
    pub(crate) step: Step,
    /// The engine's time with the agent that it waits in (see
    /// [`crate::agent_shim::AgentProcess::stint`]); none before the agent runs.
    pub(crate) stint: Option<String>,
    /// An engine before this one took it.
    pub(crate) earlier: bool,
}

impl Message {
    fn is_typed(&self) -> bool {
        matches!(self.step, Step::Typed | Step::Begun)
    }
}

#[derive(Debug, Clone, Copy)]
struct Since {
    at: Instant,
    /// How many prompts the agent had had by then.
    prompts: u64,
}

#[derive(Debug, Default)]
struct Kept {
    /// This engine runs the session, or did.
    runs: bool,
    /// With a new conversation, whose first message is the one History shows.
    is_new: bool,
    is_listed: bool,
    stint: Option<String>,
    messages: Vec<Message>,
    /// When each typed or handed message became so, in this engine's time.
    since: HashMap<String, Since>,
    /// Since when the agent is seen at its prompt.
    at_prompt: Option<Instant>,
}

impl Since {
    fn now(prompts: u64) -> Self {
        Self {
            at: Instant::now(),
            prompts,
        }
    }
}

impl Kept {
    fn drop_all(&mut self, ids: &[&str]) {
        self.since.retain(|id, _| !ids.contains(&id.as_str()));
        self.messages.retain(|m| !ids.contains(&m.id.as_str()));
    }

    /// Left by an engine before the last one: another may have run the agent in
    /// between, which knew nothing of it.
    fn is_stale(&self, message: &Message) -> bool {
        message.step == Step::Waiting && message.stint != self.stint
    }
}

#[derive(Default)]
struct Shared {
    db: OnceLock<Db>,
    sessions: Mutex<HashMap<String, Kept>>,
    /// Held while the messages of an agent that is gone go into its chat.
    settling: tokio::sync::Mutex<()>,
}

/// All sessions' messages on their way.
#[derive(Clone, Default)]
pub(crate) struct Unsent(Arc<Shared>);

/// Those of one session; of none by default.
#[derive(Clone, Default)]
pub(crate) struct OnTheWay {
    all: Unsent,
    session_id: String,
}

impl std::fmt::Debug for OnTheWay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OnTheWay({})", self.session_id)
    }
}

impl Unsent {
    /// Take over what earlier engines left, and keep this one's in `db` too.
    pub(crate) fn keep_in(&self, db: &Db) {
        let left = db.unsent().unwrap_or_else(|err| {
            tracing::warn!(?err, "reading the messages on their way failed");
            HashMap::new()
        });
        let mut sessions = self.sessions();
        for (session_id, messages) in left {
            sessions.entry(session_id).or_default().messages = messages;
        }
        let _ = self.0.db.set(db.clone());
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Kept>> {
        (self.0.sessions.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn of(&self, session_id: &str) -> OnTheWay {
        OnTheWay {
            all: self.clone(),
            session_id: session_id.to_owned(),
        }
    }

    /// Nothing is left of a session that was deleted.
    pub(crate) async fn forget(&self, session_id: &str) {
        let _settling = self.0.settling.lock().await;
        self.sessions().remove(session_id);
    }

    fn with_any(&self) -> Vec<String> {
        let sessions = self.sessions();
        let any = sessions
            .iter()
            .filter(|(_, kept)| !kept.messages.is_empty());
        any.map(|(id, _)| id.clone()).collect()
    }
}

impl OnTheWay {
    fn kept<T>(&self, act: impl FnOnce(&mut Kept) -> T) -> Option<T> {
        self.all.sessions().get_mut(&self.session_id).map(act)
    }

    fn write(&self, message: &Message) {
        self.write_all(&[message], &[]);
    }

    fn write_all(&self, messages: &[&Message], done: &[&str]) {
        if let Some(db) = self.all.0.db.get() {
            db.keep_unsent(&self.session_id, messages, done);
        }
    }

    /// The session starts, with a new conversation or an earlier one, and its
    /// messages are kept from here on.
    pub(crate) fn begins(&self, is_new: bool) {
        let mut sessions = self.all.sessions();
        let kept = sessions.entry(self.session_id.clone()).or_default();
        *kept = Kept {
            runs: true,
            is_new,
            messages: std::mem::take(&mut kept.messages),
            ..Kept::default()
        };
    }

    /// Its agent runs. What came before that waits in this stint too.
    pub(crate) fn runs_as(&self, stint: String) {
        let mut sessions = self.all.sessions();
        let kept = sessions.entry(self.session_id.clone()).or_default();
        kept.runs = true;
        kept.stint = Some(stint);
        for message in &mut kept.messages {
            message.stint.clone_from(&kept.stint);
            self.write(message);
        }
    }

    /// Its agent ran on without an engine. Returns what was on its way: to send
    /// is what still waits, but for what is older than the engine before this
    /// one; [`watch`] tells about that.
    pub(crate) fn goes_on(&self, stint: String, before: Option<String>) -> Vec<Message> {
        self.begins(false);
        let left = self.kept(|kept| {
            // The first engine may have ended before it noted that it ran.
            let first = before.as_ref().is_some_and(|stint| stint.ends_with("#1"));
            kept.stint = Some(stint);
            let mut left = Vec::new();
            for message in &mut kept.messages {
                if !message.earlier {
                    // Taken by this engine meanwhile, and on its way in it.
                    message.stint.clone_from(&kept.stint);
                    self.write(message);
                    continue;
                }
                let is_last = message.stint == before || first && message.stint.is_none();
                if message.step == Step::Waiting && !is_last {
                    continue;
                }
                message.stint.clone_from(&kept.stint);
                kept.since.insert(message.id.clone(), Since::now(0));
                self.write(message);
                left.push(message.clone());
            }
            left
        });
        left.unwrap_or_default()
    }

    /// Keep a message that was just taken from the user. Returns its id, if the
    /// messages of this session are kept.
    pub(crate) fn add(
        &self,
        id: Option<String>,
        text: &str,
        state: impl FnOnce() -> Option<SessionState>,
    ) -> Option<String> {
        let (message, unlisted) = self.kept(|kept| {
            if !kept.runs {
                return None;
            }
            let unlisted = !std::mem::replace(&mut kept.is_listed, true);
            let message = Message {
                id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                text: text.to_owned(),
                at: now_ms(),
                step: Step::Waiting,
                stint: kept.stint.clone(),
                earlier: false,
            };
            kept.messages.retain(|other| other.id != message.id);
            kept.messages.push(message.clone());
            self.write(&message);
            Some((message, unlisted.then_some(kept.is_new)))
        })??;
        // A session without a row in History is in no list after a restart.
        if let (Some(db), Some(is_new)) = (self.all.0.db.get(), unlisted) {
            if let Some(mut state) = state() {
                if is_new {
                    state.first_prompt.get_or_insert_with(|| text.to_owned());
                }
                if let Err(err) = db.record_history(&[(HistoryFacts::from_state(&state), true)]) {
                    tracing::warn!(session = %self.session_id, ?err, "recording a session failed");
                }
            }
        }
        Some(message.id)
    }

    fn steps(&self, id: &str, step: Step, prompts: u64) {
        self.kept(|kept| {
            let Some(message) = kept.messages.iter_mut().find(|message| message.id == id) else {
                return;
            };
            message.earlier = false;
            if message.step != step {
                message.step = step;
                self.write(message);
            }
            // The prompts before it that the agent has not begun with come first.
            let is_typed = |m: &&Message| m.step == Step::Typed && m.id != id;
            let before = kept.messages.iter().filter(is_typed);
            let before = before.filter_map(|m| Some(kept.since.get(&m.id)?.prompts + 1));
            let prompts = before.max().unwrap_or_default().max(prompts);
            kept.since.insert(id.to_owned(), Since::now(prompts));
        });
    }

    /// It waits for nothing any more: [`watch`] tells about it.
    pub(crate) fn never_goes(&self, id: &str) {
        self.kept(|kept| {
            if let Some(message) = kept.messages.iter_mut().find(|message| message.id == id) {
                message.stint = Some(String::new());
                self.write(message);
            }
        });
    }

    /// It is about to go to the agent.
    pub(crate) fn hand_over(&self, id: &str) {
        self.steps(id, Step::Handed, 0);
    }

    /// The agent did not take it after all.
    pub(crate) fn take_back(&self, id: &str) {
        self.steps(id, Step::Waiting, 0);
    }

    /// It is about to be typed into the agent's terminal, which had `prompts` so
    /// far. What is for the terminal itself leaves no trace to look for.
    pub(crate) fn type_in(&self, id: &str, text: &str, prompts: u64) {
        if text.trim_start().starts_with(['/', '!']) {
            self.got(id);
        } else {
            self.steps(id, Step::Typed, prompts);
        }
    }

    /// The agent began with a prompt, as its hook told. That it has the messages
    /// in it shows in the chat; until then they may still go without a trace.
    /// Returns the last of them, if nothing else is in it.
    pub(super) fn begun(&self, prompt: &Prompt) -> Option<String> {
        self.kept(|kept| {
            let of_step = |step| kept.messages.iter().filter(move |m| m.step == step);
            let new: Vec<&Message> = of_step(Step::Typed).collect();
            // One that the agent put back may be sent once more, or stand before
            // one that is new.
            let again: Vec<&Message> = of_step(Step::Begun).collect();
            let all: Vec<&Message> = kept.messages.iter().filter(|m| m.is_typed()).collect();
            let run = |text: &str, place, of| {
                [&new, &again, &all].into_iter().find_map(|open| {
                    let (run, rest) = run_of(open, text, place, of)?;
                    Some((&open[run], rest))
                })
            };
            let just_that = run(prompt.text, Place::Whole, plain).map(|(run, _)| run);
            let all_new = || (prompt.is_ours && may_be(&new, prompt.text)).then_some(&new[..]);
            let just_that = just_that.or_else(all_new);
            let text = just_that.and_then(|run| Some(run.last()?.text.clone()));
            let mut ids: HashSet<String> = just_that
                .iter()
                .copied()
                .flatten()
                .map(|m| m.id.clone())
                .collect();
            if just_that.is_none() {
                let mut left = prompt.text.to_owned();
                for (place, of) in READINGS {
                    if let Some((run, rest)) = run(&left, place, of) {
                        ids.extend(run.iter().map(|m| m.id.clone()));
                        left = rest;
                    }
                }
            }
            if ids.is_empty() {
                return None;
            }

            // What the chat has from then on is of this prompt or a later one.
            let typed = ids.iter().filter_map(|id| kept.since.get(id));
            let typed = typed.map(|since| now_ms() - since.at.elapsed().as_millis() as i64);
            let from = typed.chain(prompt.rested_at).max();
            let (mut others, mut is_behind) = (0, false);
            for message in &mut kept.messages {
                if ids.contains(&message.id) {
                    is_behind = true;
                    message.step = Step::Begun;
                    message.at = message.at.max(from.unwrap_or_default());
                    let since = Since::now(prompt.nth.saturating_sub(1));
                    kept.since.insert(message.id.clone(), since);
                } else if message.step == Step::Typed {
                    // Each of them waits for a prompt of its own, behind this one.
                    // But one before it may be in a prompt that was not known.
                    let waits = |since: &&mut Since| is_behind || since.prompts + 1 >= prompt.nth;
                    if let Some(since) = kept.since.get_mut(&message.id).filter(waits) {
                        since.prompts = prompt.nth + others;
                        others += 1;
                    }
                }
            }
            let begun = kept.messages.iter().filter(|m| ids.contains(&m.id));
            self.write_all(&begun.collect::<Vec<_>>(), &[]);
            text
        })
        .flatten()
    }

    /// The first message with this `text` that waits, for a driver that only has
    /// that.
    pub(crate) fn waiting(&self, text: &str) -> Option<String> {
        self.kept(|kept| {
            let waits = |m: &&Message| m.step == Step::Waiting && !kept.is_stale(m);
            let mut waiting = kept.messages.iter().filter(waits);
            Some(waiting.find(|m| m.text == text)?.id.clone())
        })
        .flatten()
    }

    /// The agent has it, or the user knows that it does not.
    pub(crate) fn got(&self, id: &str) {
        self.got_all(&[id]);
    }

    fn got_all(&self, ids: &[&str]) {
        let removed = self.kept(|kept| {
            let before = kept.messages.len();
            kept.drop_all(ids);
            kept.messages.len() < before
        });
        if removed == Some(true) {
            self.write_all(&[], ids);
        }
    }

    /// Whether the chat has this message of an earlier engine's.
    pub(crate) fn is_shown(&self, conv: &ConversationStore, id: &str) -> bool {
        let is_earlier = |message: &Message| message.id == id && message.earlier;
        self.left().iter().any(is_earlier) && self.shown(conv).contains_key(id)
    }

    /// Those that the chat has, and since when.
    fn shown(&self, conv: &ConversationStore) -> HashMap<String, i64> {
        let left = self.left();
        let found = in_chat(conv, &self.session_id, &left);
        let found = left.into_iter().zip(found);
        found.filter_map(|(m, at)| Some((m.id, at?))).collect()
    }

    /// The chat has each of `ids` since the time that [`Self::shown`] gave: that
    /// item is no other message's. One that came behind it, perhaps with the same
    /// words, can only stand further down.
    fn shows(&self, ids: &[&str], shown: &HashMap<String, i64>) {
        self.kept(|kept| {
            let (mut from, mut moved) = (i64::MIN, HashSet::new());
            for message in &mut kept.messages {
                if let Some(at) = shown.get(&message.id) {
                    from = from.max(at + 1);
                } else if message.step != Step::Begun && message.at < from {
                    message.at = from;
                    moved.insert(message.id.clone());
                }
            }
            kept.drop_all(ids);
            let moved = kept.messages.iter().filter(|m| moved.contains(&m.id));
            self.write_all(&moved.collect::<Vec<_>>(), ids);
        });
    }

    pub(crate) fn is_waiting(&self, id: &str) -> bool {
        let is_it = |m: &Message| m.id == id && m.step == Step::Waiting;
        self.kept(|kept| kept.messages.iter().any(is_it)) == Some(true)
    }

    pub(crate) fn left(&self) -> Vec<Message> {
        self.kept(|kept| kept.messages.clone()).unwrap_or_default()
    }
}

/// A message of the user's as a chat shows it.
struct Shown {
    id: Option<String>,
    text: String,
    at: Option<i64>,
}

fn ms(at: &Option<String>) -> Option<i64> {
    let format = &time::format_description::well_known::Rfc3339;
    let at = time::OffsetDateTime::parse(at.as_deref()?, format).ok()?;
    i64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

/// When the agent wrote it down, if it did: a message of the user's, what it
/// takes for one, or what it said or did. What the engine put in is none.
fn written_at(item: &ConversationItem) -> Option<i64> {
    match item {
        ConversationItem::UserMessage {
            uuid: None,
            receipt_uuid: Some(_),
            ..
        } => None,
        ConversationItem::UserMessage { timestamp, .. }
        | ConversationItem::SlashCommand { timestamp, .. }
        | ConversationItem::CommandOutput { timestamp, .. }
        | ConversationItem::AssistantText { timestamp, .. }
        | ConversationItem::Reasoning { timestamp, .. }
        | ConversationItem::ToolUse { timestamp, .. } => ms(timestamp),
        _ => None,
    }
}

fn shown(item: &ConversationItem) -> Option<Shown> {
    match item {
        ConversationItem::UserMessage {
            text,
            uuid,
            receipt_uuid,
            timestamp,
            ..
        } => Some(Shown {
            id: uuid.clone().or_else(|| receipt_uuid.clone()),
            text: text.clone(),
            at: ms(timestamp),
        }),
        ConversationItem::SlashCommand {
            name,
            args,
            timestamp,
        } => Some(Shown {
            id: None,
            text: format!("/{name} {}", args.as_deref().unwrap_or_default()),
            at: ms(timestamp),
        }),
        _ => None,
    }
}

/// What the agent in a terminal began with.
pub(super) struct Prompt<'a> {
    pub(super) text: &'a str,
    /// How many it had with this one.
    pub(super) nth: u64,
    /// Nobody but this engine typed there since it began with one before.
    pub(super) is_ours: bool,
    /// When it last came to rest before this one (epoch ms).
    pub(super) rested_at: Option<i64>,
}

/// Whether `prompt`, with which the agent began where nobody else typed, is all
/// of `messages`, whatever it made of their text: one of one message is. Of
/// several it may be only the first ones, and then it is clearly shorter.
fn may_be(messages: &[&Message], prompt: &str) -> bool {
    let length = |text: &str| plain(text).chars().count();
    let all: usize = messages.iter().map(|m| length(&m.text)).sum();
    let Some(last) = messages.last() else {
        return false;
    };
    // Claude has prompts of its own, as when a shell in the background ends.
    let is_claudes = is_claude_meta(prompt) && !messages.iter().any(|m| is_claude_meta(&m.text));
    !is_claudes && (messages.len() == 1 || length(prompt) + length(&last.text) / 2 >= all)
}

/// Where in a prompt messages stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Whole,
    /// Behind something else: a draft, or what the agent put back.
    End,
    Start,
}

type Reading = (Place, fn(&str) -> String);

/// How a prompt is compared with the messages that are open, the surest first.
const READINGS: [Reading; 6] = [
    (Place::Whole, plain),
    (Place::Whole, letters),
    (Place::End, plain),
    (Place::End, letters),
    (Place::Start, plain),
    (Place::Start, letters),
];

/// Which of `messages`, in the order they were typed, stand one behind the other
/// at that place in `prompt`, and what else is in it: Claude takes those that
/// waited for a turn to end as one. They are compared by what `of` leaves of a
/// text; one of which it leaves nothing is in no run.
fn run_of(
    messages: &[&Message],
    prompt: &str,
    place: Place,
    of: fn(&str) -> String,
) -> Option<(Range<usize>, String)> {
    if messages.is_empty() || prompt.is_empty() {
        return None;
    }
    let prompt = of(prompt);
    let texts: Vec<String> = messages.iter().map(|m| of(&m.text)).collect();
    // How many of `texts` stand there, and the rest.
    fn walk<'a>(
        mut left: &'a str,
        texts: impl Iterator<Item = &'a String>,
        cut: fn(&'a str, &'a str) -> Option<&'a str>,
    ) -> (usize, &'a str) {
        let mut count = 0;
        for text in texts {
            match cut(left, text).filter(|_| !text.is_empty()) {
                Some(rest) => (count, left) = (count + 1, rest),
                None => break,
            }
        }
        (count, left)
    }
    if place == Place::End {
        return (1..=texts.len()).rev().find_map(|end| {
            let before = texts[..end].iter().rev();
            let (count, rest) = walk(&prompt, before, |left, text| left.strip_suffix(text));
            (count > 0).then(|| (end - count..end, rest.to_owned()))
        });
    }
    (0..texts.len()).find_map(|first| {
        let behind = texts[first..].iter();
        let (count, rest) = walk(&prompt, behind, |left, text| left.strip_prefix(text));
        let fits = count > 0 && (place == Place::Start || rest.is_empty());
        fits.then(|| (first..first + count, rest.to_owned()))
    })
}

/// By how much an item may stand too far down in a chat (ms).
const MARGIN: i64 = 60_000;

/// Since when the chat has each of `messages`, if it does (epoch ms). Each of its
/// items is for one of them, or for several that the agent took as one: so all
/// that are open are asked about together.
fn in_chat(conv: &ConversationStore, session_id: &str, messages: &[Message]) -> Vec<Option<i64>> {
    type Found<'a> = HashMap<&'a str, i64>;
    let Some(oldest) = messages.iter().map(|m| m.at).min() else {
        return Vec::new();
    };
    // Only what came since: a chat can be long, and this is asked often.
    let (mut items, mut written) = (Vec::new(), Vec::new());
    conv.look_back(session_id, |item| {
        let at = written_at(item);
        items.extend(shown(item));
        written.extend(at);
        let is_of_the_agent = !matches!(item, ConversationItem::UserMessage { .. });
        !is_of_the_agent || at.is_none_or(|at| at > oldest - MARGIN)
    });
    items.reverse();
    written.reverse();
    let mut found = Found::new();
    // By its id where the chat knows that, and else by what it says.
    items.retain(|item| {
        let ours = messages.iter().find(|m| Some(&m.id) == item.id.as_ref());
        found.extend(ours.map(|m| (m.id.as_str(), item.at.unwrap_or(m.at))));
        ours.is_none()
    });
    let open = |found: &Found, item: &Shown| -> Vec<&Message> {
        let since = |m: &&Message| item.at.is_some_and(|at| at >= m.at);
        let open = messages
            .iter()
            .filter(|m| !found.contains_key(m.id.as_str()));
        open.filter(since).collect()
    };
    // The agent has one that it began with if it wrote down anything since. The
    // first of the user's from then until it began with the next one is its item,
    // whatever stands in it.
    let begun = || messages.iter().filter(|m| m.step == Step::Begun);
    let starts: BTreeSet<i64> = begun().map(|m| m.at).collect();
    for start in &starts {
        if let Some(at) = written.iter().copied().find(|at| at >= start) {
            let all = begun().filter(|m| m.at == *start);
            found.extend(all.map(|m| (m.id.as_str(), at)));
        }
        let end = starts.range(start + 1..).next();
        let its = |at: i64| at >= *start && end.is_none_or(|end| at < *end);
        let item = items.iter().position(|item| item.at.is_some_and(its));
        item.map(|item| items.remove(item));
    }
    // In all items the surest way first, so that none that says just that is
    // taken for another message.
    for (place, of) in READINGS {
        for item in &mut items {
            let open = open(&found, item);
            let Some((run, rest)) = run_of(&open, &item.text, place, of) else {
                continue;
            };
            let run = open[run].iter();
            found.extend(run.map(|m| (m.id.as_str(), item.at.unwrap_or(m.at))));
            item.text = rest;
        }
    }
    let found = messages.iter().map(|m| found.get(m.id.as_str()).copied());
    found.collect()
}

/// Show the user `messages` that the agent does not have: those the chat lacks
/// by what it `shown` before anything was put in, and after them `notice`. They
/// are on no record after that.
fn tell(
    conv: &ConversationStore,
    way: &OnTheWay,
    (messages, shown): (&[Message], &HashMap<String, i64>),
    notice: impl FnOnce(usize) -> Option<String>,
) {
    let Some(notice) = notice(messages.len()) else {
        return;
    };
    let id = &way.session_id;
    let lacking = messages.iter().filter(|m| !shown.contains_key(&m.id));
    let lacking = lacking.map(|message| ConversationItem::UserMessage {
        text: message.text.clone(),
        uuid: None,
        // Nothing can be rewound to it: it is in no file of the agent's.
        receipt_uuid: Some(message.id.clone()),
        message_id: None,
        timestamp: rfc3339_of_ms(message.at),
    });
    conv.push(id, lacking.collect());
    say(conv, id, notice);
}

fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|message| message.id.as_str()).collect()
}

/// Tell about `messages` for an agent that runs on, which may have them.
pub(crate) async fn doubt(
    conv: &ConversationStore,
    way: &OnTheWay,
    label: &str,
    messages: &[Message],
) {
    let shown = way.shown(conv);
    tell(conv, way, (messages, &shown), |n| {
        may_not_have_got(label, n)
    });
    save_chat(conv, &way.session_id).await;
    way.got_all(&ids(messages));
}

fn label(state: Option<&SessionState>) -> &'static str {
    match state.map(|state| &state.provider) {
        Some(Provider::Claude) => "Claude",
        Some(Provider::Codex) => "Codex",
        _ => "The agent",
    }
}

/// What Claude's CLI says about the message `id`.
fn receipt<'a>(state: Option<&'a SessionState>, id: &str) -> Option<&'a MessageReceipt> {
    let mut receipts = state?.provider_status.message_receipts.iter();
    receipts.find(|receipt| receipt.uuid == id)
}

/// Whether it says that `id` still waits for the turn that runs to end.
fn is_queued(state: Option<&SessionState>, id: &str) -> bool {
    receipt(state, id).is_some_and(|receipt| receipt.mid_turn && receipt.state == "queued")
        && state.is_some_and(|state| state.mode != SessionMode::Input)
}

/// The ids of Claude's or Codex's own records of what it was sent, of those
/// that `messages` have.
pub(crate) async fn on_record(state: &Option<SessionState>, messages: &[Message]) -> Vec<String> {
    let Some(state) = state else {
        return Vec::new();
    };
    let ids: Vec<String> = messages.iter().map(|message| message.id.clone()).collect();
    if ids.is_empty() {
        return ids;
    }
    let files = session_adapter(state).transcripts(state).await;
    let read = tokio::task::spawn_blocking(move || {
        use std::io::BufRead;
        let mut left = ids.clone();
        for file in files
            .iter()
            .filter_map(|file| std::fs::File::open(file).ok())
        {
            let lines = std::io::BufReader::new(file).split(b'\n');
            for line in lines.map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                left.retain(|id| !line.contains(id));
            }
        }
        ids.into_iter().filter(|id| !left.contains(id)).collect()
    });
    read.await.unwrap_or_default()
}

/// The agent of `session_id` is gone: put into its chat what it did not get, as
/// far as that is not there, and say so.
pub(crate) async fn settle(store: &SessionStore, conv: &ConversationStore, session_id: &str) {
    let way = store.unsent().of(session_id);
    if way.left().is_empty() {
        return;
    }
    // This engine leaves, and the agent stays.
    if crate::agent_shim::detaching() && crate::agent_shim::is_shimmed(session_id) {
        return;
    }
    let _settling = way.all.0.settling.lock().await;
    let messages = way.left();
    let generation = store.spawn_generation(session_id);
    let state = match (store.get(session_id), way.all.0.db.get()) {
        (None, Some(db)) => crate::daemon::chat_import::ended(db, session_id).await,
        (state, _) => state,
    };
    let opened = !conv.is_driven(session_id);
    if messages.is_empty() || opened && !conv.saves_chats() {
        return;
    }
    // Whose chat it is has to be known to save it.
    if opened && state.is_none() {
        return;
    }
    if opened {
        if let Some(db) = way.all.0.db.get() {
            use crate::daemon::chat_import::bring_up_whole;
            if let Err(why) = bring_up_whole(conv, db, session_id, state.clone()).await {
                tracing::warn!(session = %session_id, %why, "a chat is told what its agent did not get without all of its history");
            }
        }
        let (owner, id) = (conv.clone(), session_id.to_owned());
        let provider = state.as_ref().map(|s| s.provider.as_str().to_owned());
        let cwd = state.as_ref().and_then(|s| s.cwd.clone());
        let open = tokio::task::spawn_blocking(move || {
            let chat = owner.load_chat(&id);
            let provider = provider.as_deref().unwrap_or_default();
            owner.open_chat(&id, provider, cwd.as_deref(), chat);
        });
        let _ = open.await;
    } else if messages.iter().any(Message::is_typed) {
        conv.until_read(session_id, LAST_ROWS).await;
    }

    let shown = way.shown(conv);
    let recorded = on_record(&state, &messages).await;
    let is_claude = state.as_ref().is_some_and(|s| s.provider.is_claude());
    let is_begun = |id: &str| receipt(state.as_ref(), id).is_some_and(|r| r.state != "queued");
    // In the order they were sent, and whether it is known that they are missed.
    let mut told: Vec<(bool, Vec<Message>)> = Vec::new();
    // A command is on no record, but what it was given behind one is.
    let last = messages.iter().rposition(|m| recorded.contains(&m.id));
    for (ix, message) in messages.iter().enumerate() {
        let is_missed = match message.step {
            Step::Waiting => true,
            Step::Handed if recorded.contains(&message.id) => continue,
            Step::Handed if message.text.starts_with('/') && Some(ix) < last => continue,
            Step::Handed if is_queued(state.as_ref(), &message.id) => true,
            Step::Handed if is_begun(&message.id) => continue,
            // Codex tells when it reads a message.
            Step::Handed if !message.earlier && !is_claude => true,
            Step::Typed | Step::Begun if shown.contains_key(&message.id) => continue,
            Step::Handed | Step::Typed | Step::Begun => false,
        };
        match told.last_mut() {
            Some((same, list)) if *same == is_missed => list.push(message.clone()),
            _ => told.push((is_missed, vec![message.clone()])),
        }
    }
    let label = label(state.as_ref());
    store.with_generation(session_id, generation, || {
        for (is_missed, messages) in &told {
            tell(conv, &way, (messages, &shown), |n| match is_missed {
                true => stopped_before(label, n),
                false => may_not_have_got(label, n),
            });
        }
    });
    save_chat(conv, session_id).await;
    way.got_all(&ids(&messages));
    if opened {
        store.with_generation(session_id, generation, || conv.forget(session_id));
    }
}

/// How long the end of a terminal's transcript may take to be read.
const LAST_ROWS: Duration = Duration::from_secs(2);
/// How long a session is over before [`watch`] settles it: its driver does, if
/// it has one.
const IS_OVER: Duration = Duration::from_secs(1);
/// How long what the agent has may take to show.
const TAKES: Duration = Duration::from_secs(5);

/// Settle what earlier engines left for agents that are gone by now.
pub(crate) async fn settle_left(store: SessionStore, conv: ConversationStore) {
    let (store, conv) = (&store, &conv);
    for id in store.unsent().with_any() {
        let over = |state: SessionState| state.mode == SessionMode::Stopped;
        if store.get(&id).is_none_or(over) {
            settle(store, conv, &id).await;
        }
    }
}

/// Learn from each session's state and chat which messages its agent has, where
/// no driver is told.
pub(crate) async fn watch(store: SessionStore, conv: ConversationStore) {
    let mut tick = tokio::time::interval(Duration::from_millis(300));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        for id in store.unsent().with_any() {
            let state = store.get(&id);
            match state.filter(|state| state.mode != SessionMode::Stopped) {
                Some(state) => look_at(&store, &conv, &state).await,
                None => {
                    let over = store.get(&id).is_none_or(|state| {
                        time::OffsetDateTime::now_utc() - state.updated_at > IS_OVER
                    });
                    if over && !store.is_managed(&id) {
                        settle(&store, &conv, &id).await;
                    }
                }
            }
        }
    }
}

async fn look_at(store: &SessionStore, conv: &ConversationStore, state: &SessionState) {
    let id = &state.session_id;
    let way = store.unsent().of(id);
    // Before the driver has taken them over, or there is a chat to look in.
    let Some((messages, stale, since, at_prompt)) = way
        .kept(|kept| {
            let now = Instant::now();
            kept.at_prompt =
                (state.mode == SessionMode::Input).then(|| kept.at_prompt.unwrap_or(now));
            let stale = |m: &&Message| kept.is_stale(m);
            let stale: Vec<_> = kept.messages.iter().filter(stale).cloned().collect();
            kept.stint.as_ref()?;
            Some((
                kept.messages.clone(),
                stale,
                kept.since.clone(),
                kept.at_prompt,
            ))
        })
        .flatten()
    else {
        return;
    };
    if !conv.is_driven(id) {
        return;
    }
    let label = label(Some(state));
    if !stale.is_empty() {
        let shown = way.shown(conv);
        tell(conv, &way, (&stale, &shown), |n| never_got(label, n));
        save_chat(conv, id).await;
        way.got_all(&ids(&stale));
    }
    // What did not show of it by now does not before the agent goes on.
    let is_silent = at_prompt.is_some_and(|since| since.elapsed() >= TAKES * 2);
    let typed: Vec<_> = (messages.iter())
        .filter(|message| message.is_typed() && !(is_silent && message.step == Step::Begun))
        .cloned()
        .collect();
    let shown = match typed.is_empty() {
        true => HashMap::new(),
        false => way.shown(conv),
    };
    let at_prompt = at_prompt.is_some_and(|since| since.elapsed() >= TAKES);
    let (done, open): (Vec<&Message>, Vec<&Message>) =
        typed.iter().partition(|m| shown.contains_key(&m.id));
    if !done.is_empty() {
        let done: Vec<&str> = done.iter().map(|m| m.id.as_str()).collect();
        way.shows(&done, &shown);
    }
    let mut doubted = Vec::new();
    for message in open {
        let since = since.get(&message.id);
        let long = since.is_some_and(|since| since.at.elapsed() >= TAKES) && at_prompt;
        // With a prompt that is not known for what it is, typed on by somebody.
        let prompted = message.step == Step::Typed
            && since.is_some_and(|since| state.user_prompts > since.prompts);
        if long && !message.earlier && prompted {
            way.got(&message.id);
        } else if long && message.earlier {
            doubted.push(message.clone());
        }
    }
    if !doubted.is_empty() {
        doubt(conv, &way, label, &doubted).await;
    }
    // Codex's driver hears of each; Claude's CLI at most says what still waits.
    if state.provider.is_claude() && state.transport == Transport::Stream {
        for message in messages.iter().filter(|m| m.step == Step::Handed) {
            let long = (since.get(&message.id)).is_some_and(|since| since.at.elapsed() >= TAKES);
            if long && !is_queued(Some(state), &message.id) {
                way.got(&message.id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(id: &str, text: &str) -> Message {
        Message {
            id: id.into(),
            text: text.into(),
            at: 1_000,
            step: Step::Typed,
            stint: None,
            earlier: false,
        }
    }

    /// What a terminal's transcript has: an id of its own, and the text as the
    /// terminal took it.
    fn heard(text: &str, at: i64) -> ConversationItem {
        ConversationItem::UserMessage {
            text: text.into(),
            uuid: Some(format!("{text}-{at}")),
            receipt_uuid: None,
            message_id: None,
            timestamp: rfc3339_of_ms(at),
        }
    }

    fn found(conv: &ConversationStore, messages: &[Message]) -> Vec<bool> {
        let found = in_chat(conv, "s", messages);
        found.iter().map(Option::is_some).collect()
    }

    fn begins(way: &OnTheWay, text: &str, nth: u64, is_ours: bool) -> Option<String> {
        way.begun(&Prompt {
            text,
            nth,
            is_ours,
            rested_at: None,
        })
    }

    fn is_begun(way: &OnTheWay, id: &str) -> bool {
        way.left()
            .iter()
            .any(|m| m.id == id && m.step == Step::Begun)
    }

    #[test]
    fn each_message_typed_waits_for_a_prompt_of_its_own() {
        let way = Unsent::default().of("s");
        way.begins(true);
        for id in ["1", "2", "3"] {
            way.add(Some(id.into()), id, || None);
        }
        let prompts = |id: &str| way.kept(|kept| kept.since[id].prompts).unwrap();
        way.type_in("1", "1", 4);
        way.type_in("2", "2", 4);
        assert_eq!((prompts("1"), prompts("2")), (4, 5));
        way.got("1");
        way.got("2");
        way.type_in("3", "3", 6);
        assert_eq!(prompts("3"), 6);
    }

    #[test]
    fn a_message_said_twice_and_heard_once_is_missing_once() {
        let conv = ConversationStore::new();
        conv.push("s", vec![heard("go on", 1_500)]);
        let messages = [sent("1", "go on"), sent("2", "go on")];
        assert_eq!(found(&conv, &messages), [true, false]);
    }

    #[test]
    fn messages_that_were_taken_as_one_are_all_there() {
        let conv = ConversationStore::new();
        let all = [
            sent("1", "one"),
            sent("2", "two\tb"),
            sent("3", "ok"),
            sent("4", "three"),
        ];
        conv.push("s", vec![heard("onetwo    b", 1_500)]);
        assert_eq!(found(&conv, &all), [true, true, false, false]);
        // What stands in the middle of something else may be only a part of it.
        conv.push("s", vec![heard("is that ok then", 1_500)]);
        assert_eq!(found(&conv, &all), [true, true, false, false]);
        let marked = "ok<pasted_content id=\"1\">\nthree\n</pasted_content id=\"1\">\n";
        conv.push("s", vec![heard(marked, 1_500)]);
        assert_eq!(found(&conv, &all), [true; 4]);
    }

    #[test]
    fn a_message_is_known_by_its_letters_if_the_agent_changed_the_rest() {
        let known = |sent_all: &[&str], heard_all: &[&str]| {
            let conv = ConversationStore::new();
            let all: Vec<_> = sent_all.iter().map(|text| sent(text, text)).collect();
            conv.push("s", heard_all.iter().map(|t| heard(t, 1_500)).collect());
            found(&conv, &all)
        };
        assert_eq!(known(&["(one)", "two"], &["[one] two"]), [true, true]);
        // Without letters it is known only by all that it says.
        assert_eq!(known(&["\u{1f44d}"], &["ok", "?", ""]), [false]);
        assert_eq!(known(&["\u{1f44d}"], &["\u{1f44d}"]), [true]);
        assert_eq!(known(&["ok", "\u{1f44d}"], &["ok\u{1f44d}"]), [true, true]);
        assert_eq!(known(&["ok", "\u{1f44d}"], &["ok"]), [true, false]);
        // Each needs a place of its own, and first the one that says just that.
        assert_eq!(known(&["yes", "yes?"], &["yes"]), [true, false]);
        assert_eq!(known(&["yes", "yes?"], &["yes?"]), [false, true]);
        assert_eq!(known(&["yes", "yes?"], &["yes?", "yes"]), [true, true]);
        assert_eq!(known(&["yes", "yes?"], &["yesyes?"]), [true, true]);
    }

    #[test]
    fn a_message_is_found_beside_what_somebody_else_wrote() {
        let conv = ConversationStore::new();
        let known = |sent_all: &[&str], text: &str| {
            let id = format!("{sent_all:?}{text}");
            let all: Vec<_> = sent_all.iter().map(|text| sent(text, text)).collect();
            conv.push(&id, vec![heard(text, 1_500)]);
            let found = in_chat(&conv, &id, &all);
            found.iter().map(Option::is_some).collect::<Vec<_>>()
        };
        assert_eq!(known(&["two", "three"], "my draft: two three"), [true; 2]);
        assert_eq!(known(&["(two)", "three"], "[two] and more"), [true, false]);
        assert_eq!(known(&["one", "two"], "one, or this, two"), [true; 2]);
        assert_eq!(known(&["\u{1f44d}"], "see \u{1f44d}"), [true]);
        assert_eq!(known(&["\u{1f44d}"], "\u{1f44d} or not?"), [true]);
        assert_eq!(known(&["\u{1f44d}"], "see?"), [false]);
        // Somebody typed into the middle of it.
        assert_eq!(known(&["mend the gate"], "mend x the gate"), [false]);
        // One that says just that goes first.
        conv.push("s", vec![heard("not ok", 1_500), heard("ok", 1_600)]);
        let one = [sent("1", "ok")];
        assert_eq!(in_chat(&conv, "s", &one), [Some(1_600)]);
    }

    #[test]
    fn a_prompt_with_a_draft_or_an_old_message_in_it_is_begun() {
        let begun = |put_back: &[&str], texts: &[&str], prompt: &str| {
            let way = Unsent::default().of("s");
            way.begins(true);
            for (nth, text) in put_back.iter().chain(texts).enumerate() {
                way.add(Some((*text).into()), text, || None);
                way.type_in(text, text, 0);
                if nth < put_back.len() {
                    begins(&way, text, 1, false);
                }
            }
            let last = begins(&way, prompt, 2, false);
            let all = texts
                .iter()
                .map(|id| is_begun(&way, id))
                .collect::<Vec<_>>();
            (last, all)
        };
        assert_eq!(begun(&[], &["two"], "draft two"), (None, vec![true]));
        assert_eq!(
            begun(&[], &["two", "three"], "two, draft"),
            (None, vec![true, false])
        );
        let both = Some("two".to_owned());
        assert_eq!(begun(&["one"], &["two"], "onetwo"), (both, vec![true]));
        assert_eq!(begun(&[], &["two"], "a two b"), (None, vec![false]));
    }

    #[test]
    fn of_two_equal_messages_the_chat_has_as_many_as_stand_there() {
        let conv = ConversationStore::new();
        let all = [sent("1", "go on"), sent("2", "go on")];
        conv.push("s", vec![heard("go on", 1_500)]);
        for first in [Step::Typed, Step::Begun] {
            let mut all = all.clone();
            all[0].step = first;
            assert_eq!(found(&conv, &all), [true, false]);
        }
        // Also when the first one is done, and the second is told.
        let way = Unsent::default().of("s");
        way.begins(true);
        way.kept(|kept| kept.messages = all.to_vec());
        way.shows(&["1"], &HashMap::from([("1".into(), 1_500)]));
        assert!(way.shown(&conv).is_empty());
        let had = way.shown(&conv);
        tell(&conv, &way, (&way.left(), &had), |_| Some("lost".into()));
        let texts: Vec<_> = (conv.snapshot("s").unwrap().1.iter())
            .filter_map(|item| Some(shown(item)?.text))
            .collect();
        assert_eq!(texts, ["go on", "go on"]);
    }

    #[test]
    fn messages_that_were_taken_as_one_are_done_together_or_not_at_all() {
        let path = crate::testtmp::db_path("unsent");
        let db = Db::open(&path).unwrap();
        let conv = ConversationStore::new();
        conv.push("s", vec![heard("onetwo", 1_500)]);
        let all = [sent("1", "one"), sent("2", "two"), sent("3", "onetwo")];
        db.keep_unsent("s", &all.iter().collect::<Vec<_>>(), &[]);
        let left = || {
            let unsent = Unsent::default();
            unsent.keep_in(&db);
            unsent.of("s")
        };
        let settle = |way: OnTheWay| {
            let shown = way.shown(&conv);
            way.shows(&["1", "2"], &shown);
        };
        // The engine ends right before the second one is dropped.
        let ends = rusqlite::Connection::open(&path).unwrap();
        ends.execute_batch(
            "CREATE TRIGGER ends BEFORE DELETE ON unsent WHEN OLD.id = '2'
             BEGIN SELECT RAISE(ABORT, 'killed'); END",
        )
        .unwrap();
        settle(left());
        assert_eq!(found(&conv, &left().left()), [true, true, false]);
        ends.execute_batch("DROP TRIGGER ends").unwrap();
        settle(left());
        assert_eq!(ids(&left().left()), ["3"]);
        assert_eq!(found(&conv, &left().left()), [false]);
    }

    #[test]
    fn a_prompt_with_more_in_it_than_was_sent_is_not_just_that() {
        let way = Unsent::default().of("s");
        way.begins(true);
        way.add(Some("a".into()), "one", || None);
        way.type_in("a", "one", 0);
        // A draft of somebody's, whose signs must not be taken out with it.
        assert_eq!(begins(&way, "? one", 1, false), None);
        assert!(is_begun(&way, "a"));
        assert_eq!(begins(&way, "one", 2, false).as_deref(), Some("one"));
    }

    #[test]
    fn a_prompt_is_what_was_typed_where_nobody_else_typed() {
        let taken = |texts: &[&str], prompt: &str, is_ours: bool| -> Vec<bool> {
            let way = Unsent::default().of("s");
            way.begins(true);
            for text in texts {
                way.add(Some((*text).into()), text, || None);
                way.type_in(text, text, 0);
            }
            begins(&way, prompt, 1, is_ours);
            texts.iter().map(|id| is_begun(&way, id)).collect()
        };
        assert_eq!(taken(&["'/a/b.png'"], "[Image #3]", true), [true]);
        assert_eq!(taken(&["'/a/b.png'"], "[Image #3]", false), [false]);
        // What Claude tells itself.
        let own = "<task-notification>done</task-notification>";
        assert_eq!(taken(&["go on"], own, true), [false]);
        assert_eq!(taken(&[own], own, true), [true]);
        // All of them, or only the first one.
        assert_eq!(
            taken(&["fiel", "strasse"], "F\u{178}EL STRASSE", true),
            [true; 2]
        );
        assert_eq!(taken(&["fiel", "strasse"], "F\u{178}EL", true), [false; 2]);
    }

    #[test]
    fn a_message_that_was_begun_is_in_the_chat_when_the_agent_went_on() {
        let begun = |id: &str, at| Message {
            at,
            step: Step::Begun,
            ..sent(id, id)
        };
        let all = [begun("1", 1_000), begun("2", 2_000), sent("3", "3")];
        let conv = ConversationStore::new();
        conv.push(
            "s",
            vec![heard("before", 900), heard("what is this", 2_500)],
        );
        // But not one that was only typed.
        assert_eq!(found(&conv, &all), [true, true, false]);
        let output = ConversationItem::CommandOutput {
            output: "/x".into(),
            is_error: false,
            timestamp: rfc3339_of_ms(1_500),
        };
        conv.push("t", vec![output]);
        assert_eq!(in_chat(&conv, "t", &all), [Some(1_500), None, None]);
    }

    /// An agent that only History knows by now began with one and died, and
    /// another never went to it.
    #[tokio::test]
    async fn what_an_agent_did_not_get_is_told_in_order_and_is_no_word_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("state.db")).unwrap();
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        conv.save_chats_in(&dir.path().join("chats.db"), &db);
        store.unsent().keep_in(&db);
        let way = store.unsent().of("s");
        way.begins(true);
        for id in ["a", "b"] {
            let state = || Some(SessionState::new("s".into(), Some("/repo".into())));
            way.add(Some(id.into()), id, state);
        }
        way.type_in("a", "a", 0);
        begins(&way, "a", 1, true);
        let begun = way.left();
        settle(&store, &conv, "s").await;
        assert!(way.left().is_empty());

        assert!(conv.flush_chats(Duration::from_secs(10)));
        let chat = conv.load_chat("s");
        conv.open_chat("s", "claude", None, chat);
        let mut said = Vec::new();
        conv.look_back("s", |item| {
            said.extend(match item {
                ConversationItem::UserMessage { text, .. }
                | ConversationItem::AssistantNotice { text, .. } => Some(text.clone()),
                _ => None,
            });
            true
        });
        said.reverse();
        let notices = [may_not_have_got("Claude", 1), stopped_before("Claude", 1)];
        let [doubt, missed] = notices.map(Option::unwrap);
        assert_eq!(said, ["a", doubt.as_str(), "b", missed.as_str()]);
        // Of one that was begun before these the chat still says nothing.
        let earlier = Message {
            id: "c".into(),
            ..begun[0].clone()
        };
        assert_eq!(in_chat(&conv, "s", &[earlier]), [None]);
    }

    #[test]
    fn a_prompt_of_several_messages_is_that_of_each() {
        let way = Unsent::default().of("s");
        way.begins(true);
        for id in ["a", "b", "c", "d"] {
            way.add(Some(id.into()), id, || None);
            way.type_in(id, id, 4);
        }
        let since = |id: &str| way.kept(|kept| kept.since[id].prompts).unwrap();
        let begun = |id: &str| (is_begun(&way, id), since(id));
        assert_eq!(begins(&way, "what b is", 5, false), None);
        assert_eq!(begins(&way, "bc", 6, false).as_deref(), Some("c"));
        let all = ["a", "b", "c", "d"].map(begun);
        // The first may have been in the prompt that was not known.
        assert_eq!(all, [(false, 4), (true, 5), (true, 5), (false, 6)]);
        // Put back, and sent once more.
        assert_eq!(begins(&way, "bc", 7, false).as_deref(), Some("c"));
    }

    #[test]
    fn a_message_is_found_as_the_terminal_took_it_but_not_from_before() {
        let conv = ConversationStore::new();
        let with_instructions = heard("Be brief.\n\ndo it", 1_500);
        conv.push("s", vec![heard("again", 500), with_instructions]);
        conv.push("s", vec![heard("a    b\nc", 1_500)]);
        let messages = [
            sent("1", "a\tb\r\nc"),
            sent("2", "do it"),
            sent("3", "again"),
        ];
        assert_eq!(found(&conv, &messages), [true, true, false]);
    }
}
