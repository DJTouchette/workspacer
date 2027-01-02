//! Messages for Claude and Codex that were taken from the user, on their way to
//! the agent: written down before the API answers, and kept until the agent is
//! known to have them. An engine that is stopped, updated or killed in between
//! leaves them to the next one, which sends what was never sent to an agent
//! that still runs, and else shows in the chat what it did not get.
//!
//! (The other providers' drivers keep theirs in the agent's own record.)

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::conversation::{ConversationItem, ConversationStore};
use super::pasted::plain;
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
}

impl Step {
    pub(crate) fn from_number(number: i64) -> Self {
        match number {
            0 => Self::Waiting,
            1 => Self::Handed,
            _ => Self::Typed,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Message {
    pub(crate) id: String,
    pub(crate) text: String,
    /// When the user sent it (epoch ms).
    pub(crate) at: i64,
    pub(crate) step: Step,
    /// The engine's time with the agent that it waits in (see
    /// [`crate::agent_shim::AgentProcess::stint`]); none before the agent runs.
    pub(crate) stint: Option<String>,
    /// An engine before this one took it.
    pub(crate) earlier: bool,
}

#[derive(Debug, Clone, Copy)]
struct Since {
    at: Instant,
    /// How many prompts the agent had had by then.
    prompts: u64,
    /// The agent began with it, as its hook told.
    is_begun: bool,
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
            is_begun: false,
        }
    }
}

impl Kept {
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
        if let Some(db) = self.all.0.db.get() {
            db.keep_unsent(&self.session_id, message);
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
    pub(super) fn add(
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
    pub(super) fn never_goes(&self, id: &str) {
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

    /// The agent began with `prompt`, the last of `prompts` so far. That it has
    /// what is in it shows in the chat; until then it may still go without a
    /// trace. Returns the last message in it, if it is all of them.
    pub(super) fn begun(&self, prompt: &str, prompts: u64) -> Option<String> {
        self.kept(|kept| {
            let all = kept.messages.iter().filter(|m| m.step == Step::Typed);
            let (again, new): (Vec<&Message>, Vec<&Message>) =
                all.partition(|m| kept.since.get(&m.id).is_some_and(|since| since.is_begun));
            let prompt = plain(prompt);
            // One that the agent put back may be sent once more.
            let run = (run_of(&new, &prompt).map(|run| &new[run]))
                .or_else(|| Some(&again[run_of(&again, &prompt)?]))?;
            let is_in = |m: &&&Message| run.iter().any(|in_it| in_it.id == m.id);
            for m in run {
                let since = Since {
                    is_begun: true,
                    ..Since::now(prompts.saturating_sub(1))
                };
                kept.since.insert(m.id.clone(), since);
            }
            // Each of the others waits for a prompt of its own, behind this one.
            for (n, m) in new.iter().filter(|m| !is_in(m)).enumerate() {
                if let Some(since) = kept.since.get_mut(&m.id) {
                    since.prompts = prompts + n as u64;
                }
            }
            Some(run.last()?.text.clone())
        })
        .flatten()
    }

    /// [`Self::type_in`] for a driver that only has the text.
    pub(crate) fn type_in_text(&self, text: &str, prompts: u64) {
        let id = self.kept(|kept| {
            let mut waiting = kept.messages.iter().filter(|m| m.step == Step::Waiting);
            Some(waiting.find(|m| m.text == text)?.id.clone())
        });
        if let Some(id) = id.flatten() {
            self.type_in(&id, text, prompts);
        }
    }

    /// The agent has it, or the user knows that it does not.
    pub(crate) fn got(&self, id: &str) {
        let removed = self.kept(|kept| {
            kept.since.remove(id);
            let before = kept.messages.len();
            kept.messages.retain(|message| message.id != id);
            kept.messages.len() < before
        });
        if let (Some(true), Some(db)) = (removed, self.all.0.db.get()) {
            db.drop_unsent(&self.session_id, id);
        }
    }

    /// Whether the chat has this message of an earlier engine's.
    pub(crate) fn is_shown(&self, conv: &ConversationStore, id: &str) -> bool {
        let is_it = |message: &&Message| message.id == id && message.earlier;
        let message = self.kept(|kept| kept.messages.iter().find(is_it).cloned());
        let message = message.flatten();
        message.is_some_and(|message| in_chat(conv, &self.session_id, &[message])[0])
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

fn shown(item: &ConversationItem) -> Option<Shown> {
    let ms = |at: &Option<String>| {
        let format = &time::format_description::well_known::Rfc3339;
        let at = time::OffsetDateTime::parse(at.as_deref()?, format).ok()?;
        i64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
    };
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

/// Which of `messages`, in the order they were typed, are together `prompt` (see
/// [`plain`]): Claude takes those that waited for a turn to end as one. Never
/// one that is only a part of it.
fn run_of(messages: &[&Message], prompt: &str) -> Option<Range<usize>> {
    let texts: Vec<String> = messages.iter().map(|m| plain(&m.text)).collect();
    (0..texts.len()).find_map(|first| {
        let mut left = prompt;
        for (at, text) in texts.iter().enumerate().skip(first) {
            left = left.strip_prefix(text.as_str())?;
            if left.is_empty() {
                return Some(first..at + 1);
            }
        }
        None
    })
}

/// Which of `messages` the chat has, each of its items for one of them, or for
/// several that the agent took as one.
fn in_chat(conv: &ConversationStore, session_id: &str, messages: &[Message]) -> Vec<bool> {
    let mut items: Vec<Shown> = (conv.snapshot(session_id))
        .map(|(_, items)| items.iter().filter_map(shown).collect())
        .unwrap_or_default();
    let mut found = HashSet::new();
    // By its id where the chat knows that, and else by what it says.
    items.retain(|item| {
        let ours = messages.iter().find(|m| Some(&m.id) == item.id.as_ref());
        found.extend(ours.map(|m| m.id.as_str()));
        ours.is_none()
    });
    let open = |found: &HashSet<&str>, item: &Shown| -> Vec<&Message> {
        let since = |m: &&Message| item.at.is_some_and(|at| at >= m.at);
        let open = messages.iter().filter(|m| !found.contains(m.id.as_str()));
        open.filter(since).collect()
    };
    items.retain(|item| {
        let open = open(&found, item);
        let Some(run) = run_of(&open, &plain(&item.text)) else {
            return true;
        };
        found.extend(open[run].iter().map(|m| m.id.as_str()));
        false
    });
    // The first one may have the session's instructions before it.
    for item in items {
        let is_end = |m: &&&Message| {
            item.text
                .trim()
                .ends_with(&format!("\n\n{}", m.text.trim()))
        };
        if let Some(message) = open(&found, &item).iter().find(is_end) {
            found.insert(message.id.as_str());
        }
    }
    let found = messages.iter().map(|m| found.contains(m.id.as_str()));
    found.collect()
}

/// Show the user `messages` that the agent does not have: those the chat lacks,
/// and after them `notice`. They are on no record after that.
fn tell(
    conv: &ConversationStore,
    way: &OnTheWay,
    messages: &[Message],
    notice: impl FnOnce(usize) -> Option<String>,
) {
    let Some(notice) = notice(messages.len()) else {
        return;
    };
    let id = &way.session_id;
    let found = in_chat(conv, id, messages);
    let lacking = messages.iter().zip(found).filter(|(_, found)| !found);
    let lacking = lacking.map(|(message, _)| ConversationItem::UserMessage {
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

/// Tell about `messages` for an agent that runs on, which may have them.
pub(crate) async fn doubt(
    conv: &ConversationStore,
    way: &OnTheWay,
    label: &str,
    messages: &[Message],
) {
    tell(conv, way, messages, |n| may_not_have_got(label, n));
    save_chat(conv, &way.session_id).await;
    messages.iter().for_each(|message| way.got(&message.id));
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
    let state = store.get(session_id);
    let opened = !conv.is_driven(session_id);
    if messages.is_empty() || opened && !conv.saves_chats() {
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
    } else if messages.iter().any(|message| message.step == Step::Typed) {
        conv.until_read(session_id, LAST_ROWS).await;
    }

    let found = in_chat(conv, session_id, &messages);
    let recorded = on_record(&state, &messages).await;
    let is_claude = state.as_ref().is_some_and(|s| s.provider.is_claude());
    let is_begun = |id: &str| receipt(state.as_ref(), id).is_some_and(|r| r.state != "queued");
    let (mut missed, mut doubted) = (Vec::new(), Vec::new());
    // A command is on no record, but what it was given behind one is.
    let last = messages.iter().rposition(|m| recorded.contains(&m.id));
    for (ix, (message, found)) in messages.iter().zip(found).enumerate() {
        let list = match message.step {
            Step::Waiting => &mut missed,
            Step::Handed if recorded.contains(&message.id) => continue,
            Step::Handed if message.text.starts_with('/') && Some(ix) < last => continue,
            Step::Handed if is_queued(state.as_ref(), &message.id) => &mut missed,
            Step::Handed if is_begun(&message.id) => continue,
            // Codex tells when it reads a message.
            Step::Handed if !message.earlier && !is_claude => &mut missed,
            Step::Typed if found => continue,
            Step::Handed | Step::Typed => &mut doubted,
        };
        list.push(message.clone());
    }
    let label = label(state.as_ref());
    store.with_generation(session_id, generation, || {
        tell(conv, &way, &missed, |n| stopped_before(label, n));
        tell(conv, &way, &doubted, |n| may_not_have_got(label, n));
    });
    save_chat(conv, session_id).await;
    messages.iter().for_each(|message| way.got(&message.id));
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
        tell(conv, &way, &stale, |n| never_got(label, n));
        save_chat(conv, id).await;
        stale.iter().for_each(|message| way.got(&message.id));
    }
    // What did not show of it by now does not before the agent goes on.
    let is_silent = at_prompt.is_some_and(|since| since.elapsed() >= TAKES * 2);
    let is_begun = |m: &Message| since.get(&m.id).is_some_and(|since| since.is_begun);
    let typed: Vec<_> = (messages.iter())
        .filter(|message| message.step == Step::Typed && !(is_silent && is_begun(message)))
        .cloned()
        .collect();
    let found = match typed.is_empty() {
        true => Vec::new(),
        false => in_chat(conv, id, &typed),
    };
    let at_prompt = at_prompt.is_some_and(|since| since.elapsed() >= TAKES);
    let mut doubted = Vec::new();
    for (message, found) in typed.iter().zip(found) {
        let since = since.get(&message.id);
        let long = since.is_some_and(|since| since.at.elapsed() >= TAKES) && at_prompt;
        // With a prompt that is not known for what it is, typed on by somebody.
        let prompted = since.is_some_and(|s| !s.is_begun && state.user_prompts > s.prompts);
        if found || long && !message.earlier && prompted {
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
        assert_eq!(in_chat(&conv, "s", &messages), [true, false]);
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
        assert_eq!(in_chat(&conv, "s", &all), [true, true, false, false]);
        // No part of what was said is a message that was not.
        conv.push(
            "s",
            vec![heard("ok then", 1_500), heard("is that ok", 1_500)],
        );
        conv.push("s", vec![heard("twoone", 1_500), heard("onethree", 1_500)]);
        assert_eq!(in_chat(&conv, "s", &all), [true, true, false, false]);
        let marked = "ok<pasted_content id=\"1\">\nthree\n</pasted_content id=\"1\">\n";
        conv.push("s", vec![heard(marked, 1_500)]);
        assert_eq!(in_chat(&conv, "s", &all), [true; 4]);
    }

    #[test]
    fn a_prompt_of_several_messages_is_that_of_each() {
        let way = Unsent::default().of("s");
        way.begins(true);
        for id in ["a", "b", "c", "d"] {
            way.add(Some(id.into()), id, || None);
            way.type_in(id, id, 4);
        }
        let since = |id: &str| way.kept(|kept| kept.since[id]).unwrap();
        let begun = |id: &str| (since(id).is_begun, since(id).prompts);
        assert_eq!(way.begun("what is b", 5), None);
        assert_eq!(way.begun("bc", 6).as_deref(), Some("c"));
        let all = ["a", "b", "c", "d"].map(begun);
        assert_eq!(all, [(false, 6), (true, 5), (true, 5), (false, 7)]);
        // Put back, and sent once more.
        assert_eq!(way.begun("bc", 7).as_deref(), Some("c"));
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
        assert_eq!(in_chat(&conv, "s", &messages), [true, true, false]);
    }
}
