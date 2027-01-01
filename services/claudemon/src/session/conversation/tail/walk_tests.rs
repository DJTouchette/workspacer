//! A Claude session goes through several transcripts (`/clear`, `/resume`, an
//! older engine, the plain CLI), in any order. Whatever happened, its chat has
//! what was said in each of them once, in the order it was said.

use std::path::PathBuf;
use std::time::Instant;

use super::super::import::tests::{said, Transcript};
use super::super::saving::tests::{engine, file, LONG};
use super::super::search::tests::{index_all_for_good, search_differs};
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

fn answer(words: usize) -> String {
    match words % 4 {
        0 => format!("⚠️ Error: API Error: 400 answer {words}\n"),
        _ => format!("answer {words}"),
    }
}

struct Walk {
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
    /// The messages of each transcript that are in the chat: what each came
    /// after there, and its number.
    sent: Vec<Vec<(Option<String>, usize)>>,
    /// How many were sent at all.
    count: usize,
    what: Vec<String>,
    /// Only the transcripts say it, not in which order they were gone to.
    afresh: bool,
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
        if self.unread.is_some_and(|unread| unread != at) {
            self.reads().await;
        }
        let (words, rows) = (self.count, 10 * self.count);
        self.count += 1;
        let (file, written) = &mut self.files[at];
        if !std::mem::replace(written, true) {
            std::fs::write(&file.path, "").unwrap();
        }
        file.rows = rows;
        self.sent[at].push((file.tip.clone(), words));
        file.says(&format!("u{words}"), &format!("ask {words}"));
        self.said.push(format!("> ask {words}"));
        self.unread = Some(at);
        match words % 4 {
            0 => self.fails(at, words).await,
            _ => file.replies(&format!("a{words}"), &format!("answer {words}")),
        }
        self.said.push(answer(words));
    }

    /// The turn of `ask {words}` does. Somebody may see the row half written.
    async fn fails(&mut self, at: usize, words: usize) {
        let file = &mut self.files[at].0;
        let half = self.dice.below(2) == 0;
        let before = std::fs::read(&file.path).unwrap();
        file.fails(
            &format!("a{words}"),
            &format!("API Error: 400 answer {words}"),
        );
        if !half {
            return;
        }
        let (path, row) = (file.path.clone(), std::fs::read(&file.path).unwrap());
        let written = before.len() + self.dice.below(row.len() - before.len() - 1);
        std::fs::write(&path, &row[..written]).unwrap();
        match self.dice.below(3) {
            0 => self.reads().await,
            1 => self.is_read_stopped().await,
            _ => {
                self.reads().await;
                self.killed();
            }
        }
        std::fs::write(&path, row).unwrap();
        self.unread = Some(at);
    }

    /// Back to before a message in one of them, which takes back what came
    /// after that there, and nothing else. Then another one is sent.
    async fn rewinds(&mut self, at: usize) {
        // One that came after none in a file takes none back.
        let back = 1 + self.dice.below(3);
        let Some(first) = self.sent[at].len().checked_sub(back).filter(|at| *at > 0) else {
            return;
        };
        if self.unread.is_some_and(|unread| unread != at) {
            self.reads().await;
        }
        let gone = self.sent[at].split_off(first);
        self.files[at].0.tip = gone[0].0.clone();
        for (_, words) in gone {
            // Another one may be a branch that has it still.
            if (self.sent.iter().flatten()).any(|sent| sent.1 == words) {
                continue;
            }
            let of_it = [format!("> ask {words}"), answer(words)];
            self.said.retain(|said| !of_it.contains(said));
        }
        self.says(at).await;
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
        let chat = said(&self.engine.1, "s");
        if self.afresh {
            // One transcript after the other, each in order.
            for sent in &self.sent {
                let own = |said: &&String| {
                    let is_it = |words: usize| **said == format!("> ask {words}");
                    sent.iter().any(|sent| is_it(sent.1))
                };
                let asked: Vec<&String> = self.said.iter().filter(own).collect();
                let has: Vec<&String> = chat.iter().filter(own).collect();
                assert_eq!(has, asked, "{:?}", self.what);
            }
            let (mut all, mut wanted) = (chat.clone(), self.said.clone());
            all.sort();
            wanted.sort();
            assert_eq!(all, wanted, "{:?}", self.what);
        } else {
            assert_eq!(chat, self.said, "{:?}", self.what);
        }
        // Sometimes what comes next meets an index that has it all.
        if self.dice.below(3) == 0 {
            index_all_for_good(&self.engine.1);
        }
        assert_eq!(search_differs(&self.engine.1, "s"), None, "{:?}", self.what);
        self.unread = None;
    }

    /// Killed, and started again with what it kept.
    fn killed(&mut self) {
        let state = self.engine.0.get("s").unwrap();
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

    async fn step(&mut self) {
        let what = self.dice.below(15);
        self.what.push(format!("{what} in {}", self.now));
        match what {
            0..=2 => self.says(self.now).await,
            3 | 4 => {
                let mut next = self.folder.copied(&format!("c{}.jsonl", self.files.len()));
                // Written with its first words, or with what the command said.
                let written = self.dice.below(2) == 0;
                match written {
                    true => std::fs::write(&next.path, "{\"type\":\"mode\"}\n").unwrap(),
                    false => std::fs::remove_file(&next.path).unwrap(),
                }
                next.tip = None;
                self.files.push((next, written));
                self.sent.push(Vec::new());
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
            11 => self.rewinds(self.now).await,
            12 => {
                if let Some(other) = self.another() {
                    self.rewinds(other).await;
                }
            }
            13 if self.files[self.now].1 && self.files[self.now].0.path.exists() => {
                // A `/branch` has all of it, with the same ids.
                let name = format!("c{}.jsonl", self.files.len());
                let branch = self.files[self.now].0.copied(&name);
                self.files.push((branch, true));
                self.sent.push(self.sent[self.now].clone());
                self.goes_on_in(self.files.len() - 1);
            }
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

async fn walk(seed: u64) {
    let folder = Transcript::new();
    crate::session::transcript::allow_root(folder.path.parent().unwrap().to_path_buf());
    let own = folder.copied("s.jsonl");
    std::fs::remove_file(&own.path).unwrap();
    let chats = file();
    let mut walk = Walk {
        folder,
        dice: Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        engine: terminal(&chats),
        chats,
        files: vec![(own, false)],
        now: 0,
        unread: None,
        said: Vec::new(),
        sent: vec![Vec::new()],
        count: 0,
        what: vec![format!("seed {seed}")],
        afresh: false,
    };
    walk.goes_on_in(0);
    for _ in 0..40 {
        walk.step().await;
    }
    walk.reads().await;
    walk.is_read_stopped().await;
    // An engine that has nothing of it yet.
    walk.afresh = true;
    for runs in [false, true] {
        walk.chats = file();
        walk.killed();
        walk.what.push(format!("afresh, runs: {runs}"));
        match runs {
            true => walk.reads().await,
            false => walk.is_read_stopped().await,
        }
    }
}

#[tokio::test]
async fn what_was_said_in_any_of_a_sessions_transcripts_is_in_its_chat_once_and_in_order() {
    for seed in 1..=40 {
        walk(seed).await;
    }
}
