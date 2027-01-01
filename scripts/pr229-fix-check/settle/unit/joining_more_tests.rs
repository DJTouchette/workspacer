//! Engines that come and go while a Codex works: whatever they miss and
//! whenever, the chat is in the end what an import of the rollout is.
//!
//! [`Session`] is a Codex as 0.180 writes its rollout and tells a driver of it,
//! and a driver that does with a chat what `run_session` does.

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::messages::Messages;
use super::rpc::policy_for;
use super::tui::handle_message;
use super::turns::{HistoryControls, Prompt, TurnInput};
use super::ServerRequests;
use crate::providers::{apply_updates, UsageAcc};
use crate::session::conversation::{
    turn_end, CodexFile, ConversationItem, FileReader, History, Step,
};
use crate::session::state::SessionMode;
use crate::session::{ConversationStore, SessionStore};
use crate::store::Db;

const LONG: Duration = Duration::from_secs(60);

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    /// True `n` times in a hundred.
    fn percent(&mut self, n: usize) -> bool {
        self.below(100) < n
    }
}

/// What happens at once: what the rollout gets, and then a driver is told.
#[derive(Default)]
struct Happens {
    /// The user sends this from Workspacer first. An engine is there then.
    sent: Option<Prompt>,
    rows: Vec<Value>,
    frames: Vec<Value>,
    /// The turn it is of, and whether it is the last of it.
    turn: usize,
    ends: bool,
    /// Codex was killed here, and a new one goes on with the thread.
    held: bool,
    codex_dies: bool,
    /// The user went back: the turns from this one on are gone (an old Codex).
    went_back: Option<String>,
}

/// How a model names its calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ids {
    Own,
    /// From `call_0` on in every turn.
    Counted,
    /// All of them `call_0`.
    Same,
}

const THINK: u32 = 1;
const COMPACT: u32 = 2;
const ABORT: u32 = 4;
const EQUAL: u32 = 8;
const LATE: u32 = 16;
const NOTICES: u32 = 32;
const OLD: u32 = 64;
const TORN: u32 = 128;
const WAITS: u32 = 256;
const LONG_GAP: u32 = 512;
const NO_END: u32 = 1024;
const ROLLBACK: u32 = 2048;

/// How a session goes.
struct Kind {
    /// What is added to the repo's own sessions: see the consts.
    more: u32,
    headless: bool,
    ids: Ids,
    seed: u64,
}

/// An item as it is compared: its kind, its id and what it says.
type Shown = (&'static str, String, String);

/// One that the chat is to have.
#[derive(Clone)]
struct Want {
    item: Shown,
    turn: usize,
    /// No driver is told of it.
    only_in_file: bool,
    steered: bool,
}

fn event(payload: Value) -> Value {
    json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "event_msg", "payload": payload })
}

fn response(payload: Value) -> Value {
    json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "response_item", "payload": payload })
}

fn frame(method: &str, mut params: Value) -> Value {
    params["threadId"] = json!("th");
    json!({ "method": method, "params": params })
}

/// The turns of a session, and what there is to see of them.
struct Script<'a> {
    random: &'a mut Random,
    kind: &'a Kind,
    happens: VecDeque<Happens>,
    want: Vec<Want>,
    turn: usize,
    calls: usize,
    /// A message that no turn took yet.
    waiting: Option<(Prompt, String)>,
    /// Commands that go on after their turn.
    outlive: Vec<(String, String)>,
    texts: usize,
}

impl Script<'_> {
    fn add(&mut self, rows: Vec<Value>, frames: Vec<Value>) -> &mut Happens {
        // The engine holds it until the turn is over.
        self.happens.push_back(Happens {
            rows,
            frames,
            turn: self.turn,
            held: self.waiting.is_some(),
            ..Happens::default()
        });
        self.happens.back_mut().unwrap()
    }

    fn want(&mut self, kind: &'static str, id: &str, says: &str) -> &mut Want {
        self.want.push(Want {
            item: (kind, id.to_owned(), says.to_owned()),
            turn: self.turn,
            only_in_file: false,
            steered: false,
        });
        self.want.last_mut().unwrap()
    }

    fn turn_id(&self) -> String {
        format!("turn-{}", self.turn)
    }

    fn call_id(&mut self) -> String {
        self.calls += 1;
        match self.kind.ids {
            Ids::Own => format!("call_{}x{}", self.turn, self.calls),
            Ids::Counted => format!("call_{}", self.calls - 1),
            Ids::Same => "call_0".into(),
        }
    }

    /// The user says `text`, from Workspacer or in the terminal. Codex takes it
    /// `after` more things happened.
    fn user(&mut self, text: &str, after: impl FnOnce(&mut Self)) {
        let waited = self.waiting.take();
        let here = self.kind.headless || self.random.percent(50) || waited.is_some();
        let was_sent = waited.is_some();
        let (prompt, text) = waited.unwrap_or_else(|| {
            let text = if self.is(EQUAL) && self.random.percent(60) { "go on".to_owned() } else { text.to_owned() };
            (Prompt::from(text.as_str()), text)
        });
        let text = text.as_str();
        self.texts += 1;
        let id = format!("user-{}-{text}", self.texts);
        if here && !was_sent {
            self.add(Vec::new(), Vec::new()).sent = Some(prompt.clone());
        }
        after(self);
        let client = here.then(|| prompt.uuid.clone());
        let mut item = json!({ "type": "UserMessage", "id": id, "content": [{ "type": "text", "text": text }] });
        let mut told = json!({ "type": "userMessage", "id": id, "content": [{ "type": "text", "text": text }] });
        if let Some(client) = &client {
            item["client_id"] = json!(client);
            told["clientId"] = json!(client);
        }
        let params = json!({ "turnId": self.turn_id(), "item": told });
        let mut row = event(json!({ "type": "item_completed", "item": item }));
        if self.is(OLD) {
            row = event(json!({ "type": "user_message", "message": text }));
        }
        self.add(
            vec![row],
            vec![
                frame("item/started", params.clone()),
                frame("item/completed", params),
            ],
        );
        self.want("user", &client.unwrap_or(id), text);
    }

    /// Calls that are made at once, and end in any order.
    fn calls(&mut self, several: usize) {
        // Codex mixes up two of one id.
        let several = if self.kind.ids == Ids::Same {
            1
        } else {
            several
        };
        let calls: Vec<_> = (0..several).map(|_| self.call_id()).collect();
        let mut left = Vec::new();
        for id in calls {
            let mut command = format!("echo {}/{}", self.turn, self.want.len());
            if self.is(EQUAL) && self.random.percent(60) {
                command = "echo same".into();
            }
            let outlives = self.is(LATE) && self.kind.ids == Ids::Own && self.random.percent(15);
            let arguments = json!({ "cmd": command }).to_string();
            let item = json!({ "type": "commandExecution", "id": id, "command": command, "status": "inProgress" });
            let params = json!({ "turnId": self.turn_id(), "item": item });
            self.add(
                vec![response(json!({ "type": "function_call", "name": "exec_command", "call_id": id, "arguments": arguments }))],
                vec![frame("item/started", params)],
            );
            self.want("call", &id, &command);
            if outlives {
                self.outlive.push((id, command));
                continue;
            }
            left.push((id, command));
        }
        while !left.is_empty() {
            let (id, command) = left.remove(self.random.below(left.len()));
            self.result(id, command);
        }
    }

    fn result(&mut self, id: String, command: String) {
        {
            let output = format!("out of {command}");
            let ran = json!({ "type": "CommandExecution", "id": id, "command": ["bash", "-lc", command],
                "status": "completed", "aggregated_output": output, "exit_code": 0 });
            let told = json!({ "type": "commandExecution", "id": id, "command": command, "status": "completed",
                "aggregatedOutput": output, "exitCode": 0 });
            let params = json!({ "turnId": self.turn_id(), "item": told });
            let answer = response(json!({ "type": "function_call_output", "call_id": id, "output": output }));
            let rows = if self.is(OLD) { vec![answer] } else { vec![event(json!({ "type": "item_completed", "item": ran })), answer] };
            self.add(
                rows,
                vec![frame("item/completed", params)],
            );
            self.want("result", &id, &output);
        }
    }

    /// A call that Codex tells no driver of.
    fn unheard_call(&mut self) {
        let id = self.call_id();
        let path = format!("/{}/{}.png", self.turn, self.want.len());
        let output = format!("no {path}");
        let arguments = json!({ "path": path }).to_string();
        self.add(
            vec![response(json!({ "type": "function_call", "name": "view_image", "call_id": id, "arguments": arguments }))],
            Vec::new(),
        );
        self.add(
            vec![response(
                json!({ "type": "function_call_output", "call_id": id, "output": output }),
            )],
            Vec::new(),
        );
        self.want("call", &id, &path).only_in_file = true;
        self.want("result", &id, &output).only_in_file = true;
    }

    fn says(&mut self, pieces: usize) {
        let id = format!("msg_{}x{}", self.turn, self.want.len());
        let same = self.is(EQUAL) && self.random.percent(60);
        let pieces: Vec<_> = (0..pieces)
            .map(|nth| if same { format!("so {nth}. ") } else { format!("{id} word {nth}. ") })
            .collect();
        let item = |text: &str| json!({ "turnId": self.turn_id(), "item": { "type": "agentMessage", "id": id, "text": text } });
        let (begins, whole) = (item(""), pieces.concat());
        let ends = item(&whole);
        self.add(Vec::new(), vec![frame("item/started", begins)]);
        for piece in &pieces {
            let params = json!({ "turnId": self.turn_id(), "itemId": id, "delta": piece });
            self.add(Vec::new(), vec![frame("item/agentMessage/delta", params)]);
        }
        let said = json!({ "type": "AgentMessage", "id": id, "content": [{ "type": "Text", "text": whole }] });
        let mut rows = vec![
            event(json!({ "type": "item_completed", "item": said })),
            response(json!({ "type": "message", "role": "assistant", "id": id,
                "content": [{ "type": "output_text", "text": whole }] })),
        ];
        if self.is(OLD) {
            rows = vec![
                event(json!({ "type": "agent_message", "message": whole })),
                response(json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": whole }] })),
            ];
        }
        self.add(
            rows,
            vec![frame("item/completed", ends)],
        );
        self.want("text", &id, &whole);
    }

    fn is(&self, what: u32) -> bool {
        self.kind.more & what != 0
    }

    /// A thought in parts, as the app-server streams its summary.
    fn thinks(&mut self) {
        let id = format!("rs_{}x{}", self.turn, self.want.len());
        let same = self.is(EQUAL) && self.random.percent(60);
        let parts: Vec<String> = (0..1 + self.random.below(3))
            .map(|nth| if same { format!("**Thinking {nth}** of it") } else { format!("**{id} {nth}** about it") })
            .collect();
        let item = |summary: Value| json!({ "turnId": self.turn_id(), "item": { "type": "reasoning", "id": id, "summary": summary, "content": [] } });
        let (begins, ends) = (item(json!([])), item(json!(parts)));
        self.add(Vec::new(), vec![frame("item/started", begins)]);
        for (nth, part) in parts.iter().enumerate() {
            let params = json!({ "turnId": self.turn_id(), "itemId": id, "summaryIndex": nth });
            self.add(Vec::new(), vec![frame("item/reasoning/summaryPartAdded", params.clone())]);
            let (a, b) = part.split_at(4);
            for piece in [a, b] {
                let mut params = params.clone();
                params["delta"] = json!(piece);
                self.add(Vec::new(), vec![frame("item/reasoning/summaryTextDelta", params)]);
            }
        }
        let summary: Vec<_> = parts.iter().map(|text| json!({ "type": "summary_text", "text": text })).collect();
        let mut row = json!({ "type": "reasoning", "id": id, "summary": summary });
        if self.is(OLD) {
            row.as_object_mut().unwrap().remove("id");
        }
        self.add(vec![response(row)], vec![frame("item/completed", ends)]);
        self.want("thought", &id, &parts.join("\n\n"));
    }

    fn compacts(&mut self) {
        let params = json!({ "turnId": self.turn_id(), "item": { "type": "contextCompaction", "id": format!("c{}", self.want.len()) } });
        self.add(Vec::new(), vec![frame("item/started", params.clone())]);
        self.add(
            vec![json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "compacted", "payload": { "message": "a summary" } })],
            vec![frame("item/completed", params)],
        );
        self.want("compaction", "", "");
    }

    /// The next message is sent, and no turn takes it yet.
    fn waits(&mut self) {
        if self.waiting.is_some() {
            return;
        }
        let text = format!("wait {}", self.turn);
        let prompt = Prompt::from(text.as_str());
        self.add(Vec::new(), Vec::new()).sent = Some(prompt.clone());
        self.waiting = Some((prompt, text));
    }

    fn begins(&mut self) {
        self.turn += 1;
        if self.kind.ids == Ids::Counted {
            self.calls = 0;
        }
        let turn = self.turn_id();
        self.add(
            vec![event(json!({ "type": "task_started", "turn_id": turn }))],
            vec![frame("turn/started", json!({ "turn": { "id": turn } }))],
        );
    }

    fn ends(&mut self, how: &str) {
        let turn = self.turn_id();
        let (row, status) = if how == "aborted" { ("turn_aborted", "interrupted") } else { ("task_complete", "completed") };
        let over = self.add(
            vec![event(json!({ "type": row, "turn_id": turn }))],
            vec![frame("turn/completed", json!({ "turn": { "id": turn, "status": status } }))],
        );
        over.ends = true;
        if self.is(LATE) {
            let turn = std::mem::take(&mut self.turn);
            for (id, command) in std::mem::take(&mut self.outlive) {
                self.result(id, command);
            }
            self.turn = turn;
        }
    }

    /// `/compact`: a turn with no message of the user's.
    fn compact_turn(&mut self) {
        self.begins();
        if self.is(WAITS) && self.random.percent(50) {
            self.waits();
        }
        self.compacts();
        self.ends("");
    }

    /// The user takes back the last turns.
    fn goes_back(&mut self) {
        let back = 1 + self.random.below(2);
        let mut of: Vec<usize> = self.want.iter().filter(|want| want.item.0 == "user").map(|want| want.turn).collect();
        of.dedup();
        let back = back.min(of.len());
        if back == 0 {
            return;
        }
        let from = of[of.len() - back];
        self.want.retain(|want| want.turn < from);
        self.add(
            vec![event(json!({ "type": "thread_rolled_back", "num_turns": back }))],
            vec![frame("thread/reverted", json!({}))],
        );
    }

    fn a_turn(&mut self) {
        if self.is(ROLLBACK) && self.turn > 0 && self.random.percent(35) {
            self.goes_back();
        }
        if self.is(COMPACT) && self.turn > 0 && self.random.percent(30) {
            self.compact_turn();
        }
        let waited = self.waiting.is_some();
        self.turn += 1;
        if self.kind.ids == Ids::Counted {
            self.calls = 0;
        }
        let turn = self.turn_id();
        let text = format!("say {}", self.turn);
        if self.is(COMPACT) && self.random.percent(10) {
            // Before the message is taken.
        }
        self.user(&text, |it| {
            it.add(
                vec![event(json!({ "type": "task_started", "turn_id": turn }))],
                vec![frame("turn/started", json!({ "turn": { "id": turn } }))],
            );
        });
        self.want.last_mut().unwrap().steered = waited;
        let long = self.random.percent(if self.is(LONG_GAP) { 40 } else { 4 });
        let things = if long && self.is(LONG_GAP) { 280 } else if long { 110 } else { self.random.below(6) };
        for nth in 0..things {
            if self.is(THINK) && self.random.percent(if long { 3 } else { 30 }) {
                self.thinks();
            }
            if self.is(COMPACT) && self.random.percent(if long { 1 } else { 8 }) {
                self.compacts();
            }
            match self.random.below(if long { 200 } else { 10 }) {
                0 | 1 => self.unheard_call(),
                2 => {
                    let pieces = 1 + self.random.below(4);
                    self.says(pieces);
                }
                3 => {
                    let text = format!("steer {}/{nth}", self.turn);
                    let calls = self.random.below(3);
                    self.user(&text, |it| (0..calls).for_each(|_| it.calls(1)));
                    self.want.last_mut().unwrap().steered = true;
                }
                4 => self.calls(3),
                _ => self.calls(1),
            }
        }
        if self.is(WAITS) && self.random.percent(25) {
            self.waits();
        }
        if self.is(NO_END) && self.random.percent(25) {
            self.add(Vec::new(), Vec::new()).codex_dies = true;
            self.outlive.clear();
            return;
        }
        let aborts = self.is(ABORT) && self.random.percent(30);
        if !aborts && self.random.percent(90) {
            let pieces = 1 + self.random.below(8);
            self.says(pieces);
        }
        self.ends(if aborts { "aborted" } else { "" });
    }
}

/// An engine and its driver.
struct Engine {
    conv: ConversationStore,
    /// The driver's own.
    handle: ConversationStore,
    store: SessionStore,
    out: mpsc::UnboundedSender<Value>,
    messages: Messages,
    history: HistoryControls,
    input: TurnInput,
    requests: ServerRequests,
    mode: SessionMode,
    acc: UsageAcc,
    missed: bool,
    headless: bool,
}

fn reader() -> Box<dyn FileReader> {
    Box::new(CodexFile::new(false))
}

fn chats_in(path: &std::path::Path, state: &Db) -> ConversationStore {
    let conv = ConversationStore::new();
    conv.save_chats_in(path, state);
    conv
}

impl Engine {
    /// `joins`: Codex runs already, with its rollout there.
    fn start(
        chats: &std::path::Path,
        state: &Db,
        joins: Option<&std::path::Path>,
        headless: bool,
        life: &str,
        resumes: bool,
    ) -> Self {
        let conv = chats_in(chats, state);
        let mut chat = conv.load_chat("s");
        // As `open_picked_up` does.
        let mut missed_from = None;
        if let Some(rollout) = joins.filter(|_| !chat.as_ref().is_some_and(|chat| chat.heard(life)))
        {
            conv.import_chat("s", "codex", rollout, reader, &History::default())
                .unwrap();
            missed_from = Some(chat.map_or(0, |chat| chat.last_seq()));
            chat = conv.load_chat("s");
        }
        conv.open_chat("s", "codex", Some("/w"), chat);
        if let Some(from) = missed_from {
            conv.life_goes_on("s", from);
        }
        let handle = conv.from_source("s", life);
        handle.caught_up();
        let store = SessionStore::new();
        store.register_managed("s", "/w", "codex");
        let mut it = Self {
            conv,
            handle,
            store,
            out: mpsc::unbounded_channel().0,
            messages: Messages::default(),
            history: HistoryControls::default(),
            input: TurnInput::default(),
            requests: ServerRequests::default(),
            mode: SessionMode::Input,
            acc: UsageAcc::new(),
            missed: joins.is_some() && !resumes,
            headless,
        };
        if let Some(rollout) = joins.filter(|_| !resumes) {
            it.handle.catch_up("s", rollout, reader()).unwrap();
            it.input.turns.told_by_rollout = true;
        }
        it
    }

    fn sends(&mut self, prompt: &Prompt) {
        self.history.expect(prompt.clone());
        self.handle.push("s", vec![prompt.echo()]);
    }

    /// What `run_session` does with `value`, as far as the chat is concerned.
    fn hears(&mut self, value: &Value, rollout: &std::path::Path) {
        let (method, params) = (value["method"].as_str().unwrap(), &value["params"]);
        if method == "thread/reverted" {
            self.handle.catch_up("s", rollout, reader()).unwrap();
            return;
        }
        let turn_over = method == "turn/completed";
        if turn_over && std::mem::take(&mut self.missed) {
            self.handle.catch_up("s", rollout, reader()).unwrap();
        }
        let conv = &self.handle;
        let torn = self.messages.is_torn(conv, "s", method, params);
        let theirs = self.history.observe(method, params);
        let typed = theirs.filter(|sent| !self.headless && !conv.has_message("s", &sent.uuid));
        conv.begin(Step::Said);
        if let Some(sent) = typed {
            conv.push("s", vec![sent.echo()]);
        }
        let silent = torn.then(|| conv.silent("s"));
        handle_message(
            value,
            &self.store,
            silent.as_ref().unwrap_or(conv),
            "s",
            &self.out,
            &mut Some("th".into()),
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
            let rest = self.messages.rest(conv, "s", params);
            if !rest.is_empty() {
                apply_updates(&self.store, conv, "s", rest, &mut self.mode, &mut self.acc);
            }
        }
        if turn_over && self.history.expected.is_empty() {
            conv.heard(&turn_end(params["turn"]["id"].as_str().unwrap()));
        }
        conv.end();
    }
}

/// Without the ids a file of `kind` does not have, and without notices.
fn alike(kind: u32, items: Vec<Shown>) -> Vec<Shown> {
    let items = items.into_iter().filter(|item| item.0 != "notice");
    let old = |item: &Shown| kind & OLD != 0 && matches!(item.0, "user" | "text" | "thought");
    let mut all: Vec<Shown> = Vec::new();
    for item in items {
        match all.last_mut() {
            // A notice stood between its pieces.
            Some(last) if matches!(item.0, "text" | "thought") && !item.1.is_empty() && last.0 == item.0 && last.1 == item.1 => last.2.push_str(&item.2),
            _ => all.push(item),
        }
    }
    all.into_iter().map(|item| if old(&item) { (item.0, String::new(), item.2) } else { item }).collect()
}

fn shown(conv: &ConversationStore) -> Vec<Shown> {
    let chat = conv.whole_chat("s").unwrap();
    let items = chat.map(|chat| chat.items).unwrap_or_default().into_iter();
    items
        .map(|item| match item {
            ConversationItem::UserMessage { text, uuid, .. } => {
                ("user", uuid.unwrap_or_default(), text)
            }
            ConversationItem::AssistantText {
                text, message_id, ..
            } => ("text", message_id.unwrap_or_default(), text),
            ConversationItem::ToolUse { id, input, .. } => {
                let of = input.get("command").or(input.get("path"));
                (
                    "call",
                    id,
                    of.map_or(input.to_string(), |of| of.as_str().unwrap().into()),
                )
            }
            ConversationItem::ToolResult {
                tool_use_id,
                content,
                ..
            } => ("result", tool_use_id, content),
            ConversationItem::Reasoning { item_id, text, .. } => ("thought", item_id, text),
            ConversationItem::Compaction { .. } => ("compaction", String::new(), String::new()),
            ConversationItem::AssistantNotice { text, .. } => ("notice", String::new(), text),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// A Codex that works, and the engines it has.
struct Session {
    chats: PathBuf,
    state: Db,
    rollout: PathBuf,
    engine: Option<Engine>,
    random: Random,
    kind: Kind,
    /// Rows that are not in the file yet.
    late: VecDeque<Value>,
    /// The turns that an engine was not there for all of.
    missed: HashSet<usize>,
    started: bool,
    /// How the chat was as an answer that was being written was not its last.
    passed: Option<Vec<Shown>>,
    notices: usize,
    engine_kills: usize,
    life: usize,
    resumes: bool,
}

impl Session {
    fn write(&mut self, but: usize) {
        let now = self.late.len().saturating_sub(but);
        let rows: String = self
            .late
            .drain(..now)
            .map(|row| format!("{row}\n"))
            .collect();
        let file = std::fs::File::options().append(true).open(&self.rollout);
        file.unwrap().write_all(rows.as_bytes()).unwrap();
    }

    fn starts(&mut self, turn: usize) {
        let joins = std::mem::replace(&mut self.started, true);
        if joins && !self.resumes {
            self.missed.insert(turn);
        }
        let joins = joins.then_some(self.rollout.as_path());
        self.engine = Some(Engine::start(
            &self.chats,
            &self.state,
            joins,
            self.kind.headless,
            &format!("shim-{}", self.life),
            std::mem::take(&mut self.resumes),
        ));
    }

    fn ends(&mut self, in_order: bool, agent_stays: bool) {
        let Some(engine) = self.engine.take() else {
            return;
        };
        self.engine_kills += usize::from(!in_order);
        if in_order {
            engine.conv.close_chats(agent_stays, LONG);
        } else {
            engine.conv.close_chats_as_killed();
        }
    }

    /// Lets all of it happen. `dies`: Codex and the engine are killed then.
    fn goes(&mut self, happens: VecDeque<Happens>, kills: usize, dies: Option<usize>) {
        for (nth, now) in happens.into_iter().enumerate() {
            if now.codex_dies {
                self.write(0);
                let in_order = self.random.percent(40);
                self.ends(in_order, false);
                self.life += 1;
                self.resumes = true;
                continue;
            }
            if dies == Some(nth) {
                self.missed.insert(now.turn);
                break;
            }
            let kills = if now.held { 0 } else { kills };
            if self.engine.is_some() && nth > 0 && self.random.percent(kills) {
                self.missed.insert(now.turn);
                let in_order = self.random.percent(40);
                self.ends(in_order, true);
            }
            let needed = now.sent.is_some() || nth == 0 || self.resumes;
            if self.engine.is_none() && (needed || self.random.percent(25)) {
                self.write(0);
                let torn = (self.kind.more & TORN != 0 && self.random.percent(50)).then(|| now.rows.first().map(|row| {
                    let row = format!("{row}\n");
                    let at = 1 + self.random.below(row.len() - 1);
                    row[..at].to_owned()
                })).flatten();
                let len = std::fs::metadata(&self.rollout).unwrap().len();
                if let Some(torn) = &torn {
                    use std::io::Write;
                    std::fs::File::options().append(true).open(&self.rollout).unwrap().write_all(torn.as_bytes()).unwrap();
                }
                self.starts(now.turn);
                if torn.is_some() {
                    std::fs::File::options().write(true).open(&self.rollout).unwrap().set_len(len).unwrap();
                }
            }
            if self.engine.is_none() {
                self.missed.insert(now.turn);
            }
            if let (Some(sent), Some(engine)) = (&now.sent, &mut self.engine) {
                engine.sends(sent);
            }
            self.late.extend(now.rows);
            let but = if now.ends { 1 } else { self.random.below(3) };
            let but = if self.random.percent(30) { but } else { 0 };
            self.write(but);
            if let Some(engine) = &mut self.engine {
                now.frames
                    .iter()
                    .for_each(|frame| engine.hears(frame, &self.rollout));
                let writes = now.frames.last().map(|frame| &frame["params"]["itemId"]);
                if let Some(id) = writes.and_then(Value::as_str) {
                    if self.passed.is_none() && self.random.percent(20) {
                        let chat = shown(&engine.conv);
                        // A message of the user's waits behind it.
                        let mut said = chat.iter().rev().filter(|item| item.0 != "user");
                        let is_last = said.next().is_some_and(|last| last.1 == id);
                        let is_there = said.any(|item| item.1 == id);
                        self.passed = (!is_last && is_there).then_some(chat);
                    }
                }
                if self.kind.more & NOTICES != 0 && self.random.percent(10) {
                    self.push_notice();
                }
                let Some(engine) = &mut self.engine else { continue };
                if self.random.percent(15) {
                    assert!(engine.conv.flush_chats(LONG));
                }
            }
        }
        let in_order = dies.is_none() && self.random.percent(50);
        if dies.is_none() {
            self.write(0);
            if self.engine.is_none() && self.random.percent(50) {
                self.starts(usize::MAX);
            }
        }
        self.ends(in_order, false);
    }

    fn push_notice(&mut self) {
        let Some(engine) = &self.engine else { return };
        self.notices += 1;
        engine.conv.push("s", vec![ConversationItem::AssistantNotice { text: format!("notice {}", self.notices), notice: true, timestamp: None }]);
    }
}

/// How the chat differs from what it should be, after `kind`'s session.
fn differs(kind: Kind, state: &Db) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    std::fs::write(
        &rollout,
        json!({ "type": "session_meta", "payload": { "id": "th" } }).to_string() + "\n",
    )
    .unwrap();
    let mut random =
        Random(0x1E37_79B9_7F4A_7C15 ^ (kind.seed + 1).wrapping_mul(0xD134_2543_DE82_EF95));
    for _ in 0..8 {
        random.below(2);
    }
    let turns = 1 + random.below(4);
    let mut script = Script {
        random: &mut random,
        kind: &kind,
        happens: VecDeque::new(),
        want: Vec::new(),
        turn: 0,
        calls: 0,
        waiting: None,
        outlive: Vec::new(),
        texts: 0,
    };
    (0..turns).for_each(|_| script.a_turn());
    while script.waiting.is_some() {
        script.a_turn();
    }
    let (happens, want) = (script.happens, script.want);
    let dies = random.percent(if kind.more & ROLLBACK != 0 { 0 } else { 100 }).then_some(()).and(random.percent(25).then(|| 1 + random.below(happens.len())));
    let kills = if happens.len() > 150 {
        1
    } else {
        [3, 8, 20][random.below(3)]
    };
    let mut session = Session {
        chats: dir.path().join("chats.db"),
        state: state.clone(),
        rollout: rollout.clone(),
        engine: None,
        random,
        kind,
        late: VecDeque::new(),
        missed: HashSet::new(),
        started: false,
        passed: None,
        notices: 0,
        engine_kills: 0,
        life: 0,
        resumes: false,
    };
    session.goes(happens, kills, dies);

    let imported = |path: &std::path::Path| {
        let conv = chats_in(path, state);
        conv.import_chat("s", "codex", &rollout, reader, &History::default())
            .unwrap();
        conv
    };
    let extra = session.kind.more;
    let file = alike(extra, shown(&imported(&dir.path().join("empty.db"))));
    let want: Vec<Want> = want.into_iter().map(|mut one| { one.item = alike(extra, vec![one.item]).pop().unwrap(); one }).collect();
    let same: Vec<_> = want
        .iter()
        .map(|want| want.item.clone())
        .take(file.len())
        .collect();
    assert_eq!(file, same, "the rollout says what this test takes it to");
    let (want, unwritten) = want.split_at(file.len());
    let chat = imported(&session.chats);
    let all = shown(&chat);
    let notices: Vec<_> = all.iter().filter(|item| item.0 == "notice").map(|item| item.2.clone()).collect();
    let all_told: Vec<_> = (1..=session.notices).map(|n| format!("notice {n}")).collect();
    let notices_wrong = (1..notices.len()).any(|at| notices[at..].contains(&notices[at - 1])) || notices.len() + 1 < all_told.len() && session.engine_kills == 0;
    let had = alike(extra, all);
    // A driver that was there all the time hears of a message of the user's
    // when it is sent, and of some calls not at all.
    let steered: HashSet<&Shown> = want
        .iter()
        .filter(|want| want.steered && !session.missed.contains(&want.turn))
        .map(|want| &want.item)
        .collect();
    let twice = steered
        .iter()
        .any(|item| had.iter().filter(|had| *had == *item).count() != want.iter().filter(|want| want.item == **item).count());
    let mut left = had.iter().filter(|item| !steered.contains(item)).peekable();
    let mut lacks = None;
    for want in want.iter().filter(|want| !steered.contains(&want.item)) {
        if left.next_if_eq(&&want.item).is_none() {
            let unheard = want.only_in_file && !session.missed.contains(&want.turn);
            if !unheard {
                lacks = Some(&want.item);
                break;
            }
        }
    }
    // What was under way as both died is there as far as it was heard, but for
    // messages of the user's in its order.
    let more: Vec<&Shown> = left.collect();
    let mut next = unwritten.iter().map(|want| &want.item);
    let more_is_right = more.iter().all(|item| {
        if item.0 == "user" {
            return unwritten.iter().any(|want| want.item == **item);
        }
        next.any(|next| (next.0, &next.1) == (item.0, &item.1) && next.2.starts_with(&item.2))
    });
    let order_of_ends = |items: &[Shown]| items.len();
    let _ = order_of_ends;
    let wrong = lacks.is_some() || twice || !more_is_right || notices_wrong;
    let again = imported(&session.chats);
    let stays = alike(extra, shown(&again)) == had;
    // Ids made up for a thought without one are as they are live: not told apart here.
    let passed = session.passed.as_deref().filter(|_| extra & (THINK | COMPACT | OLD | WAITS | LATE | NOTICES) == 0);
    (wrong || !stays || passed.is_some()).then(|| {
        let list = |items: &[Shown]| {
            let items = items.iter();
            let items = items.map(|(kind, id, says)| format!("  {kind} {id} {says}\n"));
            items.collect::<String>()
        };
        let (had, file, passed) = (list(&had), list(&file), passed.map(list));
        let missed = &session.missed;
        format!("notices {notices:?} of {}, lacks {lacks:?}, more {more:?}, steered wrong {twice}, stays {stays}, turns missed {missed:?}\nhas\n{had}file\n{file}an answer was not the last {passed:?}", session.notices)
    })
}

fn kinds(from: u64, count: u64) -> impl Iterator<Item = Kind> {
    (from..from + count).map(|seed| Kind {
        more: std::env::var("WKS_MORE").ok().and_then(|more| more.parse().ok()).unwrap_or(0),
        headless: seed % 2 == 0,
        ids: [Ids::Own, Ids::Counted, Ids::Same][seed as usize / 2 % 3],
        seed,
    })
}

#[test]
fn with_more_in_it_the_chat_is_what_the_rollout_is() {
    let number = |name: &str| std::env::var(name).ok()?.parse().ok();
    let from = number("WKS_JOINING_FROM").unwrap_or(0);
    let count = number("WKS_JOINING_COUNT").unwrap_or(2400);
    let wrong = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let wrong = &wrong;
            scope.spawn(move || {
                // Only what is deleted is asked of it.
                let dir = tempfile::tempdir().unwrap();
                let state = Db::open(dir.path().join("state.db")).unwrap();
                for kind in kinds(from, count).filter(|kind| kind.seed % 4 == worker) {
                    let (seed, headless, ids) = (kind.seed, kind.headless, kind.ids);
                    if let Some(why) = differs(kind, &state) {
                        let mut wrong = wrong.lock().unwrap();
                        wrong.push((
                            why.len(),
                            format!("seed {seed}, headless {headless}, ids {ids:?}: {why}"),
                        ));
                    }
                }
            });
        }
    });
    let mut wrong = wrong.into_inner().unwrap();
    wrong.sort();
    let shortest = wrong
        .first()
        .map(|(_, why)| why.as_str())
        .unwrap_or_default();
    assert!(
        wrong.is_empty(),
        "{} of {count} sessions: {shortest}\nseeds {:?}",
        wrong.len(), wrong.iter().take(12).map(|(_, why)| why.split(',').next().unwrap().to_owned()).collect::<Vec<_>>()
    );
}
