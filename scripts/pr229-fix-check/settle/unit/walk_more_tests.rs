//! A Claude session goes through several transcripts (`/clear`, `/resume`, an
//! older engine, the plain CLI), in any order. Whatever happened, its chat has
//! what was said in each of them once, in the order it was said.

use std::path::PathBuf;
use std::time::Instant;

use super::super::import::tests::{said, Transcript};
use super::super::saving::tests::{engine, file, LONG};
use super::super::ConversationStore;
use super::terminal_tests::terminal;
use super::*;
use crate::session::state::all_but;
use crate::session::{SessionMode, SessionStore};

/// Numbers that look random, and are the same each time.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const EQUAL: usize = 1;
const BRANCH: usize = 2;
const ERRORS: usize = 4;
const LOST: usize = 8;
const REWIND: usize = 16;
const TOOLS: usize = 32;
const SEVERAL: usize = 64;
const COMPACT: usize = 128;
const TORN: usize = 256;
const UNSAVED: usize = 512;

fn setting(name: &str, or: usize) -> usize {
    std::env::var(name).ok().and_then(|n| n.parse().ok()).unwrap_or(or)
}

struct Walk {
    more: usize,
    away: Vec<usize>,
    /// The user's messages of each file: what each followed.
    followed: Vec<(usize, Option<String>)>,
    rewound: bool,
    /// Where they are, and an empty one to begin each with.
    folder: Transcript,
    dice: Dice,
    chats: PathBuf,
    engine: (SessionStore, ConversationStore),
    /// The session's transcripts, its own first, and whether each was written.
    files: Vec<(Transcript, bool)>,
    /// The one the session is in, by its place in `files`.
    now: usize,
    /// The one that has words the chat may not have read yet.
    unread: Option<usize>,
    said: Vec<String>,
    what: Vec<String>,
}

impl Walk {
    fn path(&self, at: usize) -> String {
        self.files[at].0.path.to_str().unwrap().to_owned()
    }

    fn goes_on_in(&mut self, at: usize) {
        self.now = at;
        let path = self.path(at);
        self.engine
            .0
            .edit_state("s", |state| state.goes_on_in(&path));
    }

    async fn says(&mut self, at: usize) {
        if self.unread.is_some_and(|unread| unread != at) && self.more & SEVERAL == 0 {
            self.reads().await;
        }
        let (words, rows) = (self.said.len(), 10 * self.said.len());
        let (file, written) = &mut self.files[at];
        if !std::mem::replace(written, true) {
            std::fs::write(&file.path, "").unwrap();
        }
        file.rows = rows;
        if self.more & REWIND != 0 && self.dice.below(4) == 0 {
            let here: Vec<_> = self.followed.iter().filter(|(of, _)| *of == at).collect();
            if !here.is_empty() {
                let back = &here[self.dice.below(here.len())].1;
                // To the very first is a tree of its own, which takes nothing back.
                if back.is_some() {
                    file.tip = back.clone();
                    self.rewound = true;
                }
            }
        }
        self.followed.push((at, file.tip.clone()));
        let same = self.more & EQUAL != 0 && self.dice.below(2) == 0;
        let (ask, answer) = match same {
            true => ("go on".to_owned(), "sure".to_owned()),
            false => (format!("ask {words}"), format!("answer {words}")),
        };
        file.says(&format!("u{words}"), &ask);
        self.said.push(format!("> {ask}"));
        if self.more & COMPACT != 0 && self.dice.below(6) == 0 {
            let after = file.tip.take();
            file.row(&format!("b{words}"), serde_json::json!({"type": "system", "subtype": "compact_boundary", "content": "Conversation compacted", "logicalParentUuid": after, "compactMetadata": {"trigger": "manual", "preTokens": 9000}}));
            self.said.push("compacted".into());
        }
        if self.more & TOOLS != 0 && self.dice.below(2) == 0 {
            let id = format!("toolu_{words}");
            file.calls(&id);
            file.answers(&id);
            self.said.push(format!("call {id}"));
            self.said.push(format!("out of {id}"));
        }
        if self.more & ERRORS != 0 && self.dice.below(3) == 0 {
            file.row(&format!("e{words}"), serde_json::json!({"type": "assistant", "isApiErrorMessage": true, "message": {"id": format!("x{words}"), "role": "assistant", "model": "<synthetic>", "content": [{"type": "text", "text": "API Error: 529 overloaded"}]}}));
            self.said.push("ERROR".into());
        } else {
            file.replies(&format!("a{words}"), &answer);
            self.said.push(answer);
        }
        if self.more & TORN != 0 && self.dice.below(4) == 0 {
            // The tailer finds the last row half written.
            let path = file.path.clone();
            let whole = std::fs::read(&path).unwrap();
            let last = whole[..whole.len() - 1].iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
            let cut = last + 1 + self.dice.below(whole.len() - last - 2);
            std::fs::write(&path, &whole[..cut]).unwrap();
            let (store, conv) = &self.engine;
            let _ = tail_catching_up(store, conv, "s", &self.path(self.now), Instant::now() + LONG).await;
            std::fs::write(&path, &whole).unwrap();
        }
        self.unread = Some(at);
    }

    /// The tailer comes by.
    async fn reads(&mut self) {
        let (store, conv) = &self.engine;
        let until = Instant::now() + LONG;
        let read = tail_catching_up(store, conv, "s", &self.path(self.now), until).await;
        let nothing_there = self.files.iter().all(|(file, _)| !file.path.exists());
        assert!(read.is_ok() || nothing_there, "{read:?} {:?}", self.what);
        self.is_whole();
    }

    fn is_whole(&mut self) {
        assert!(self.engine.1.flush_chats(LONG));
        self.unread = None;
        // Where the order is not told by this, the end is looked at alone.
        if self.more & (LOST | SEVERAL | REWIND) == 0 {
            assert_eq!(told(&self.engine.1), self.said, "{:?}", self.what);
        }
    }

    /// Killed, and started again with what it kept.
    fn killed(&mut self) {
        let state = self.engine.0.get("s").unwrap();
        if self.more & UNSAVED != 0 && self.dice.below(2) == 0 {
            self.engine.1.close_chats_as_killed();
        }
        self.engine = terminal(&self.chats);
        self.engine.0.edit_state("s", |now| *now = state);
    }

    /// Nobody runs it, and somebody opens it.
    async fn is_read_stopped(&mut self) {
        self.killed();
        self.engine = (self.engine.0.clone(), engine(&self.chats));
        let (store, conv) = &self.engine;
        store.edit_state("s", |state| state.mode = SessionMode::Stopped);
        let db = crate::store::Db::open(self.chats.with_extension("state")).unwrap();
        let brought = crate::daemon::chat_import::bring_up_whole(conv, &db, "s", store.get("s"));
        brought.await.unwrap();
        self.is_whole();
        self.engine
            .0
            .edit_state("s", |state| state.mode = SessionMode::Input);
    }

    /// One that the session is not in, and that can be found.
    fn another(&mut self) -> Option<usize> {
        let at = self.dice.below(self.files.len());
        let (file, written) = &self.files[at];
        (at != self.now && *written && file.path.exists()).then_some(at)
    }

    /// A file is moved away, or is back.
    fn comes_or_goes(&mut self) {
        if !self.away.is_empty() && self.dice.below(2) == 0 {
            let at = self.away.remove(self.dice.below(self.away.len()));
            self.what.push(format!("back {at}"));
            let path = self.files[at].0.path.clone();
            std::fs::rename(path.with_extension("away"), &path).unwrap();
        } else if let Some(at) = self.another() {
            self.what.push(format!("away {at}"));
            let path = self.files[at].0.path.clone();
            std::fs::rename(&path, path.with_extension("away")).unwrap();
            self.away.push(at);
        }
    }

    /// The chat is what an import of the same files into an empty store is.
    async fn is_as_imported(&mut self) -> Result<(), String> {
        while let Some(at) = self.away.pop() {
            let path = self.files[at].0.path.clone();
            std::fs::rename(path.with_extension("away"), &path).unwrap();
        }
        self.reads().await;
        self.is_read_stopped().await;
        let (store, conv) = &self.engine;
        let had = told(conv);
        let db = crate::store::Db::open(self.chats.with_extension("state")).unwrap();
        let anew = engine(&file());
        let mut state = store.get("s").unwrap();
        state.mode = SessionMode::Stopped;
        crate::daemon::chat_import::bring_up_whole(&anew, &db, "s", Some(state)).await.unwrap();
        let wants = told(&anew);
        let sorted = |items: &[String]| { let mut items = items.to_vec(); items.sort(); items };
        if sorted(&had) != sorted(&wants) {
            let count = |items: &[String], it: &String| items.iter().filter(|i| *i == it).count();
            let more: Vec<_> = had.iter().filter(|it| count(&had, it) > count(&wants, it)).collect();
            let less: Vec<_> = wants.iter().filter(|it| count(&had, it) < count(&wants, it)).collect();
            return Err(format!("more {more:?}, less {less:?}\n{:?}\nhas   {had:?}\nwants {wants:?}", self.what));
        }
        if self.more & (EQUAL | ERRORS | COMPACT) == 0 {
            for (at, (one, _)) in self.files.iter().enumerate().filter(|(_, (one, _))| one.path.exists()) {
                let alone = engine(&file());
                one.import(&alone, "s");
                let alone: Vec<_> = told(&alone).into_iter().filter(|it| had.contains(it)).collect();
                let here: Vec<_> = had.iter().filter(|it| alone.contains(it)).cloned().collect();
                if here != alone {
                    return Err(format!("file {at} out of order: {:?}\nhas  {here:?}\nfile {alone:?}", self.what));
                }
            }
        }
        if self.more & (LOST | SEVERAL | REWIND | BRANCH) == 0 && had != self.said {
            return Err(format!("{:?}\nhas  {had:?}\nsaid {:?}", self.what, self.said));
        }
        Ok(())
    }

    async fn step(&mut self) {
        if self.more & LOST != 0 && self.dice.below(5) == 0 {
            self.comes_or_goes();
        }
        if self.more & BRANCH != 0 && self.dice.below(8) == 0 && self.files[self.now].0.path.exists() && self.files[self.now].1 {
            self.what.push(format!("branch of {}", self.now));
            let next = self.files[self.now].0.copied(&format!("c{}.jsonl", self.files.len()));
            self.files.push((next, true));
            self.goes_on_in(self.files.len() - 1);
        }
        let what = self.dice.below(12);
        self.what.push(format!("{what} in {}", self.now));
        match what {
            0..=2 => self.says(self.now).await,
            3 | 4 => {
                let mut next = self.folder.copied(&format!("c{}.jsonl", self.files.len()));
                // Written with its first words, or with what the command said.
                let written = self.dice.below(2) == 0;
                next.tip = None;
                match written {
                    true => std::fs::write(&next.path, "{\"type\":\"mode\"}\n").unwrap(),
                    false => std::fs::remove_file(&next.path).unwrap(),
                }
                next.tip = None;
                self.files.push((next, written));
                self.goes_on_in(self.files.len() - 1);
            }
            5 | 6 => {
                if let Some(back) = self.another() {
                    self.goes_on_in(back);
                }
            }
            7 => {
                if let Some(other) = self.another() {
                    self.says(other).await;
                }
            }
            8 => self.killed(),
            // An older engine knows the first one alone.
            9 if self.files[0].1 && self.files[0].0.path.exists() => {
                self.says(0).await;
                let (path, in_the_row) = (self.path(0), self.dice.below(2) == 0);
                self.killed();
                if in_the_row {
                    self.engine.0.edit_state("s", |state| {
                        // The row has them all.
                        let all = state.transcripts().cloned().collect();
                        state.earlier_transcripts = all_but(all, Some(&path));
                        state.transcript_path = Some(path);
                    });
                    self.now = 0;
                }
            }
            10 => self.is_read_stopped().await,
            _ => {
                // Gone for a while.
                if let Some(lost) = self.another().filter(|lost| self.unread != Some(*lost)) {
                    let path = self.files[lost].0.path.clone();
                    let away = path.with_extension("away");
                    std::fs::rename(&path, &away).unwrap();
                    self.reads().await;
                    self.killed();
                    self.reads().await;
                    std::fs::rename(&away, &path).unwrap();
                }
            }
        }
        if self.dice.below(3) > 0 {
            self.reads().await;
        }
    }
}

/// What the chat says; an error without its mark.
fn told(conv: &ConversationStore) -> Vec<String> {
    let all = said(conv, "s").into_iter();
    all.map(|it| if it.contains("529") { "ERROR".into() } else { it }).collect()
}

async fn walk(seed: u64, more: usize, steps: usize) -> Result<(), String> {
    let folder = Transcript::new();
    crate::session::transcript::allow_root(folder.path.parent().unwrap().to_path_buf());
    let own = folder.copied("s.jsonl");
    std::fs::remove_file(&own.path).unwrap();
    let chats = file();
    let mut walk = Walk {
        more,
        away: Vec::new(),
        followed: Vec::new(),
        rewound: false,
        folder,
        dice: Dice((seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        engine: terminal(&chats),
        chats: chats.to_path_buf(),
        files: vec![(own, false)],
        now: 0,
        unread: None,
        said: Vec::new(),
        what: vec![format!("seed {seed}")],
    };
    walk.goes_on_in(0);
    for _ in 0..steps {
        walk.step().await;
    }
    walk.is_as_imported().await
}

#[test]
fn walks_with_more_in_them() {
    let (more, from, count, steps) = (setting("WKS_MORE", 0), setting("WKS_WALK_FROM", 1), setting("WKS_WALK_COUNT", 20), setting("WKS_WALK_STEPS", 40));
    let wrong = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let wrong = &wrong;
            scope.spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                for seed in (from..from + count).filter(|seed| seed % 4 == worker) {
                    let walked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(walk(seed as u64, more, steps))));
                    let why = match walked {
                        Ok(Ok(())) => continue,
                        Ok(Err(why)) => why,
                        Err(why) => why.downcast_ref::<String>().cloned().unwrap_or_else(|| "a panic".into()),
                    };
                    wrong.lock().unwrap().push((why.len(), format!("seed {seed}: {why}")));
                }
            });
        }
    });
    let mut wrong = wrong.into_inner().unwrap();
    wrong.sort();
    assert!(wrong.is_empty(), "{} of {count} sessions: {}\nseeds {:?}", wrong.len(), wrong[0].1, wrong.iter().take(12).map(|(_, why)| why.split(':').next().unwrap()).collect::<Vec<_>>());
}

fn fill(file: &mut Transcript, name: &str, turns: usize, size: usize) {
    use std::io::Write;
    let out = "x".repeat(size);
    let mut to = std::io::BufWriter::new(std::fs::File::options().append(true).open(&file.path).unwrap());
    for n in 0..turns {
        let mut row = |uuid: String, kind: &str, message: serde_json::Value| {
            let row = serde_json::json!({"type": kind, "uuid": uuid, "parentUuid": file.tip, "isSidechain": false, "timestamp": format!("2026-01-01T{:02}:{:02}:{:02}.000Z", file.rows / 3600 % 24, file.rows / 60 % 60, file.rows % 60), "message": message});
            writeln!(to, "{row}").unwrap();
            file.tip = Some(uuid);
            file.rows += 1;
        };
        row(format!("u{name}-{n}"), "user", serde_json::json!({"role": "user", "content": format!("ask {name} {n}")}));
        row(format!("c{name}-{n}"), "assistant", serde_json::json!({"id": format!("m{name}-{n}"), "role": "assistant", "content": [{"type": "tool_use", "id": format!("t{name}-{n}"), "name": "Bash", "input": {"command": "x"}}]}));
        row(format!("r{name}-{n}"), "user", serde_json::json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": format!("t{name}-{n}"), "content": out}]}));
        row(format!("a{name}-{n}"), "assistant", serde_json::json!({"id": format!("n{name}-{n}"), "role": "assistant", "content": [{"type": "text", "text": format!("answer {name} {n}")}]}));
    }
}

/// WKS_FILES=<files>x<turns of each>x<bytes of each result>
#[tokio::test]
async fn walks_speed() {
    let Ok(cases) = std::env::var("WKS_FILES") else { return };
    for case in cases.split(',') {
        let of: Vec<usize> = case.split('x').map(|n| n.parse().unwrap()).collect();
        let folder = Transcript::new();
        crate::session::transcript::allow_root(folder.path.parent().unwrap().to_path_buf());
        let chats = file();
        let (mut store, mut conv) = terminal(&chats);
        let mut files: Vec<Transcript> = Vec::new();
        for n in 0..of[0] {
            let mut next = folder.copied(&match n { 0 => "s.jsonl".to_owned(), n => format!("c{n}.jsonl") });
            next.rows = n * of[1] * 4;
            next.tip = None;
            fill(&mut next, &n.to_string(), of[1], of[2]);
            files.push(next);
        }
        let bytes: u64 = files.iter().map(|f| std::fs::metadata(&f.path).unwrap().len()).sum();
        for f in &files { let path = f.path.to_str().unwrap().to_owned(); store.edit_state("s", |state| state.goes_on_in(&path)); }
        let now = files.last().unwrap().path.to_str().unwrap().to_owned();
        let all = |store: SessionStore, conv: ConversationStore, now: String| async move {
            let (began, mut passes) = (Instant::now(), 0);
            // As the tailer does it: 250 ms of each 400.
            loop {
                let before = Instant::now();
                tail_catching_up(&store, &conv, "s", &now, before + CATCH_UP_BUDGET).await.unwrap();
                passes += 1;
                let tail = conv.tails.get("s");
                if tail.is_some_and(|tail| !tail.behind && tail.path == Path::new(&now) && tail.reading.is_of(Path::new(&now))) { break; }
            }
            (began.elapsed(), passes)
        };
        let first = all(store.clone(), conv.clone(), now.clone()).await;
        let began = Instant::now();
        for _ in 0..10 { tail_catching_up(&store, &conv, "s", &now, began + LONG).await.unwrap(); }
        let idle = began.elapsed() / 10;
        assert!(conv.flush_chats(LONG));
        // The engine starts anew: nothing is new.
        let state = store.get("s").unwrap();
        (store, conv) = terminal(&chats);
        store.edit_state("s", |now| *now = state);
        let again = all(store.clone(), conv.clone(), now.clone()).await;
        // Another of them grows by a turn, then this one, and so on.
        let mut turns = Vec::new();
        for k in 0..4 {
            let at = if k % 2 == 0 { 0 } else { of[0] - 1 };
            files[at].rows = of[0] * of[1] * 4 + k * 8;
            fill(&mut files[at], &format!("more{k}"), 1, 10);
            let t = all(store.clone(), conv.clone(), now.clone()).await;
            // `all` ends where the current one is read: ask once more.
            let more = all(store.clone(), conv.clone(), now.clone()).await;
            turns.push((t.0 + more.0, t.1 + more.1));
        }
        assert!(conv.flush_chats(LONG));
        let had = told(&conv).len();
        let db = crate::store::Db::open(chats.with_extension("state2")).unwrap();
        let anew = engine(&file());
        let mut state = store.get("s").unwrap();
        state.mode = SessionMode::Stopped;
        let began = Instant::now();
        crate::daemon::chat_import::bring_up_whole(&anew, &db, "s", Some(state.clone())).await.unwrap();
        let import = began.elapsed();
        let began = Instant::now();
        crate::daemon::chat_import::bring_up_whole(&anew, &db, "s", Some(state)).await.unwrap();
        println!("SPEED {case}: {} MB, first {first:?}, idle pass {idle:?}, engine anew {again:?}, a file grows by a turn {turns:?}, import {import:?}, asked again {:?}, items {had} of {}", bytes >> 20, began.elapsed(), told(&anew).len());
    }
}
