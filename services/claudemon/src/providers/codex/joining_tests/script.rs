//! What a Codex does in a session of this test, made up at random: what its
//! rollout gets and its app-server tells, in the order and the form in which
//! real ones do.

use std::collections::VecDeque;

use serde_json::{json, Value};

use super::super::turns::Prompt;

pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn new(seed: u64) -> Self {
        let seed = (seed + 1).wrapping_mul(0xD134_2543_DE82_EF95);
        let mut it = Self(0x9E37_79B9_7F4A_7C15 ^ seed);
        for _ in 0..8 {
            it.below(2);
        }
        it
    }

    pub(super) fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    /// True `n` times in a hundred.
    pub(super) fn percent(&mut self, n: usize) -> bool {
        self.below(100) < n
    }
}

/// How a model names its calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ids {
    Own,
    /// From `call_0` on in every turn.
    Counted,
    /// All of them `call_0`.
    Same,
}

/// What the rollout of a Codex has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Version {
    /// Before 0.142: no ids of messages, nor of who sent them.
    Nameless,
    Named,
    /// Since 0.155: the items of the app-server. A thread that goes back does
    /// so in a file of its own.
    Items,
}

/// How a session goes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Kind {
    pub(super) headless: bool,
    pub(super) ids: Ids,
    pub(super) version: Version,
    /// How many items a log holds, if that is few.
    pub(super) holds: Option<usize>,
    pub(super) seed: u64,
    /// Files of the thread are not always there.
    pub(super) spoils: bool,
}

/// An item as it is compared: its kind, its id and what it says.
pub(super) type Shown = (&'static str, String, String);

/// One that the chat is to have.
#[derive(Clone)]
pub(super) struct Want {
    pub(super) item: Shown,
    pub(super) turn: usize,
    /// No driver is told of it.
    pub(super) only_in_file: bool,
    pub(super) steered: bool,
}

/// One that the chat may have and the file has not: it was under way as Codex
/// or the turn ended.
#[derive(Clone, Debug)]
pub(super) struct Extra {
    pub(super) item: Shown,
    /// It was said while this turn ran.
    pub(super) turn: usize,
    /// How many items of the file there were as it began and as it ended, if it
    /// has a place there.
    pub(super) at: Option<(usize, usize)>,
}

/// What is done to the thread.
#[derive(Default)]
pub(super) enum Does {
    #[default]
    Nothing,
    /// It goes back to before this turn, and its message, if it has one.
    Back {
        turn: usize,
        message: Option<String>,
        /// Asked for from Workspacer.
        ours: bool,
        /// So many turns with a message are left out, and this.
        turns: usize,
        dropped: Vec<Shown>,
    },
    /// Workspacer forks it: `before` a message, or with all there is.
    Forks {
        before: Option<(usize, String)>,
        fork: Box<Plan>,
        /// The turn that runs.
        runs: Option<String>,
        /// Codex made its copy only after this happened.
        late: bool,
    },
}

/// A message that is being written.
#[derive(Clone)]
struct Writes {
    id: String,
    said: String,
    /// How many items there were as it began.
    from: usize,
}

/// What happens at once: what the rollout gets, and then a driver is told.
#[derive(Default)]
pub(super) struct Happens {
    /// The user sends this from Workspacer first. An engine is there then.
    pub(super) sent: Option<Prompt>,
    pub(super) rows: Vec<Value>,
    pub(super) frames: Vec<Value>,
    /// The turn it is of, and whether it is the last of it.
    pub(super) turn: usize,
    pub(super) ends: bool,
    pub(super) does: Does,
    /// What there was to see by then.
    wants: usize,
    /// The message that is being written, as far as it is.
    writes: Option<Writes>,
}

/// An agent from its start to its end.
pub(super) struct Life {
    /// Workspacer runs it.
    pub(super) is_ours: bool,
    pub(super) happens: VecDeque<Happens>,
}

/// A chat from its beginning to its end.
pub(super) struct Plan {
    pub(super) thread: String,
    pub(super) lives: Vec<Life>,
    pub(super) want: Vec<Want>,
    pub(super) extras: Vec<Extra>,
}

fn event(payload: Value) -> Value {
    json!({ "type": "event_msg", "payload": payload })
}

fn response(payload: Value) -> Value {
    json!({ "type": "response_item", "payload": payload })
}

fn output(id: &str, says: &str) -> Value {
    response(json!({ "type": "function_call_output", "call_id": id, "output": says }))
}

fn message(role: &str, id: Option<&str>, text: &str) -> Value {
    let mut said = json!({ "type": "message", "role": role,
        "content": [{ "type": if role == "user" { "input_text" } else { "output_text" }, "text": text }] });
    if let Some(id) = id {
        said["id"] = json!(id);
    }
    response(said)
}

fn aborted(turn: &str) -> Vec<Value> {
    vec![
        message(
            "user",
            None,
            "<turn_aborted>\nThe user interrupted the turn",
        ),
        event(json!({ "type": "turn_aborted", "turn_id": turn, "reason": "interrupted" })),
    ]
}

/// What a fork's file begins with, made while `turn` ran.
pub(super) fn begins_fork(turn: Option<&str>) -> Vec<Value> {
    let settings = event(json!({ "type": "thread_settings_applied" }));
    let aborted = turn.into_iter().flat_map(aborted);
    std::iter::once(settings).chain(aborted).collect()
}

/// A command that goes on without the model waiting for it.
#[derive(Clone)]
struct Running {
    id: String,
    command: String,
    turn: usize,
    /// It was interrupted: the chat has a result by then.
    is_over: bool,
}

pub(super) struct Script<'a> {
    random: &'a mut Random,
    kind: &'a Kind,
    thread: String,
    lives: Vec<Life>,
    happens: VecDeque<Happens>,
    want: Vec<Want>,
    extras: Vec<Extra>,
    turn: usize,
    /// The turn that runs.
    runs: bool,
    calls: usize,
    running: Vec<Running>,
    writes: Option<Writes>,
    /// Its messages that Codex has not taken yet.
    waits: Vec<(String, String)>,
    is_ours: bool,
    /// How many more forks there may be.
    forks: usize,
}

impl<'a> Script<'a> {
    pub(super) fn new(random: &'a mut Random, kind: &'a Kind, thread: String) -> Self {
        Self {
            random,
            kind,
            thread,
            lives: Vec::new(),
            happens: VecDeque::new(),
            want: Vec::new(),
            extras: Vec::new(),
            turn: 0,
            runs: false,
            calls: 0,
            running: Vec::new(),
            writes: None,
            waits: Vec::new(),
            is_ours: true,
            forks: 2,
        }
    }

    /// Whatever can happen, until the chat is not used any more.
    pub(super) fn plan(mut self) -> Plan {
        let count = [1, 1, 2, 3][self.random.below(4)];
        for nth in 0..count {
            if nth > 0 {
                let is_ours = self.random.percent(65);
                self.next_life(is_ours);
            }
            let turns = 1 + self.random.below(3);
            for _ in 0..turns {
                if self.random.percent(25) {
                    self.goes_back();
                }
                if self.random.percent(12) {
                    self.compacts_by_itself();
                }
                self.a_turn();
                if self.is_ours && self.forks > 0 && self.random.percent(6) {
                    self.forks_before();
                } else if self.is_ours && self.forks > 0 && self.random.percent(6) {
                    self.forks(None);
                }
                if self.random.percent(25) {
                    self.something_ends();
                }
            }
            if self.random.percent(12) {
                self.goes_back();
            }
            if self.random.percent(30) {
                self.dies();
            }
        }
        self.ends()
    }

    /// The agent ends, and another goes on with its thread.
    pub(super) fn next_life(&mut self, is_ours: bool) {
        self.running.clear();
        self.lives.push(Life {
            is_ours: self.is_ours,
            happens: std::mem::take(&mut self.happens),
        });
        self.is_ours = is_ours;
    }

    pub(super) fn ends(mut self) -> Plan {
        self.next_life(true);
        Plan {
            thread: self.thread,
            lives: self.lives,
            want: self.want,
            extras: self.extras,
        }
    }

    fn frame(&self, method: &str, mut params: Value) -> Value {
        params["threadId"] = json!(self.thread);
        json!({ "method": method, "params": params })
    }

    fn add(&mut self, rows: Vec<Value>, frames: Vec<Value>) -> &mut Happens {
        self.happens.push_back(Happens {
            rows,
            frames,
            turn: self.turn,
            wants: self.want.len(),
            writes: self.writes.clone(),
            ..Happens::default()
        });
        self.happens.back_mut().unwrap()
    }

    /// Between two things that happen.
    fn meanwhile(&mut self) {
        if self.random.percent(12) {
            self.something_ends();
        }
        if self.runs && self.forks > 0 && self.is_ours && self.random.percent(3) {
            self.forks(None);
        }
    }

    fn want(&mut self, kind: &'static str, id: &str, says: &str) -> &mut Want {
        self.want.push(Want {
            item: (kind, id.to_owned(), says.to_owned()),
            turn: self.turn,
            only_in_file: false,
            steered: false,
        });
        if let Some(last) = self.happens.back_mut() {
            last.wants = self.want.len();
        }
        self.want.last_mut().unwrap()
    }

    fn turn_id(&self, turn: usize) -> String {
        format!("{}-turn-{turn}", self.thread)
    }

    fn call_id(&mut self) -> String {
        self.calls += 1;
        match self.kind.ids {
            Ids::Own => format!("call_{}x{}x{}", self.thread, self.turn, self.calls),
            Ids::Counted => format!("call_{}", self.calls - 1),
            Ids::Same => "call_0".into(),
        }
    }

    fn has_items(&self) -> bool {
        self.kind.version == Version::Items
    }

    /// What the last thing that happened left to be taken in later.
    fn extra(&mut self, kind: &'static str, id: &str, says: &str, at: Option<(usize, usize)>) {
        self.extras.push(Extra {
            item: (kind, id.to_owned(), says.to_owned()),
            turn: self.turn,
            at,
        });
    }

    /// The user says `text`, from Workspacer or in the terminal. Codex takes it
    /// `after` more things happened.
    fn user(&mut self, text: &str, after: impl FnOnce(&mut Self)) {
        let here = self.is_ours && (self.kind.headless || self.random.percent(50));
        let prompt = Prompt::from(text);
        let id = format!("user-{}-{}", self.thread, self.want.len() * 100 + self.turn);
        if here {
            self.waits.push((prompt.uuid.clone(), text.to_owned()));
            self.add(Vec::new(), Vec::new()).sent = Some(prompt.clone());
        }
        after(self);
        let client = here.then(|| prompt.uuid.clone());
        let content = json!([{ "type": "text", "text": text }]);
        let mut told = json!({ "type": "userMessage", "id": id, "content": content });
        let mut item = json!({ "type": "UserMessage", "id": id, "content": content });
        let mut said = json!({ "type": "user_message", "message": text });
        if let Some(client) = &client {
            item["client_id"] = json!(client);
            if self.kind.version > Version::Nameless {
                told["clientId"] = json!(client);
                said["client_id"] = json!(client);
            }
        }
        let turn = self.turn_id(self.turn);
        let params = json!({ "turnId": turn, "item": told });
        let rows = match self.has_items() {
            true => vec![event(
                json!({ "type": "item_completed", "turn_id": turn, "item": item }),
            )],
            false => vec![message("user", None, text), event(said)],
        };
        let frames = ["item/started", "item/completed"];
        let frames = frames.map(|method| self.frame(method, params.clone()));
        self.waits.clear();
        self.add(rows, frames.to_vec());
        // Without an id of its own, one that only the file has is named by its
        // place there.
        let id = client.unwrap_or(match self.kind.version {
            Version::Named => "?".into(),
            _ => id,
        });
        self.want("user", &id, text);
    }

    fn begins_call(&mut self, id: &str, command: &str) {
        let arguments = json!({ "cmd": command }).to_string();
        let item = json!({ "type": "commandExecution", "id": id, "command": command, "status": "inProgress" });
        let params = json!({ "turnId": self.turn_id(self.turn), "item": item });
        let frames = vec![self.frame("item/started", params)];
        self.add(
            vec![response(
                json!({ "type": "function_call", "name": "exec_command", "call_id": id, "arguments": arguments }),
            )],
            frames,
        );
        self.want("call", id, command);
    }

    /// The item of a command that ended, and how a driver is told.
    fn ended(&self, turn: usize, id: &str, command: &str) -> (Value, Value) {
        let (output, turn) = (format!("out of {command}"), self.turn_id(turn));
        let ran = json!({ "type": "CommandExecution", "id": id, "command": ["bash", "-lc", command],
            "status": "completed", "aggregated_output": output, "exit_code": 0 });
        let told = json!({ "type": "commandExecution", "id": id, "command": command, "status": "completed",
            "aggregatedOutput": output, "exitCode": 0 });
        let params = json!({ "turnId": turn, "item": told });
        (
            event(json!({ "type": "item_completed", "turn_id": turn, "item": ran })),
            self.frame("item/completed", params),
        )
    }

    fn a_command(&self) -> String {
        format!("echo {}/{}/{}", self.thread, self.turn, self.want.len())
    }

    /// Calls that are made at once, and end in any order.
    pub(super) fn calls(&mut self, several: usize) {
        // Codex mixes up two of one id. An old one has nothing of the order
        // that they ended in.
        let several = match self.kind.ids {
            Ids::Same => 1,
            _ if !self.has_items() => 1,
            _ => several,
        };
        let calls: Vec<_> = (0..several)
            .map(|_| {
                let (id, command) = (self.call_id(), self.a_command());
                self.begins_call(&id, &command);
                (id, command)
            })
            .collect();
        let says = |command: &str| {
            format!("Chunk ID: 1e621f\nWall time: 0.0100 seconds\nProcess exited with code 0\nOutput:\nout of {command}")
        };
        let mut left = calls.clone();
        // Codex may write an output before the item of its call.
        let early = several == 1 && self.random.percent(10);
        while !left.is_empty() {
            self.meanwhile();
            let (id, command) = left.remove(self.random.below(left.len()));
            let (item, frame) = self.ended(self.turn, &id, &command);
            if !self.has_items() {
                self.add(vec![output(&id, &says(&command))], vec![frame]);
                self.want("result", &id, &format!("out of {command}"));
                continue;
            }
            if early {
                self.add(vec![output(&id, &says(&command))], Vec::new());
                self.want("result", &id, &format!("out of {command}"));
            }
            self.add(vec![item], vec![frame]);
            if !early {
                self.want("result", &id, &format!("out of {command}"));
            }
        }
        let is_written = early || !self.has_items();
        for (id, command) in calls.into_iter().filter(|_| !is_written) {
            self.add(vec![output(&id, &says(&command))], Vec::new());
        }
    }

    /// One that the model does not wait for.
    pub(super) fn background_call(&mut self) {
        // An old rollout does not say when it ends.
        if !self.has_items() {
            return self.calls(1);
        }
        let (id, command) = (self.call_id(), self.a_command());
        self.begins_call(&id, &command);
        let says = "Chunk ID: 1e621f\nWall time: 1.0000 seconds\nProcess running with session ID 7\nOutput:\n";
        self.add(vec![output(&id, says)], Vec::new());
        self.running.push(Running {
            id,
            command,
            turn: self.turn,
            is_over: false,
        });
    }

    /// One of the commands ends that nobody waits for any more.
    pub(super) fn something_ends(&mut self) {
        if self.running.is_empty() {
            return;
        }
        let ran = self.running.remove(self.random.below(self.running.len()));
        let (item, frame) = self.ended(ran.turn, &ran.id, &ran.command);
        self.add(vec![item], vec![frame]);
        if !ran.is_over {
            self.want("result", &ran.id, &format!("out of {}", ran.command));
        }
    }

    /// A call that Codex tells no driver of.
    pub(super) fn unheard_call(&mut self) {
        let id = self.call_id();
        let path = format!("/{}/{}/{}.png", self.thread, self.turn, self.want.len());
        let says = format!("no {path}");
        let arguments = json!({ "path": path }).to_string();
        self.add(
            vec![response(
                json!({ "type": "function_call", "name": "view_image", "call_id": id, "arguments": arguments }),
            )],
            Vec::new(),
        );
        self.want("call", &id, &path).only_in_file = true;
        self.meanwhile();
        self.add(vec![output(&id, &says)], Vec::new());
        self.want("result", &id, &says).only_in_file = true;
    }

    fn piece(&mut self, id: &str, piece: &str) {
        let params = json!({ "turnId": self.turn_id(self.turn), "itemId": id, "delta": piece });
        let frames = vec![self.frame("item/agentMessage/delta", params)];
        self.writes.as_mut().unwrap().said += piece;
        self.add(Vec::new(), frames);
        self.meanwhile();
    }

    /// An answer that is broken off.
    pub(super) fn begins_to_say(&mut self) {
        let id = format!("msg_{}x{}x{}", self.thread, self.turn, self.happens.len());
        let item = json!({ "type": "agentMessage", "id": id, "text": "" });
        let item = json!({ "turnId": self.turn_id(self.turn), "item": item });
        let frames = vec![self.frame("item/started", item)];
        self.writes(&id);
        self.add(Vec::new(), frames);
        self.piece(&id, &format!("{id} begins"));
        self.gives_up();
    }

    pub(super) fn says(&mut self, pieces: usize) {
        let id = format!("msg_{}x{}x{}", self.thread, self.turn, self.happens.len());
        let pieces: Vec<_> = (0..pieces)
            .map(|nth| format!("{id} word {nth}. "))
            .collect();
        let turn = self.turn_id(self.turn);
        let item = |text: &str| json!({ "turnId": turn, "item": { "type": "agentMessage", "id": id, "text": text } });
        let whole = pieces.concat();
        let (begins, ends) = (item(""), item(&whole));
        self.writes(&id);
        let frames = vec![self.frame("item/started", begins)];
        self.add(Vec::new(), frames);
        // The connection to the model fails, and Codex asks it again.
        let fails = self
            .random
            .percent(8)
            .then(|| self.random.below(pieces.len()));
        for (nth, piece) in pieces.iter().enumerate() {
            self.piece(&id, piece);
            if fails == Some(nth) {
                return self.gives_up();
            }
        }
        let content = json!([{ "type": "Text", "text": whole }]);
        let said = json!({ "type": "AgentMessage", "id": id, "content": content });
        let told = match self.has_items() {
            true => json!({ "type": "item_completed", "turn_id": turn, "item": said }),
            false => json!({ "type": "agent_message", "message": whole }),
        };
        let has_id = self.kind.version > Version::Nameless;
        let rows = vec![
            event(told),
            message("assistant", has_id.then_some(&id), &whole),
        ];
        self.writes = None;
        let frames = vec![self.frame("item/completed", ends)];
        self.add(rows, frames);
        self.want("text", &id, &whole);
    }

    fn writes(&mut self, id: &str) {
        self.writes = Some(Writes {
            id: id.to_owned(),
            said: String::new(),
            from: self.want.len(),
        });
    }

    /// What was being written never is to be whole.
    fn gives_up(&mut self) {
        if let Some(Writes { id, said, from }) = self.writes.take() {
            self.extra("text", &id, &said, Some((from, self.want.len())));
        }
    }

    pub(super) fn compacts(&mut self) {
        let turn = self.turn_id(self.turn);
        let id = format!("compact-{}", self.happens.len());
        let item = json!({ "type": "contextCompaction", "id": id });
        let params = json!({ "turnId": turn, "item": item });
        let mut frames = Vec::new();
        if self.kind.version > Version::Nameless {
            frames.push(self.frame("item/started", params.clone()));
            self.add(Vec::new(), std::mem::take(&mut frames));
            frames.push(self.frame("item/completed", params));
        }
        if self.kind.version < Version::Items || self.random.percent(50) {
            frames.push(self.frame("thread/compacted", json!({ "turnId": turn })));
        }
        let mut rows =
            vec![json!({ "type": "compacted", "payload": { "message": "it was about this" } })];
        rows.push(match self.has_items() {
            true => event(json!({ "type": "item_completed", "turn_id": turn,
                "item": { "type": "ContextCompaction", "id": id } })),
            false => event(json!({ "type": "context_compacted" })),
        });
        self.add(rows, Vec::new());
        self.want("compaction", "", "");
        self.add(Vec::new(), frames);
    }

    fn begins_turn(&mut self) {
        let turn = self.turn_id(self.turn);
        let frames = vec![self.frame("turn/started", json!({ "turn": { "id": turn } }))];
        self.runs = true;
        self.add(
            vec![event(json!({ "type": "task_started", "turn_id": turn }))],
            frames,
        );
    }

    fn ends_turn(&mut self, rows: Vec<Value>, status: &str) {
        let turn = self.turn_id(self.turn);
        let turn = json!({ "turn": { "id": turn, "status": status } });
        let frames = vec![self.frame("turn/completed", turn)];
        self.runs = false;
        self.add(rows, frames).ends = true;
    }

    /// The user compacts the conversation: that is a turn.
    pub(super) fn compacts_by_itself(&mut self) {
        self.turn += 1;
        self.begins_turn();
        self.compacts();
        self.completes();
    }

    /// The user's message begins a turn.
    pub(super) fn asks(&mut self, text: &str) {
        self.turn += 1;
        if self.kind.ids == Ids::Counted {
            self.calls = 0;
        }
        self.user(text, Self::begins_turn);
    }

    /// The user says more, which is taken after so many calls.
    pub(super) fn steers(&mut self, text: &str, calls: usize) {
        self.user(text, |it| (0..calls).for_each(|_| it.calls(1)));
        self.want.last_mut().unwrap().steered = true;
    }

    pub(super) fn completes(&mut self) {
        let turn = self.turn_id(self.turn);
        let ends = event(json!({ "type": "task_complete", "turn_id": turn }));
        self.ends_turn(vec![ends], "completed");
    }

    fn a_turn(&mut self) {
        let text = match self.random.percent(15) {
            true => "go on".to_owned(),
            false => format!("say {}/{}", self.thread, self.turn + 1),
        };
        self.asks(&text);
        let long = self.random.percent(3);
        let things = if long { 110 } else { self.random.below(6) };
        let interrupted = self.random.percent(15);
        for nth in 0..things {
            self.meanwhile();
            match self.random.below(if long { 200 } else { 13 }) {
                0 | 1 => self.unheard_call(),
                2 => {
                    let pieces = 1 + self.random.below(4);
                    self.says(pieces);
                }
                3 => {
                    let text = match self.random.percent(25) {
                        true => "go on".to_owned(),
                        false => format!("steer {}/{}/{nth}", self.thread, self.turn),
                    };
                    let calls = self.random.below(3);
                    self.steers(&text, calls);
                }
                4 => self.calls(3),
                // One in the background and another of its id are mixed up.
                5 | 6 if self.has_items() && self.kind.ids != Ids::Same => self.background_call(),
                7 if self.random.percent(40) => self.compacts(),
                _ => self.calls(1),
            }
        }
        if interrupted {
            return self.is_interrupted();
        }
        if self.random.percent(90) {
            let pieces = 1 + self.random.below(8);
            self.says(pieces);
        }
        self.completes();
    }

    pub(super) fn is_interrupted(&mut self) {
        let turn = &self.turn_id(self.turn);
        if self.random.percent(25) {
            // In the middle of an answer.
            self.begins_to_say();
            return self.ends_turn(aborted(turn), "interrupted");
        }
        let several = match self.kind.ids {
            Ids::Same => 1,
            _ => 1 + self.random.below(2),
        };
        let calls: Vec<_> = (0..several)
            .map(|_| {
                let (id, command) = (self.call_id(), self.a_command());
                self.begins_call(&id, &command);
                (id, command)
            })
            .collect();
        for (id, command) in calls {
            let says = format!("aborted by user after {}.0s", self.want.len());
            self.add(vec![output(&id, &says)], Vec::new());
            self.want("result", &id, &says);
            if self.has_items() {
                self.running.push(Running {
                    id,
                    command,
                    turn: self.turn,
                    is_over: true,
                });
            }
        }
        self.ends_turn(aborted(turn), "interrupted");
    }

    /// The thread goes back to before one of its turns.
    fn goes_back(&mut self) {
        let mut turns: Vec<usize> = self.want.iter().map(|want| want.turn).collect();
        turns.sort_unstable();
        turns.dedup();
        if !turns.is_empty() {
            let turn = turns[self.random.below(turns.len())];
            self.goes_back_to(turn);
        }
    }

    pub(super) fn goes_back_to(&mut self, turn: usize) {
        // Only such turns count for an old Codex as one with a message.
        let sent = |want: &&Want| want.item.0 == "user";
        let with_message: Vec<_> = self
            .want
            .iter()
            .filter(sent)
            .map(|want| want.turn)
            .collect();
        let is_old = self.kind.version < Version::Items;
        // It is not of this thread, or the driver of an old one cannot.
        if !with_message.contains(&turn) || is_old && self.is_ours {
            return;
        }
        let Some(from) = self.want.iter().position(|want| want.turn == turn) else {
            return;
        };
        let dropped = self.want.split_off(from);
        let message = dropped.iter().find(|want| want.item.0 == "user");
        let message = message.map(|want| want.item.1.clone());
        // A fork made in its first turn has the end of that from its source.
        let mut turns: Vec<usize> = with_message.into_iter().filter(|of| *of >= turn).collect();
        turns.dedup();
        let mut dropped: Vec<Shown> = dropped.into_iter().map(|want| want.item).collect();
        // A message that the file never had stays, wherever that is.
        self.extras.retain_mut(|extra| {
            extra.at = None;
            let stays = extra.turn < turn || extra.item.0 == "user";
            if !stays {
                dropped.push(extra.item.clone());
            }
            stays
        });
        self.running.retain(|ran| ran.turn < turn);
        let ours = self.is_ours && self.random.percent(75);
        self.turn += 1;
        self.add(Vec::new(), Vec::new()).does = Does::Back {
            turn,
            message,
            ours,
            turns: turns.len(),
            dropped,
        };
    }

    /// Workspacer forks the thread before one of its messages.
    pub(super) fn forks_before(&mut self) {
        let sent = self.want.iter().enumerate();
        let sent = sent.filter(|(_, want)| want.item.0 == "user" && !want.steered);
        let sent: Vec<_> = sent.map(|(at, want)| (at, want.clone())).collect();
        if sent.len() < 2 || self.kind.version < Version::Named {
            return;
        }
        let (at, want) = &sent[1 + self.random.below(sent.len() - 1)];
        let is_first = self.want.iter().position(|of| of.turn == want.turn) == Some(*at);
        if is_first && want.item.1 != "?" {
            self.forks(Some((*at, want.turn, want.item.1.clone())));
        }
    }

    /// Workspacer forks the thread as it is, or `before` a message.
    pub(super) fn forks(&mut self, before: Option<(usize, usize, String)>) {
        if self.forks == 0 {
            return;
        }
        self.forks -= 1;
        // One can only go to before a message that is there.
        let late = before.is_none() && self.random.percent(40);
        let thread = format!("{}f{}", self.thread, self.forks);
        let mut extras = self.extras.clone();
        let extra = |kind, (id, says): (String, String)| Extra {
            item: (kind, id, says),
            turn: self.turn,
            at: None,
        };
        extras.extend(
            self.writes
                .clone()
                .map(|writes| extra("text", (writes.id, writes.said))),
        );
        extras.extend(self.waits.iter().cloned().map(|sent| extra("user", sent)));
        let mut want = self.want.clone();
        if let Some((at, turn, _)) = &before {
            want.truncate(*at);
            extras.retain(|extra| extra.turn < *turn);
        }
        let runs = self.runs.then(|| self.turn_id(self.turn));
        let fork = Script {
            thread,
            lives: Vec::new(),
            happens: VecDeque::new(),
            want,
            extras,
            turn: self.turn,
            runs: false,
            calls: 0,
            running: Vec::new(),
            writes: None,
            waits: Vec::new(),
            is_ours: true,
            forks: self.forks,
            kind: self.kind,
            random: &mut *self.random,
        };
        let fork = Box::new(fork.plan());
        // It is made as the last thing happens, or before the next.
        let last = self.happens.back_mut().expect("its turn runs");
        last.does = Does::Forks {
            before: before.map(|(_, turn, message)| (turn, message)),
            fork,
            runs,
            late,
        };
    }

    /// Codex and the engine are killed somewhere in this life.
    pub(super) fn dies(&mut self) {
        let at = 1 + self.random.below(self.happens.len());
        let is_back = |now: &Happens| matches!(now.does, Does::Back { .. });
        if self.happens.iter().skip(at).any(is_back) {
            // What came of that cannot be undone here.
            return;
        }
        self.happens.truncate(at);
        let last = self.happens.back().expect("one is left");
        let (turn, wants) = (last.turn, last.wants);
        let under_way = self.want.split_off(wants);
        let writes = last.writes.clone();
        // What was heard of by then.
        let sent: Vec<_> = self
            .happens
            .iter()
            .filter_map(|now| now.sent.clone())
            .collect();
        self.extras
            .retain(|extra| extra.at.is_none_or(|(_, to)| to <= wants));
        self.turn = turn;
        self.runs = false;
        self.writes = writes;
        self.gives_up();
        for want in under_way.into_iter().filter(|want| want.item.0 == "user") {
            if sent.iter().any(|sent| sent.uuid == want.item.1) {
                self.extra("user", &want.item.1, &want.item.2, None);
            }
        }
        self.waits.clear();
        self.turn = turn;
    }
}
