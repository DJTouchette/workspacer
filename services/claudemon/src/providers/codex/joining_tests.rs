//! Engines that come and go while a Codex works, threads that go back, are
//! forked and go on outside of Workspacer: whatever an engine misses and
//! whenever, the chat is in the end what an import of the rollout is.
//!
//! [`script`] makes up what a Codex does, in the form of real ones. [`Session`]
//! has a driver that does with a chat what `run_session` does, and [`Page`] and
//! [`Poll`] read along.

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};

use super::messages::Messages;
use super::rpc::policy_for;
use super::tui::handle_message;
use super::turns::{HistoryControls, Prompt, TurnInput};
use super::ServerRequests;
use crate::providers::codex_rollout::{rollout_for_thread, HomeInUse};
use crate::providers::{apply_updates, say, UsageAcc};
use crate::session::conversation::tests::{cannot_be_read, is_away};
use crate::session::conversation::{
    coalesce, index_all_for_good, search_differs, turn_end, CodexFile, ConversationDelta,
    ConversationItem, FileReader, History, Settled, Step, MISSING,
};
use crate::session::state::SessionMode;
use crate::session::{ConversationStore, SessionStore};
use crate::store::Db;

mod script;

use script::{
    begins_fork, Does, Extra, Happens, Ids, Kind, Life, Plan, Random, Script, Shown, Version, Want,
};

const LONG: Duration = Duration::from_secs(60);
/// So many frames at most are on their way to a driver.
const LAG: usize = 3;
const WORKERS: u64 = 8;

/// How an engine comes to run an agent.
enum Comes<'a> {
    /// It starts one, on this rollout if there is one. `fails`: that cannot be
    /// read.
    Starts {
        rollout: Option<&'a Path>,
        fails: bool,
    },
    /// It starts one on a fork.
    Forks,
    /// The agent runs already.
    Joins(&'a Path),
}

/// An engine and its driver.
struct Engine {
    conv: ConversationStore,
    /// The driver's own.
    handle: ConversationStore,
    key: String,
    thread: String,
    store: SessionStore,
    out: mpsc::UnboundedSender<Value>,
    messages: Messages,
    history: HistoryControls,
    input: TurnInput,
    requests: ServerRequests,
    mode: SessionMode,
    acc: UsageAcc,
    headless: bool,
    /// What may go, as it was taken back.
    gone: HashSet<String>,
    /// What went all the same.
    lost: Vec<String>,
    /// The chat says that it lacks what could not be read as this started.
    says_it_lacks: bool,
}

fn reader() -> Box<dyn FileReader> {
    Box::new(CodexFile::new(false))
}

fn chats_in(path: &Path, state: &Db, holds: Option<usize>) -> ConversationStore {
    let conv = holds.map_or_else(ConversationStore::new, ConversationStore::that_holds);
    conv.save_chats_in(path, state);
    conv
}

/// What an item is told from others by.
fn mark(item: &Shown) -> &str {
    match item.0 {
        "text" | "user" => &item.1,
        "compaction" => item.0,
        _ => &item.2,
    }
}

fn is_gone(item: &Shown, gone: &HashSet<String>) -> bool {
    gone.contains(mark(item)) || gone.iter().any(|gone| item.2.contains(gone))
}

/// What `after` lacks of `before`, and is not `gone`.
fn lost(before: &[Shown], after: &[Shown], gone: &HashSet<String>) -> Vec<String> {
    let plain = |text: &str| text.split_whitespace().collect::<String>();
    let has = |item: &Shown| {
        after.iter().any(|other| {
            // An old rollout has no ids for what is said.
            let is_it = mark(other) == mark(item) || item.0 == "text" && other.2 == item.2;
            other.0 == item.0 && is_it && plain(&other.2).contains(&plain(&item.2))
        })
    };
    let lost = before.iter();
    let lost = lost.filter(|item| item.0 != "notice" && !is_gone(item, gone) && !has(item));
    lost.map(|item| format!("{item:?}")).collect()
}

impl Engine {
    fn start(
        conv: ConversationStore,
        (key, thread, life): (&str, &str, &str),
        comes: &Comes<'_>,
        headless: bool,
        gone: &HashSet<String>,
    ) -> Self {
        let before = shown(&conv, key);
        // Whether its file was found, if it can be read. For one that is not
        // there the thread's newest is taken.
        let import = |rollout: &Path| {
            let found = rollout_for_thread(thread).filter(|_| !rollout.exists());
            let rollout = found.as_deref().unwrap_or(rollout);
            if std::fs::symlink_metadata(rollout).is_err() {
                return Ok(false);
            }
            let history = History {
                goes_on: true,
                hold: true,
                ..History::default()
            };
            conv.import_chat(key, "codex", rollout, reader, &history)
                .map(|_| true)
        };
        let (mut missed_from, mut says_it_lacks) = (None, false);
        match comes {
            // As `bring_up_to_go_on` does.
            Comes::Starts { rollout, fails } => {
                let found = match rollout {
                    _ if *fails => Err(()),
                    Some(rollout) => import(rollout).map_err(|_| ()),
                    None => Ok(true),
                };
                says_it_lacks = found.is_err();
                if found != Ok(true) {
                    conv.open_chat(key, "codex", None, conv.load_chat(key));
                    if says_it_lacks {
                        say(&conv, key, format!("{MISSING}it is broken"));
                    }
                    conv.lacks_some(key);
                    conv.forget(key);
                }
            }
            Comes::Forks => {}
            // As `open_picked_up` does.
            Comes::Joins(rollout) => {
                let chat = conv.load_chat(key);
                if !chat.as_ref().is_some_and(|chat| chat.heard(life)) {
                    let _ = import(rollout);
                    missed_from = Some(chat.map_or(0, |chat| chat.last_seq()));
                }
            }
        }
        conv.open_chat(key, "codex", Some("/w"), conv.load_chat(key));
        if let Some(from) = missed_from {
            conv.life_goes_on(key, from);
        }
        let handle = conv.from_source(key, life);
        handle.caught_up();
        let store = SessionStore::new();
        store.register_managed(key, "/w", "codex");
        let mut it = Self {
            conv,
            handle,
            key: key.to_owned(),
            thread: thread.to_owned(),
            store,
            out: mpsc::unbounded_channel().0,
            messages: Messages::default(),
            history: HistoryControls::default(),
            input: TurnInput::default(),
            requests: ServerRequests::default(),
            mode: SessionMode::Input,
            acc: UsageAcc::new(),
            headless,
            gone: gone.clone(),
            lost: Vec::new(),
            says_it_lacks,
        };
        it.check(&before, "as it started");
        if matches!(comes, Comes::Joins(_) | Comes::Forks) || it.handle.is_unsettled(key) {
            it.input.settling.missed();
        }
        if let Comes::Joins(rollout) = comes {
            it.settles(rollout);
        }
        it
    }

    fn check(&mut self, before: &[Shown], when: &str) {
        let lost = lost(before, &shown(&self.conv, &self.key), &self.gone);
        self.lost
            .extend(lost.into_iter().map(|lost| format!("{lost} {when}")));
    }

    fn settles(&mut self, rollout: &Path) -> Option<Settled> {
        let before = shown(&self.conv, &self.key);
        let found = rollout_for_thread(&self.thread).filter(|_| !rollout.exists());
        let rollout = found.as_deref().unwrap_or(rollout);
        let reader = self.input.settling.reader();
        let settled = self.handle.catch_up(&self.key, rollout, &reader);
        // Else its own file cannot be read.
        let settled = settled.ok().map(|settled| settled.unwrap());
        if let Some(settled) = &settled {
            self.input.settling.settled(settled);
        }
        self.check(&before, "as it was settled");
        settled
    }

    fn sends(&mut self, prompt: &Prompt) {
        self.history.expect(prompt.clone());
        self.handle.push(&self.key, vec![prompt.echo()]);
    }

    /// What `run_session` does with `value`, as far as the chat is concerned.
    fn hears(&mut self, value: &Value, rollout: &Path) {
        let key = self.key.clone();
        let (method, params) = (value["method"].as_str().unwrap(), &value["params"]);
        let turn = params["turn"]["id"].as_str();
        let turn = turn.filter(|_| method == "turn/completed");
        let mut heard_all = false;
        if let Some(turn) = turn {
            let is_due = self.input.settling.is_due(&self.handle, &key);
            let settled = is_due.then(|| self.settles(rollout));
            let settled = settled.as_ref().map(Option::as_ref);
            heard_all = self.input.settling.turn_over(turn, settled);
        }
        let conv = &self.handle;
        let torn = self.messages.is_torn(conv, &key, method, params);
        let theirs = self.history.observe(method, params);
        let typed = theirs.filter(|sent| !self.headless && !conv.has_message(&key, &sent.uuid));
        let settling = &mut self.input.settling;
        let typed = typed.filter(|sent| !settling.has_message(conv, &key, params, &sent.text));
        conv.begin(Step::Said);
        if let Some(sent) = typed {
            conv.push(&key, vec![sent.echo()]);
        }
        let silent = torn.then(|| conv.silent(&key));
        handle_message(
            value,
            &self.store,
            silent.as_ref().unwrap_or(conv),
            &key,
            &self.out,
            &mut Some(self.thread.clone()),
            &mut true,
            &mut Vec::new(),
            &mut 2,
            &mut self.mode,
            &mut self.acc,
            &policy_for(self.headless, false),
            &mut self.requests,
            &mut self.input,
            &mut None,
            self.headless,
        );
        if method == "item/completed" {
            let rest = self.messages.rest(conv, &key, params);
            if !rest.is_empty() {
                apply_updates(&self.store, conv, &key, rest, &mut self.mode, &mut self.acc);
            }
        }
        if let Some(turn) = turn.filter(|_| heard_all && self.history.expected.is_empty()) {
            conv.heard(&turn_end(turn));
        }
        conv.end();
        if method == "thread/reverted" {
            self.settles(rollout);
        }
    }
}

/// A page that stays open, and follows what the engines tell it.
#[derive(Default)]
struct Page {
    told: Option<broadcast::Receiver<ConversationDelta>>,
    items: Vec<ConversationItem>,
    at: (u64, u64),
}

impl Page {
    /// The next engine is there, whose first `delta` it may have missed.
    fn connects(&mut self, conv: &ConversationStore, key: &str) {
        self.told = Some(conv.subscribe());
        self.reads(conv, key);
    }

    fn reads(&mut self, conv: &ConversationStore, key: &str) {
        let read = conv.snapshot_window(key, None, None, None);
        (self.at, self.items) = read.map_or_else(Default::default, |read| {
            ((read.epoch.unwrap_or(0), read.seq), read.items)
        });
    }

    fn hears(&mut self, conv: &ConversationStore, key: &str) {
        let Some(told) = &mut self.told else { return };
        let mut missed = false;
        while let Ok(delta) = told.try_recv() {
            if delta.session_id != key {
                continue;
            }
            let before = (delta.epoch, delta.seq - delta.items.len() as u64);
            if delta.reset {
                self.items.clear();
            } else if before != self.at {
                // What is still to come is in the read, too.
                missed = delta.seq > self.at.1 || delta.epoch != self.at.0;
                continue;
            }
            for item in delta.items {
                let last = self.items.last_mut();
                if delta.reset || !last.is_some_and(|last| coalesce(last, &item)) {
                    self.items.push(item);
                }
            }
            (self.at, missed) = ((delta.epoch, delta.seq), false);
        }
        if missed {
            self.reads(conv, key);
        }
    }
}

/// Somebody who asks now and then what came after the number they were given
/// last, whatever engine that was from.
#[derive(Clone, Default)]
struct Poll {
    since: u64,
    told: HashSet<Shown>,
}

impl Poll {
    fn asks(&mut self, conv: &ConversationStore, key: &str) {
        if let Some(read) = conv.snapshot_window(key, Some(self.since), None, None) {
            self.since = read.seq;
            self.told.extend(read.items.into_iter().map(as_shown));
        }
    }

    /// More of an answer may have been told than an engine wrote, and a message
    /// may get the name that Codex has for it.
    fn was_told(&self, item: &Shown) -> bool {
        let is_it = |told: &&Shown| match item.0 {
            "user" => (told.0, &told.2) == (item.0, &item.2),
            _ => (told.0, &told.1) == (item.0, &item.1) && told.2.starts_with(&item.2),
        };
        self.told.iter().any(|told| is_it(&told))
    }
}

fn shown(conv: &ConversationStore, key: &str) -> Vec<Shown> {
    let chat = conv.whole_chat(key).unwrap();
    let items = chat.map(|chat| chat.items).unwrap_or_default().into_iter();
    items.map(as_shown).collect()
}

fn as_shown(item: ConversationItem) -> Shown {
    match item {
        ConversationItem::UserMessage { text, uuid, .. } => {
            ("user", uuid.unwrap_or_default(), text)
        }
        ConversationItem::AssistantText {
            text, message_id, ..
        } => ("text", message_id.unwrap_or_default(), text),
        ConversationItem::AssistantNotice { text, .. } => ("notice", String::new(), text),
        ConversationItem::Compaction { .. } => ("compaction", String::new(), String::new()),
        ConversationItem::ToolUse { id, input, .. } => {
            let of = input.get("command").or(input.get("path"));
            let of = of.map_or(input.to_string(), |of| of.as_str().unwrap().into());
            ("call", id, of)
        }
        ConversationItem::ToolResult {
            tool_use_id,
            content,
            ..
        } => ("result", tool_use_id, content),
        other => panic!("{other:?}"),
    }
}

/// A turn that the conversation has, and where it begins.
#[derive(Clone)]
struct Begun {
    turn: usize,
    id: String,
    file: String,
    at: u64,
}

/// The rollouts of a thread.
struct Rollouts {
    dir: PathBuf,
    thread: String,
    /// The name of the present one, and how many there were.
    now: String,
    files: usize,
    path: PathBuf,
    turns: Vec<Begun>,
    /// Rows that are not in the file yet, with their turns.
    late: VecDeque<(Value, usize)>,
    /// One of the files is not as it was, and what it had.
    spoiled: Option<(PathBuf, Vec<u8>)>,
}

/// The time of a row, as Codex writes it.
fn now() -> String {
    let format = time::macros::format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
    );
    time::OffsetDateTime::now_utc().format(format).unwrap()
}

impl Rollouts {
    /// Those of `thread`, in the folder `dir`, which builds on `base`.
    fn new(dir: &Path, thread: &str, turns: Vec<Begun>, base: Value) -> Self {
        let mut it = Self {
            dir: dir.to_owned(),
            thread: thread.to_owned(),
            now: String::new(),
            files: 0,
            path: PathBuf::new(),
            turns,
            late: VecDeque::new(),
            spoiled: None,
        };
        it.begins(base);
        it
    }

    fn begins(&mut self, base: Value) {
        self.now = match self.files {
            0 => self.thread.clone(),
            nth => format!("{}x{nth}", self.thread),
        };
        let of = match self.files {
            0 => String::new(),
            _ => format!("_{}", self.now),
        };
        let name = format!(
            "rollout-2026-12-31T10-00-{:02}-{}{of}.jsonl",
            self.files, self.thread
        );
        self.path = self.dir.join(name);
        let meta = json!({ "id": self.thread, "nth": self.files, "history_base": base });
        let meta = json!({ "timestamp": now(), "type": "session_meta", "payload": meta });
        std::fs::write(&self.path, format!("{meta}\n")).unwrap();
        self.files += 1;
    }

    fn len(&self) -> u64 {
        std::fs::metadata(&self.path).unwrap().len()
    }

    fn adds(&mut self, rows: Vec<Value>, turn: usize) {
        let rows = rows.into_iter().map(|mut row| {
            row["timestamp"] = json!(now());
            (row, turn)
        });
        self.late.extend(rows);
    }

    /// Write all but the last rows.
    fn write(&mut self, but: usize) {
        let now = self.late.len().saturating_sub(but);
        let mut end = self.len();
        let mut text = String::new();
        for (row, turn) in self.late.drain(..now) {
            if row["payload"]["type"] == "task_started" {
                self.turns.push(Begun {
                    turn,
                    id: row["payload"]["turn_id"].as_str().unwrap().to_owned(),
                    file: self.now.clone(),
                    at: end,
                });
            }
            let line = format!("{row}\n");
            end += line.len() as u64;
            text += &line;
        }
        let file = std::fs::File::options().append(true).open(&self.path);
        file.unwrap().write_all(text.as_bytes()).unwrap();
    }

    /// A file is away for a while, or cut, or cannot be read: any of those the
    /// thread has, and `with_own` also the one it is in.
    fn spoils(&mut self, random: &mut Random, with_own: bool) {
        self.is_mended();
        let files = std::fs::read_dir(&self.dir).unwrap();
        let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        files.retain(|file| with_own || *file != self.path);
        files.sort();
        if files.is_empty() {
            return;
        }
        let path = files.swap_remove(random.below(files.len()));
        let had = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        match random.below(5) {
            0 => {}
            // As long as it was.
            4 => {
                let mut zeros = had.clone();
                zeros[random.below(had.len())..].fill(0);
                std::fs::write(&path, zeros).unwrap();
            }
            1 => cannot_be_read(&path),
            nth => {
                let to = random.below(had.len());
                let line = had[..to].iter().rposition(|byte| *byte == b'\n');
                // Nobody can tell that from an agent that got no further.
                let behind_line = nth == 2 && path != self.path;
                let line = line.filter(|_| behind_line).map(|at| at + 1);
                std::fs::write(&path, &had[..line.unwrap_or(to)]).unwrap();
            }
        }
        self.spoiled = Some((path, had));
    }

    fn is_mended(&mut self) {
        if let Some((path, had)) = self.spoiled.take() {
            is_away(&path);
            std::fs::write(&path, had).unwrap();
            // The clock of a file system may be a coarse one.
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(SystemTime::now() + LONG).unwrap();
        }
    }

    fn goes_back(&mut self, turn: usize, turns: usize, version: Version) {
        self.write(0);
        let base = self.before(turn);
        if version < Version::Items {
            let back = json!({ "type": "thread_rolled_back", "num_turns": turns });
            self.adds(vec![json!({ "type": "event_msg", "payload": back })], turn);
            return self.write(0);
        }
        self.begins(base);
        self.adds(begins_fork(None), turn);
        self.write(0);
    }

    /// An older Codex writes what a fork continues again, as it makes it.
    fn copied(&self, thread: &str, before: Option<usize>) -> Self {
        let mut fork = Self::new(&self.dir, thread, Vec::new(), Value::Null);
        let begun = self.turns.iter().find(|begun| Some(begun.turn) >= before);
        let until = before.and(begun).map_or(self.len(), |begun| begun.at);
        let text = std::fs::read_to_string(&self.path).unwrap();
        for line in text[..until as usize].lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            let begun = self
                .turns
                .iter()
                .find(|begun| row["payload"]["turn_id"] == *begun.id);
            fork.adds(vec![row.clone()], begun.map_or(0, |begun| begun.turn));
        }
        fork.write(0);
        // Some of it is of turns that are gone.
        fork.turns.retain(|begun| begun.turn > 0);
        fork
    }

    /// What a file builds on that has all before `turn`, and no more turns than
    /// those.
    fn before(&mut self, turn: usize) -> Value {
        let first = self.turns.iter().position(|begun| begun.turn >= turn);
        let begun = first.map(|first| self.turns.split_off(first).remove(0));
        begun.filter(|_| !self.turns.is_empty()).map_or(
            Value::Null,
            |begun| json!({ "thread_id": begun.file, "end_byte_offset": begun.at }),
        )
    }
}

/// What all sessions of one test have in common.
struct World<'a> {
    dir: &'a Path,
    chats: PathBuf,
    state: &'a Db,
    kind: Kind,
}

/// A chat, its Codex, and the engines it has.
struct Session<'a> {
    world: &'a World<'a>,
    key: String,
    lives: VecDeque<Life>,
    want: Vec<Want>,
    extras: Vec<Extra>,
    rollouts: Rollouts,
    engine: Option<Engine>,
    /// Nobody runs the session in this engine.
    idle: Option<ConversationStore>,
    random: Random,
    /// When the page and the poll read, which changes nothing of the rest.
    reading: Random,
    /// What happens to the files.
    spoils: Random,
    /// When somebody searches.
    searches: Random,
    /// What a driver is told next.
    told: VecDeque<Value>,
    /// The turns that an engine was not there for all of.
    missed: HashSet<usize>,
    /// How many agents it had.
    agents: usize,
    /// The rollout could not be read as one started.
    failed: bool,
    /// The one that runs was driven by an engine.
    started: bool,
    gone: HashSet<String>,
    lost: Vec<String>,
    /// How the chat was as an answer that was being written was not its last.
    passed: Option<Vec<Shown>>,
    page: Page,
    poll: Poll,
    /// What the page had as it was not what the chat has.
    page_lacks: Option<(Vec<Shown>, Vec<Shown>)>,
    /// What a search did not find, or found where it is not.
    unfound: Option<String>,
    forks: Vec<Session<'a>>,
}

impl<'a> Session<'a> {
    fn new(world: &'a World<'a>, key: String, plan: Plan, rollouts: Rollouts) -> Self {
        Self {
            world,
            random: Random::new(world.kind.seed + 1_000_000 * (1 + key.len() as u64)),
            reading: Random::new(world.kind.seed),
            spoils: Random::new(world.kind.seed + 1_000_000 * (100 + key.len() as u64)),
            searches: Random::new(world.kind.seed + 1_000_000 * (200 + key.len() as u64)),
            key,
            lives: plan.lives.into(),
            want: plan.want,
            extras: plan.extras,
            rollouts,
            engine: None,
            idle: None,
            told: VecDeque::new(),
            missed: HashSet::new(),
            agents: 0,
            failed: false,
            started: false,
            gone: HashSet::new(),
            lost: Vec::new(),
            passed: None,
            page: Page::default(),
            poll: Poll::default(),
            page_lacks: None,
            unfound: None,
            forks: Vec::new(),
        }
    }

    /// `missed`: the turn it does not hear all of.
    fn starts(&mut self, missed: Option<usize>) {
        let joins = std::mem::replace(&mut self.started, true);
        let path = self.rollouts.path.clone();
        let comes = if joins {
            self.missed.extend(missed);
            Comes::Joins(&path)
        } else if self.agents == 1 && self.key != "s" {
            Comes::Forks
        } else {
            let fails = self.agents > 1 && self.random.percent(10);
            self.failed |= fails;
            // A new one has nothing to read.
            let rollout = (self.agents > 1).then_some(path.as_path());
            Comes::Starts { rollout, fails }
        };
        let world = self.world;
        let chats = || chats_in(&world.chats, world.state, world.kind.holds);
        let conv = self.idle.take().unwrap_or_else(chats);
        if joins || self.agents > 1 {
            // History has it, whatever was written of its chat.
            conv.was_here(&self.key);
        }
        // A chat that has nothing yet keeps nothing of what was not there.
        let with_own = !shown(&conv, &self.key).is_empty();
        if self.world.kind.spoils && self.spoils.percent(60) {
            self.rollouts.spoils(&mut self.spoils, with_own);
        }
        let life = format!("shim-{}-{}", self.key, self.agents);
        let agent = (self.key.as_str(), self.rollouts.thread.as_str(), &*life);
        let headless = world.kind.headless;
        let engine = Engine::start(conv, agent, &comes, headless, &self.gone);
        self.failed |= engine.says_it_lacks;
        self.page.connects(&engine.conv, &self.key);
        self.engine = Some(engine);
        // An agent goes on with a file of its own that is whole.
        let spoiled = self.rollouts.spoiled.as_ref();
        if spoiled.is_some_and(|(path, _)| *path == self.rollouts.path) {
            self.rollouts.is_mended();
        }
    }

    fn read_along(&mut self, polls: usize) {
        let Some(engine) = &self.engine else { return };
        self.page.hears(&engine.conv, &self.key);
        let page: Vec<_> = self.page.items.iter().cloned().map(as_shown).collect();
        let chat = shown(&engine.conv, &self.key);
        // It may have only the newest of a long one, which are in memory.
        let held = engine.conv.snapshot(&self.key);
        let few = page.len() < held.map_or(0, |(_, items)| items.len());
        if self.page_lacks.is_none() && (few || !chat.ends_with(&page)) {
            self.page_lacks = Some((page, chat));
        }
        if self.reading.percent(polls) {
            self.poll.asks(&engine.conv, &self.key);
        }
    }

    fn ends(&mut self, in_order: bool, agent_stays: bool) {
        self.read_along(50);
        let Some(engine) = self.engine.take() else {
            return;
        };
        self.lost.extend(engine.lost);
        if in_order && !agent_stays && self.random.percent(50) {
            // Only the session ends.
            engine.conv.forget(&self.key);
            self.idle = Some(engine.conv);
        } else if in_order {
            engine.conv.close_chats(agent_stays, LONG);
        } else {
            engine.conv.close_chats_as_killed();
        }
    }

    fn goes(&mut self, kills: usize) {
        while let Some(life) = self.lives.pop_front() {
            self.agents += 1;
            self.started = false;
            self.told.clear();
            if life.is_ours {
                self.lives(life.happens, kills);
            } else {
                for now in life.happens {
                    self.missed.insert(now.turn);
                    self.happens(now);
                }
            }
            self.rollouts.write(0);
        }
        self.rollouts.is_mended();
        if let Some(conv) = self.idle.take() {
            conv.close_chats(false, LONG);
        }
        for fork in &mut self.forks {
            fork.goes(kills);
        }
    }

    /// A life of an agent that Workspacer runs.
    fn lives(&mut self, happens: VecDeque<Happens>, kills: usize) {
        let mut last = happens.front().map_or(0, |first| first.turn);
        for (nth, now) in happens.into_iter().enumerate() {
            // Who comes between two turns hears all of the next one, and the
            // other one was told of all of the last, or not.
            let last = std::mem::replace(&mut last, now.turn);
            let in_turn = last == now.turn || !self.told.is_empty();
            let missed = in_turn.then_some(last);
            if self.engine.is_some() && nth > 0 && self.random.percent(kills) {
                self.missed.extend(missed);
                let in_order = self.random.percent(40);
                self.ends(in_order, true);
                if self.random.percent(70) {
                    self.told.clear();
                }
            }
            let is_asked = match now.does {
                Does::Back { ours, .. } => ours,
                Does::Forks { .. } => true,
                Does::Nothing => now.sent.is_some(),
            };
            if self.engine.is_none() && (is_asked || nth == 0 || self.random.percent(25)) {
                self.rollouts.write(0);
                self.starts(missed);
            }
            if self.engine.is_none() {
                self.missed.insert(now.turn);
            }
            self.happens(now);
        }
        let in_order = self.random.percent(50);
        self.rollouts.write(0);
        if self.engine.is_none() && self.random.percent(50) {
            self.starts(None);
        }
        self.tells(0);
        self.ends(in_order, false);
    }

    /// The driver hears all but the last of what it is told.
    fn tells(&mut self, but: usize) {
        let now = self.told.len().saturating_sub(but);
        let Some(engine) = &mut self.engine else {
            self.told.clear();
            return;
        };
        for frame in self.told.drain(..now) {
            engine.hears(&frame, &self.rollouts.path);
            let Some(id) = frame["params"]["itemId"].as_str() else {
                continue;
            };
            if self.passed.is_none() && self.random.percent(20) {
                let chat = shown(&engine.conv, &self.key);
                // A message of the user's waits behind it.
                let mut said = chat.iter().rev().filter(|item| item.0 != "user");
                let is_last = said.next().is_some_and(|last| last.1 == id);
                // Of one it came in the middle of a driver waits for the end.
                let piece = frame["params"]["delta"].as_str().unwrap_or_default();
                let is_there = said.any(|item| item.1 == id && item.2.ends_with(piece.trim_end()));
                self.passed = (!is_last && is_there).then_some(chat);
            }
        }
    }

    fn happens(&mut self, now: Happens) {
        std::thread::sleep(Duration::from_millis(1));
        if self.world.kind.spoils && self.spoils.percent(20) {
            match self.spoils.percent(50) {
                true => self.rollouts.spoils(&mut self.spoils, false),
                false => self.rollouts.is_mended(),
            }
        }
        if let Some(sent) = &now.sent {
            self.tells(0);
            self.engine
                .as_mut()
                .expect("it was sent from there")
                .sends(sent);
        }
        if let Does::Forks {
            before, late: true, ..
        } = &now.does
        {
            self.copies(before.as_ref());
        }
        self.rollouts.adds(now.rows, now.turn);
        let but = if now.ends { 1 } else { self.random.below(3) };
        let but = if self.random.percent(30) { but } else { 0 };
        self.rollouts.write(but);
        self.told.extend(now.frames);
        let asks = matches!(now.does, Does::Forks { .. });
        let but = if !asks && self.random.percent(20) {
            self.random.below(LAG + 1)
        } else {
            0
        };
        self.tells(but);
        match now.does {
            Does::Nothing => {}
            Does::Forks {
                before,
                fork,
                runs,
                late,
            } => {
                if !late {
                    self.copies(before.as_ref());
                }
                self.forks(before, *fork, runs.as_deref());
            }
            Does::Back {
                turn,
                message,
                ours,
                turns,
                dropped,
            } => {
                self.tells(0);
                let marks = dropped
                    .iter()
                    .flat_map(|item| [mark(item), item.2.trim_end()]);
                let marks = marks.filter(|mark| !mark.is_empty());
                self.gone.extend(marks.map(str::to_owned));
                let engine = self.engine.as_ref().filter(|_| self.world.kind.spoils);
                if let Some((engine, message)) = engine.zip(message.as_ref()) {
                    // With the results that came only then of what was before.
                    let had = shown(&engine.conv, &self.key);
                    let of_them = had.iter().skip_while(|item| item.1 != *message);
                    let results = of_them.filter(|item| item.0 == "result");
                    self.gone.extend(results.map(|item| item.2.clone()));
                }
                self.rollouts
                    .goes_back(turn, turns, self.world.kind.version);
                if let Some(engine) = &mut self.engine {
                    engine.gone.clone_from(&self.gone);
                    let params = json!({ "threadId": self.rollouts.thread });
                    let back = json!({ "method": "thread/reverted", "params": params });
                    engine.hears(&back, &self.rollouts.path);
                    if let Some(message) = message.filter(|_| ours) {
                        engine.conv.truncate_before_user(&self.key, &message);
                    }
                }
            }
        }
        let Some(engine) = &self.engine else {
            return;
        };
        if self.random.percent(15) {
            assert!(engine.conv.flush_chats(LONG));
            // What is settled then may take back what has an index.
            index_all_for_good(&engine.conv);
        }
        if self.unfound.is_none() && self.searches.percent(5) {
            self.unfound = search_differs(&engine.conv, &self.key);
        }
        if self.reading.percent(10) {
            self.read_along(50);
        }
    }

    /// The chat of a fork begins with what this one has.
    fn copies(&mut self, before: Option<&(usize, String)>) {
        let mut turns = self.rollouts.turns.iter().rev();
        let last = before.and_then(|(turn, _)| turns.find(|begun| begun.turn < *turn));
        let resume_at = last.map(|begun| turn_end(&begun.id));
        let message = before.map(|(_, message)| message.as_str());
        let conv = &self.engine.as_ref().expect("it was asked to").conv;
        let copied = conv.copy_chat(&self.key, &self.next_fork(), message, resume_at.as_deref());
        // What could not be read nobody can choose.
        if let Some(why) = copied.err().filter(|_| !self.failed) {
            self.lost.push(format!("{message:?} before a fork: {why}"));
        }
    }

    fn next_fork(&self) -> String {
        format!("{}f{}", self.key, self.forks.len())
    }

    /// Codex makes the fork of its thread.
    fn forks(&mut self, before: Option<(usize, String)>, plan: Plan, runs: Option<&str>) {
        self.rollouts.write(0);
        let source = &self.rollouts;
        let turns = source.turns.clone();
        let rollouts = match self.world.kind.version {
            Version::Items => {
                let whole = json!({ "thread_id": source.now, "end_byte_offset": source.len() });
                let mut fork = Rollouts::new(&source.dir, &plan.thread, turns, whole);
                if let Some((turn, _)) = &before {
                    fork.files = 0;
                    let base = fork.before(*turn);
                    fork.begins(base);
                }
                fork
            }
            _ => source.copied(&plan.thread, before.as_ref().map(|(turn, _)| *turn)),
        };
        let mut rollouts = rollouts;
        rollouts.adds(begins_fork(runs), 0);
        rollouts.write(0);
        let mut fork = Session::new(self.world, self.next_fork(), plan, rollouts);
        fork.failed = self.failed;
        fork.missed.clone_from(&self.missed);
        fork.gone.clone_from(&self.gone);
        self.forks.push(fork);
    }

    /// How the chat differs from what it should be.
    fn differs(&self) -> Option<String> {
        let World { state, kind, .. } = self.world;
        let imported = |path: &Path| {
            let conv = chats_in(path, state, kind.holds);
            let rollout = &self.rollouts.path;
            conv.import_chat(&self.key, "codex", rollout, reader, &History::default())
                .unwrap();
            let chat = conv.whole_chat(&self.key).unwrap();
            let items = chat.map(|chat| chat.items).unwrap_or_default();
            let named = items.iter().all(|item| match item {
                ConversationItem::UserMessage { message_id, .. } => message_id.is_some(),
                _ => true,
            });
            let shown = shown(&conv, &self.key);
            conv.close_chats(false, LONG);
            (shown, named)
        };
        let (file, _) = imported(&self.world.dir.join(format!("empty-{}.db", self.key)));
        let (had, named) = imported(&self.world.chats);
        let (again, _) = imported(&self.world.chats);
        let mut poll = self.poll.clone();
        let conv = chats_in(&self.world.chats, state, None);
        poll.asks(&conv, &self.key);
        index_all_for_good(&conv);
        let unfound = search_differs(&conv, &self.key);
        conv.close_chats(false, LONG);
        let is_it = |one: &Shown, other: &Shown| {
            let same_id = one.1 == other.1 || one.1 == "?" || other.1 == "?";
            // Of two that say the same nobody knows which one Codex took.
            let any_id = kind.version == Version::Nameless;
            (one.0, &one.2) == (other.0, &other.2) && (same_id || any_id)
        };
        let same = self.want.len() == file.len();
        let same = same
            && self
                .want
                .iter()
                .zip(&file)
                .all(|(want, file)| is_it(&want.item, file));
        let mut wrong = match same {
            true => self.misplaced(&had, is_it),
            false => vec!["the rollout is not what this test takes it to be".to_owned()],
        };
        wrong.extend(self.lost.iter().map(|lost| format!("lost {lost}")));
        wrong.extend(self.unfound.iter().chain(&unfound).cloned());
        if had != again {
            wrong.push(format!("the next import has {again:?}"));
        }
        if !named {
            wrong.push("a message has no name".into());
        }
        // The first one is always 1, as the one may have been that an engine told
        // just before it was killed, and nobody has now.
        if let Some(item) = had.iter().skip(1).find(|item| !poll.was_told(item)) {
            wrong.push(format!("who asks was never told {item:?}"));
        }
        if let Some((page, chat)) = &self.page_lacks {
            wrong.push(format!("a page had\n{}of\n{}", list(page), list(chat)));
        }
        if let Some(passed) = &self.passed {
            wrong.push(format!("an answer was not the last: {}", list(passed)));
        }
        (!wrong.is_empty()).then(|| {
            let want: Vec<_> = self.want.iter().map(|want| want.item.clone()).collect();
            format!(
                "{}: {wrong:#?}, missed {:?}, extras {:?}\nhas\n{}want\n{}file\n{}",
                self.key,
                self.missed,
                self.extras,
                list(&had),
                list(&want),
                if same { String::new() } else { list(&file) },
            )
        })
    }

    /// What of `had` is not where it should be, and what it lacks.
    fn misplaced(&self, had: &[Shown], is_it: impl Fn(&Shown, &Shown) -> bool) -> Vec<String> {
        // A driver that was there all the time hears of a message of the user's
        // when it is sent, and of some calls not at all.
        let heard = |want: &Want| !self.missed.contains(&want.turn);
        // Nobody knew then that the command had been interrupted.
        let is_late = |item: &Shown| {
            let is_its = |want: &Want| {
                (want.item.0, want.item.1 == item.1) == ("call", true)
                    && item.2.ends_with(&want.item.2)
            };
            let may_be = self.failed || self.world.kind.spoils;
            may_be && item.0 == "result" && self.want.iter().any(is_its)
        };
        // While a file of it is not there, nothing tells where something stands
        // that only the chat has, nor that a compaction is the same. And where the
        // calls are counted, nothing tells two with the same id apart.
        let Kind { spoils, ids, .. } = self.world.kind;
        let times = |of: &Shown| {
            let wanted = self.want.iter().filter(|want| want.item == *of).count();
            (had.iter().filter(|item| *item == of).count(), wanted)
        };
        let is_twice = |of: &Shown| times(of).0 > times(of).1;
        // A result stands before the second mark of a compaction, then.
        let is_marked_twice = had
            .iter()
            .any(|item| item.0 == "compaction" && is_twice(item));
        let is_again = |item: &Shown| {
            let may_be = match item.0 {
                "compaction" => true,
                "call" => ids != Ids::Own,
                "result" => is_marked_twice,
                _ => false,
            };
            spoils && may_be && self.want.iter().any(|want| want.item == *item)
        };
        // Another turn's call is there twice then, once in place of this one.
        let is_taken_for = |want: &Want| {
            let is_other = |item: &&Shown| (item.0, &item.1) == ("call", &want.item.1);
            spoils && ids != Ids::Own && had.iter().filter(is_other).any(is_twice)
        };
        let may_lack = |want: &Want| {
            let is_its = |item: &&Shown| item.1 == want.item.1 && is_late(item);
            let is_result = || spoils && ids != Ids::Own && want.item.0 == "result";
            want.only_in_file && heard(want)
                || want.item.0 == "call" && is_taken_for(want)
                || (want.item.2.starts_with("aborted") || is_result())
                    && had.iter().any(|item| is_its(&item))
        };
        let mut wrong = Vec::new();
        let (mut next, mut steered, mut extras) = (0, Vec::new(), Vec::new());
        for item in had {
            // By its own id, of several that say the same.
            let is_steered = |(at, want): &(usize, &Want)| {
                want.steered && heard(want) && want.item == *item && !steered.contains(at)
            };
            if let Some((at, _)) = self.want.iter().enumerate().find(is_steered) {
                steered.push(at);
                continue;
            }
            let rest = self.want.iter().enumerate().skip(next);
            let mut rest = rest.filter(|(_, want)| !(want.steered && heard(want)));
            let found = rest.find(|(_, want)| is_it(&want.item, item) || !may_lack(want));
            let found = found.filter(|(_, want)| is_it(&want.item, item));
            let late = self.want.iter().enumerate();
            let mut late = late.filter(|(_, want)| want.steered && heard(want));
            let late = late.find(|(at, want)| is_it(&want.item, item) && !steered.contains(at));
            // Not one that Codex never took, if it says the same.
            let is_id = |of: &Shown| (of.0, &of.1) == (item.0, &item.1);
            let is_extra = self.extras.iter().any(|extra| is_id(&extra.item))
                && !self.want.iter().any(|want| is_id(&want.item));
            let late = late.filter(|_| !is_extra);
            // Of two that say the same the one of the earlier turn.
            let is_earlier = |want: &Want| late.is_some_and(|(_, late)| late.turn < want.turn);
            if let Some((at, want)) = found.filter(|(_, want)| !is_earlier(want)) {
                for (extra, item) in extras.drain(..) {
                    let extra: &Extra = extra;
                    let late = extra.at.is_some_and(|(from, _)| at < from);
                    if !spoils && (late || want.turn < extra.turn) {
                        wrong.push(format!("{item:?} is too early"));
                    }
                }
                next = at + 1;
                continue;
            }
            if let Some((at, _)) = late {
                steered.push(at);
                continue;
            }
            let extra = self.extras.iter().find(|extra| {
                let of = &extra.item;
                (of.0, &of.1) == (item.0, &item.1) && of.2.starts_with(item.2.trim_end())
            });
            if extra.is_none() && (is_late(item) || is_again(item)) {
                continue;
            }
            let Some(extra) = extra else {
                wrong.push(format!("{item:?} is not there, or not here"));
                continue;
            };
            // A result that comes after it goes before what is being written,
            // as nobody says that this is not any more.
            let passes =
                |want: &&Want| want.only_in_file || want.steered || want.item.0 == "result";
            // A driver may have heard of it only as more had happened.
            let is_behind = |to: usize| {
                let behind = self.want.iter().take(next).skip(to);
                let behind: Vec<_> = behind.filter(|want| !passes(want)).collect();
                behind.len() > LAG || behind.iter().any(|want| want.item.0 == "text")
            };
            let before = self.want[..next].iter().rfind(|want| !passes(want));
            let late = extra.at.is_some_and(|(_, to)| is_behind(to));
            if !spoils && (late || before.is_some_and(|want| want.turn > extra.turn)) {
                wrong.push(format!("{item:?} is too late"));
            }
            extras.push((extra, item));
        }
        for (at, want) in self.want.iter().enumerate() {
            let is_steered = want.steered && heard(want);
            let lacks = match is_steered {
                true => !steered.contains(&at),
                false => at >= next && !may_lack(want),
            };
            if lacks {
                wrong.push(format!("lacks {:?}", want.item));
            }
        }
        wrong
    }

    fn with_forks(&self) -> Vec<&Self> {
        let forks = self.forks.iter().flat_map(Self::with_forks);
        std::iter::once(self).chain(forks).collect()
    }
}

fn list(items: &[Shown]) -> String {
    let items = items.iter();
    items
        .map(|(kind, id, says)| format!("  {kind} {id} {says}\n"))
        .collect()
}

/// How the chats differ from what they should be, after the session `plan` of
/// `kind`, in `rollouts`. An engine is killed in so many of a hundred places.
fn differs(
    kind: Kind,
    state: &Db,
    rollouts: &Path,
    plan: impl FnOnce(Script<'_>) -> Plan,
    kills: Option<usize>,
) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    let rollouts = rollouts.join(kind.seed.to_string());
    std::fs::create_dir_all(&rollouts).unwrap();
    let mut random = Random::new(kind.seed);
    let thread = format!("th{}", kind.seed);
    let plan = plan(Script::new(&mut random, &kind, thread.clone()));
    let things: usize = plan.lives.iter().map(|life| life.happens.len()).sum();
    let kills = kills.unwrap_or_else(|| [0, 3, 8, 20][random.below(4)]);
    let kills = if things > 250 { kills.min(1) } else { kills };
    let world = World {
        dir: dir.path(),
        chats: dir.path().join("chats.db"),
        state,
        kind,
    };
    let files = Rollouts::new(&rollouts, &thread, Vec::new(), Value::Null);
    let mut session = Session::new(&world, "s".into(), plan, files);
    session.goes(kills);
    let all = session.with_forks();
    let wrong: Vec<_> = all.iter().filter_map(|session| session.differs()).collect();
    let _ = std::fs::remove_dir_all(&rollouts);
    (!wrong.is_empty()).then(|| wrong.join("\n"))
}

/// What is wrong after the sessions of these `seeds`.
fn wrong_in(
    seeds: std::ops::Range<u64>,
    differs: impl Fn(u64, &Db, &Path) -> Option<String> + Sync,
) -> Vec<String> {
    let home = tempfile::tempdir().unwrap();
    let _home = HomeInUse::new(home.path());
    let rollouts = home.path().join("sessions");
    let wrong = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for worker in 0..WORKERS {
            let (wrong, rollouts, differs) = (&wrong, &rollouts, &differs);
            let seeds = seeds.clone().filter(move |seed| seed % WORKERS == worker);
            scope.spawn(move || {
                // Only what is deleted is asked of it.
                let dir = tempfile::tempdir().unwrap();
                let state = Db::open(dir.path().join("state.db")).unwrap();
                for seed in seeds {
                    let why = differs(seed, &state, rollouts);
                    wrong.lock().unwrap().extend(why);
                }
            });
        }
    });
    let mut wrong = wrong.into_inner().unwrap();
    wrong.sort_by_key(String::len);
    wrong
}

fn kind(seed: u64) -> Kind {
    Kind {
        headless: seed.is_multiple_of(2),
        ids: [Ids::Own, Ids::Counted, Ids::Same][seed as usize / 2 % 3],
        version: match seed / 6 % 8 {
            0 => Version::Nameless,
            1 => Version::Named,
            _ => Version::Items,
        },
        holds: (seed / 48).is_multiple_of(4).then_some(40),
        seed,
        spoils: false,
    }
}

/// More than what is done each time is for whoever changes this.
fn number(name: &str, usual: u64) -> u64 {
    let number = std::env::var(name).ok();
    number.map_or(usual, |number| number.parse().expect("a number"))
}

/// Fails with the shortest of the `wrong`, and which the others are.
fn none_is(wrong: &[String]) {
    let Some((shortest, others)) = wrong.split_first() else {
        return;
    };
    let others = others.iter().filter_map(|why| why.lines().next());
    let others: Vec<_> = others.collect();
    panic!("{shortest}\nand {}: {others:#?}", others.len());
}

#[test]
fn whatever_an_engine_missed_the_chat_is_what_the_rollout_is() {
    let from = number("WKS_JOINING_FROM", 0);
    let count = number("WKS_JOINING_COUNT", 400);
    let wrong = wrong_in(from..from + count, |seed, state, rollouts| {
        let kind = kind(seed);
        let why = differs(kind, state, rollouts, |script| script.plan(), None)?;
        Some(format!("{kind:?}: {why}"))
    });
    none_is(&wrong);
}

/// The same while any one of the rollouts is missing, cut short or unreadable as
/// a chat is settled, and there again later: the chat never has less of what was
/// said than before, and is right once the file is back.
#[test]
fn a_rollout_that_is_gone_for_a_while_takes_nothing_from_the_chat() {
    let from = number("WKS_SPOILS_FROM", 0);
    let count = number("WKS_SPOILS_COUNT", 300);
    let wrong = wrong_in(from..from + count, |seed, state, rollouts| {
        let kind = Kind {
            spoils: true,
            ..kind(seed)
        };
        let why = differs(kind, state, rollouts, |script| script.plan(), None)?;
        Some(format!("{kind:?}: {why}"))
    });
    none_is(&wrong);
}

type Goes = fn(&mut Script<'_>);

/// What went wrong once, each by itself.
const ONCE: [(&str, Goes); 15] = [
    ("an interrupted command ends after its turn", |it| {
        it.asks("one");
        it.is_interrupted();
        it.something_ends();
        it.asks("two");
        it.is_interrupted();
        it.next_life(true);
        it.asks("three");
        it.says(2);
        it.completes();
    }),
    ("a call has the id of one that ended late", |it| {
        for _ in 0..3 {
            it.asks("go on");
            it.background_call();
            it.says(1);
            it.completes();
            it.something_ends();
            it.asks("go on");
            it.is_interrupted();
        }
        it.asks("done");
        it.completes();
    }),
    ("a command in the background ends with its turn", |it| {
        it.asks("one");
        it.background_call();
        it.background_call();
        it.says(3);
        it.something_ends();
        it.completes();
        it.something_ends();
        it.asks("two");
        it.says(1);
        it.completes();
    }),
    ("a command in the background ends during an answer", |it| {
        it.asks("one");
        (0..3).for_each(|_| it.background_call());
        (0..2).for_each(|_| it.says(12));
        it.completes();
    }),
    ("a fork of a thread in a turn", |it| {
        it.asks("one");
        it.says(1);
        it.completes();
        it.asks("two");
        it.calls(1);
        it.forks(None);
        it.says(3);
        it.completes();
    }),
    ("a fork before a message", |it| {
        it.asks("one");
        it.calls(2);
        it.completes();
        it.asks("two");
        it.says(1);
        it.completes();
        it.asks("three");
        it.says(1);
        it.completes();
        it.forks_before();
    }),
    (
        "a thread goes back, and then there is a call nobody is told of",
        |it| {
            for text in ["one", "two", "three"] {
                it.asks(text);
                it.unheard_call();
                it.says(1);
                it.completes();
            }
            it.goes_back_to(2);
            it.asks("four");
            it.unheard_call();
            it.says(1);
            it.completes();
        },
    ),
    ("a thread goes back to its beginning", |it| {
        it.asks("one");
        it.says(1);
        it.completes();
        it.goes_back_to(1);
        it.asks("two");
        it.unheard_call();
        it.says(1);
        it.completes();
    }),
    ("a thread goes back outside", |it| {
        for text in ["one", "two", "three"] {
            it.asks(text);
            it.calls(1);
            it.says(1);
            it.completes();
        }
        it.next_life(false);
        it.goes_back_to(3);
        it.asks("four");
        it.completes();
        it.next_life(true);
        it.asks("five");
        it.says(1);
        it.completes();
    }),
    ("the same is said into a turn and outside", |it| {
        it.asks("one");
        it.calls(1);
        it.steers("go on", 1);
        it.calls(1);
        it.dies();
        it.next_life(false);
        it.asks("go on");
        it.calls(2);
        it.says(1);
        it.completes();
        it.next_life(true);
        it.asks("go on");
        it.calls(1);
        it.completes();
    }),
    ("a turn is longer than a log", |it| {
        it.asks("one");
        it.says(1);
        it.completes();
        it.asks("two");
        (0..60).for_each(|_| it.calls(3));
        it.unheard_call();
        it.says(2);
        it.completes();
    }),
    (
        "a message waits while the conversation is compacted",
        |it| {
            it.asks("one");
            it.says(1);
            it.steers("two", 2);
            it.compacts();
            it.says(1);
            it.completes();
            it.compacts_by_itself();
            it.asks("three");
            it.completes();
        },
    ),
    ("an answer is begun again", |it| {
        it.asks("one");
        it.calls(1);
        it.begins_to_say();
        it.says(3);
        it.unheard_call();
        it.begins_to_say();
        it.calls(1);
        it.says(2);
        it.completes();
    }),
    ("an agent dies and goes on, again and again", |it| {
        for nth in 0..5 {
            it.asks(&format!("say {nth}"));
            it.unheard_call();
            it.says(2);
            it.completes();
            it.dies();
            it.next_life(true);
        }
        it.asks("done");
        it.completes();
    }),
    ("two messages that say the same", |it| {
        for _ in 0..3 {
            it.asks("go on");
            it.steers("go on", 1);
            it.unheard_call();
            it.completes();
        }
    }),
];

#[test]
fn what_went_wrong_once_goes_right() {
    let (from, count) = (number("WKS_ONCE_FROM", 0), number("WKS_ONCE_COUNT", 12));
    let cases = ONCE.len() as u64;
    let wrong = wrong_in(
        from * cases..(from + count) * cases,
        |seed, state, rollouts| {
            let (name, does) = ONCE[(seed % cases) as usize];
            let of = (seed / cases) as usize;
            let kind = Kind {
                headless: of.is_multiple_of(2),
                ids: [Ids::Own, Ids::Counted][of / 2 % 2],
                // A thread goes back in a file of its own, or in the one it has.
                version: [Version::Items, Version::Named][usize::from(of % 6 == 5)],
                holds: (of / 4).is_multiple_of(2).then_some(40),
                seed,
                spoils: false,
            };
            let plan = |mut script: Script<'_>| {
                does(&mut script);
                script.ends()
            };
            let kills = [0, 10, 30][of % 3];
            let why = differs(kind, state, rollouts, plan, Some(kills))?;
            Some(format!("{name}, {kind:?}: {why}"))
        },
    );
    none_is(&wrong);
}
