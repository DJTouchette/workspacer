use super::super::codex_file::tests::{home, items, records, shown};
use super::super::saving::tests::{engine, file, open, LONG};
use super::super::tests::{cannot_be_read, is_away, Scratch};
use super::super::{
    turn_end, ApiErrorMarking, ClaudeFile, CodexFile, ConversationItem, Linked, Step,
};
use super::*;
use crate::providers::codex_rollout::{rollout_for_thread, HomeInUse};
use serde_json::json;

const NEW: &str = "01a2cc97-58bf-7bd1-854f-653d2e1a9207";
const OLD: &str = "01a2cc97-95d6-78e3-99e2-2dbf07ab4aed";
const TURNS: &str = "01a2cc96-23cc-71c0-9a16-41c1c32b3b92";

fn reader() -> Box<dyn FileReader> {
    Box::new(CodexFile::new(false))
}

fn chat() -> ConversationStore {
    let conv = engine(&file());
    open(&conv, "s");
    conv
}

/// Without what the chat has beside it, as the files that a call changed: that
/// is there once.
fn said(conv: &ConversationStore) -> Vec<String> {
    let chat = conv.whole_chat("s").unwrap();
    let mut items = chat.map(|chat| chat.items).unwrap_or_default();
    let mut beside = std::collections::HashSet::new();
    items.retain(|item| {
        let linked = item.linked();
        let is_new = |linked: &Linked| {
            let call = linked.by.tool_use_id.clone();
            beside.insert((call, linked.id.clone()))
        };
        assert!(linked.is_none_or(is_new), "twice: {item:?}");
        linked.is_none()
    });
    shown(&items)
}

/// The rollout at `from`, of which `written` lines are there at first.
struct Growing {
    dir: Scratch,
    lines: Vec<Vec<u8>>,
    written: usize,
}

impl Growing {
    fn new(from: &Path, written: usize) -> Self {
        let text = std::fs::read(from).unwrap();
        let lines = text.split_inclusive(|byte| *byte == b'\n');
        let mut it = Self {
            dir: Scratch::new(),
            lines: lines.map(<[u8]>::to_vec).collect(),
            written: 0,
        };
        std::fs::write(it.path(), "").unwrap();
        it.write(written);
        it
    }

    fn path(&self) -> PathBuf {
        self.dir.0.join("rollout.jsonl")
    }

    fn write(&mut self, lines: usize) {
        use std::io::Write;
        let to = (self.written + lines).min(self.lines.len());
        let file = std::fs::File::options().append(true).open(self.path());
        let text = self.lines[self.written..to].concat();
        file.unwrap().write_all(&text).unwrap();
        self.written = to;
    }

    fn is_whole(&self) -> bool {
        self.written == self.lines.len()
    }
}

#[test]
fn a_rollout_read_as_it_grows_is_the_chat_it_is_when_read_at_once() {
    for (version, thread) in [("0.132", OLD), ("0.142", TURNS), ("0.180", NEW)] {
        let _home = home(version);
        let whole = rollout_for_thread(thread).unwrap();
        for step in [1, 2, 7] {
            let conv = chat();
            let mut rollout = Growing::new(&whole, step);
            let mut following = conv.follow("s", &rollout.path(), reader).unwrap();
            loop {
                let news = following.read(|_, _| ()).unwrap();
                conv.take_news("s", &following, news);
                if rollout.is_whole() {
                    break;
                }
                rollout.write(step);
            }
            assert_eq!(said(&conv), shown(&items(&whole, false)), "{version}");
        }
    }
}

#[test]
fn a_thread_that_goes_on_in_another_file_goes_on_in_the_chat() {
    let _home = home("0.180");
    let newest = rollout_for_thread(NEW).unwrap();
    let name = newest.file_name().unwrap().to_str().unwrap();
    let first = name.split_once('_').unwrap().0;
    let conv = chat();
    conv.catch_up(
        "s",
        &newest.with_file_name(format!("{first}.jsonl")),
        &*reader(),
    )
    .unwrap();
    assert!(said(&conv).contains(&"> three".to_owned()));
    for _ in 0..2 {
        conv.catch_up("s", &newest, &*reader()).unwrap();
        assert_eq!(said(&conv), shown(&items(&newest, false)));
    }
}

/// Two terminals had the conversation open, and it was read as they went on.
#[test]
fn a_branch_that_goes_on_after_it_was_taken_back_is_there_at_the_next_reading() {
    let row = |kind: &str, uuid: &str, parent: Option<&str>| {
        let content = json!([{"type": "text", "text": uuid}]);
        let message = json!({"id": format!("msg_{uuid}"), "role": kind, "content": content});
        json!({"type": kind, "uuid": uuid, "parentUuid": parent, "message": message}).to_string()
            + "\n"
    };
    let rows = [
        row("user", "u1", None),
        row("assistant", "a1", Some("u1")),
        row("user", "u2", Some("a1")),
        row("assistant", "a2", Some("u2")),
        row("user", "u3", Some("a1")),
        row("assistant", "a3", Some("u3")),
        row("user", "u4", Some("a2")),
        row("assistant", "a4", Some("u4")),
    ];
    let dir = Scratch::new();
    let path = dir.0.join("s.jsonl");
    let reader =
        || -> Box<dyn FileReader> { Box::new(ClaudeFile::new(false, ApiErrorMarking::Tailer)) };
    let conv = chat();
    std::fs::write(&path, &rows[0]).unwrap();
    let mut following = conv.follow("s", &path, reader).unwrap();
    for written in 1..=rows.len() {
        std::fs::write(&path, rows[..written].concat()).unwrap();
        let news = following.read(|_, _| ()).unwrap();
        conv.take_news("s", &following, news);
    }
    assert_eq!(said(&conv), ["> u1", "a1", "> u3", "a3", "> u4", "a4"]);
    for _ in 0..2 {
        let mut following = conv.follow("s", &path, reader).unwrap();
        let news = following.read(|_, _| ()).unwrap();
        conv.take_news("s", &following, news);
        let all = said(&conv);
        assert_eq!(all[6..], ["> u2", "a2"], "{all:?}");
    }
}

/// What a driver heard of a thread, as far as the `turns`th turn; of the one
/// after, only what was sent and a first word of the answer.
fn hears(conv: &ConversationStore, path: &Path, turns: usize) {
    let handle = conv.from_source("s", "life");
    let rows = std::fs::read_to_string(path).unwrap();
    // A review ends as another turn than it began.
    let over = ["\"task_complete\"", "\"turn_aborted\""];
    let ends: Vec<_> = rows
        .lines()
        .filter(|row| over.iter().any(|word| row.contains(word)))
        .map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap())
        .map(|row| row["payload"]["turn_id"].as_str().unwrap().to_owned())
        .collect();
    let mut turn = 0;
    for (n, record) in records(path, false).into_iter().enumerate() {
        handle.begin(Step::Said);
        for mut item in record.items {
            // An older Codex has other ids on its wire.
            match &mut item {
                ConversationItem::UserMessage { uuid, .. } if record.unnamed => {
                    *uuid = Some(format!("our-{n}"));
                }
                ConversationItem::AssistantText {
                    message_id, text, ..
                } => {
                    if record.unnamed {
                        *message_id = Some(format!("live-{n}"));
                    }
                    if turn == turns {
                        text.truncate(4);
                        handle.push("s", vec![item]);
                        handle.end();
                        return;
                    }
                }
                _ => {}
            }
            handle.push("s", vec![item]);
        }
        if record.id.is_some() {
            handle.heard(&turn_end(&ends[turn]));
            turn += 1;
        }
        handle.end();
    }
}

#[test]
fn what_a_driver_heard_is_not_added_again_and_the_rest_is() {
    for (version, thread) in [
        ("0.142", TURNS),
        ("0.132-turns", "01a2ccae-9a28-7dd0-829b-e9f07c649519"),
        ("0.180-turns", "01a2ccae-60c2-7210-aa50-8229f9e406fc"),
    ] {
        let _home = home(version);
        let path = rollout_for_thread(thread).unwrap();
        let whole = shown(&items(&path, false)).concat();
        for turns in 0..3 {
            let conv = chat();
            hears(&conv, &path, turns);
            for _ in 0..2 {
                conv.catch_up("s", &path, &*reader()).unwrap();
                // The rest of a reply that was cut short is a piece of its own.
                assert_eq!(said(&conv).concat(), whole, "{version}, {turns}");
            }
        }
    }
}

/// Codex tells a driver that it went back, which had seen to it already.
#[test]
fn going_back_twice_goes_back_once_though_the_store_is_behind() {
    let _home = home("0.180");
    let newest = rollout_for_thread(NEW).unwrap();
    let name = newest.file_name().unwrap().to_str().unwrap();
    let first = newest.with_file_name(format!("{}.jsonl", name.split_once('_').unwrap().0));
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.catch_up("s", &first, &*reader()).unwrap();
    assert!(conv.flush_chats(LONG));
    let busy = rusqlite::Connection::open(&path).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(conv.truncate_before_user("s", "our-three"));
    let kept = said(&conv);
    assert!(!kept.is_empty());
    conv.catch_up("s", &newest, &*reader()).unwrap();
    assert_eq!(said(&conv)[..kept.len()], kept);
    busy.execute_batch("COMMIT").unwrap();
    assert_eq!(said(&conv), shown(&items(&newest, false)));
}

/// A thread whose rollouts are written here, as 0.180 does.
struct Thread {
    sessions: PathBuf,
    _home: HomeInUse,
    _dir: Scratch,
}

impl Thread {
    const ID: &str = "01a2cc97-58bf-7bd1-854f-653d2e1a9207";

    fn new() -> Self {
        let dir = Scratch::new();
        let home = HomeInUse::new(&dir.0);
        let sessions = dir.0.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        Self {
            sessions,
            _home: home,
            _dir: dir,
        }
    }

    /// The own id of the file it began at `at`.
    fn part(at: u32) -> String {
        format!("01a2cc97-0000-7000-8000-00000000000{at}")
    }

    /// Its file begun at `at`: the first one, or one for having gone back.
    fn write(&self, at: u32, later: bool, rows: &str) -> PathBuf {
        self.write_as(Self::ID, at, later, rows)
    }

    fn write_as(&self, id: &str, at: u32, later: bool, rows: &str) -> PathBuf {
        let part = if later {
            format!("_{}", Self::part(at))
        } else {
            String::new()
        };
        let name = format!("rollout-2026-12-31T10-00-{at:02}-{id}{part}.jsonl");
        std::fs::write(self.sessions.join(&name), rows).unwrap();
        self.sessions.join(name)
    }

    fn row(at: u32, kind: &str, payload: serde_json::Value) -> String {
        let time = format!("2026-12-31T10:00:{at:02}.000Z");
        format!("{{\"timestamp\":\"{time}\",\"type\":\"{kind}\",\"payload\":{payload}}}\n")
    }

    /// How each of its files begins: with the same settings.
    fn begins(at: u32, base: serde_json::Value) -> String {
        Self::begins_as(Self::ID, at, base)
    }

    fn begins_as(id: &str, at: u32, base: serde_json::Value) -> String {
        let settings = json!({ "type": "thread_settings_applied", "settings": "s".repeat(600) });
        let meta = json!({ "id": id, "history_base": base });
        Self::row(at, "session_meta", meta) + &Self::row(at, "event_msg", settings)
    }

    /// A turn that `text` begins, and names.
    fn says(at: u32, text: &str) -> String {
        let said = json!({ "type": "UserMessage", "id": text, "content": [{ "type": "text", "text": text }] });
        let events = [
            json!({ "type": "task_started", "turn_id": text }),
            json!({ "type": "item_completed", "item": said }),
            json!({ "type": "task_complete", "turn_id": text }),
        ];
        events
            .map(|event| Self::row(at, "event_msg", event))
            .concat()
    }
}

/// The file that it then goes on in builds on the original's alone.
#[test]
fn a_fork_that_went_back_to_before_it_began_leaves_out_all_since() {
    const FORK: &str = "01a2cc97-58bf-7bd1-854f-653d2e1a9208";
    const AGAIN: &str = "01a2cc97-58bf-7bd1-854f-653d2e1a9209";
    let based = |id: &str, rows: &str| json!({ "thread_id": id, "end_byte_offset": rows.len() });
    let thread = Thread::new();
    let one = Thread::begins(1, serde_json::Value::Null) + &Thread::says(1, "a1");
    let two = one.clone() + &Thread::says(2, "a2");
    // The original went on after the fork.
    thread.write(1, false, &(two.clone() + &Thread::says(3, "a3")));
    let fork = Thread::begins_as(FORK, 4, based(Thread::ID, &two)) + &Thread::says(5, "b1");
    let forked = thread.write_as(FORK, 4, false, &(fork.clone() + &Thread::says(6, "b2")));
    let again = Thread::begins_as(AGAIN, 7, based(FORK, &fork)) + &Thread::says(8, "c1");
    let twice = thread.write_as(AGAIN, 7, false, &again);
    let goes_back = |id: &str, was: &Path, base: serde_json::Value| {
        let rows = Thread::begins_as(id, 9, base) + &Thread::says(10, "z1");
        let went_back = thread.write_as(id, 9, true, &rows);
        let conv = chat();
        let before = catches_up(&conv, was);
        let after = catches_up(&conv, &went_back);
        assert_eq!(catches_up(&conv, &went_back), after);
        assert_eq!(after, shown(&items(&went_back, false)));
        std::fs::remove_file(went_back).unwrap();
        [before.join(""), after.join("")]
    };
    let was = "> a1> a2> b1> b2";
    let ends = |base| goes_back(FORK, &forked, base);
    assert_eq!(ends(based(Thread::ID, &one)), [was, "> a1> z1"]);
    // To its first own message, and to one after that.
    assert_eq!(ends(based(Thread::ID, &two)), [was, "> a1> a2> z1"]);
    assert_eq!(ends(based(FORK, &fork)), [was, "> a1> a2> b1> z1"]);
    let was = "> a1> a2> b1> c1";
    let ends = |base| goes_back(AGAIN, &twice, base);
    assert_eq!(ends(based(Thread::ID, &one)), [was, "> a1> z1"]);
    assert_eq!(ends(based(Thread::ID, &two)), [was, "> a1> a2> z1"]);
    assert_eq!(ends(based(FORK, &fork)), [was, "> a1> a2> b1> z1"]);
}

/// Both times while nobody listened, or only the second time.
#[test]
fn a_thread_that_went_back_twice_to_the_same_message_leaves_out_both() {
    let thread = Thread::new();
    let one = Thread::begins(1, serde_json::Value::Null) + &Thread::says(1, "one");
    let first = thread.write(1, false, &(one.clone() + &Thread::says(2, "two")));
    let base = json!({ "thread_id": Thread::ID, "end_byte_offset": one.len() });
    let chats: Vec<_> = (0..2).map(|_| chat()).collect();
    for conv in &chats {
        assert_eq!(catches_up(conv, &first), ["> one", "> two"]);
    }
    let rows = Thread::begins(3, base.clone()) + &Thread::says(4, "three");
    let second = thread.write(3, true, &rows);
    assert_eq!(catches_up(&chats[1], &second), ["> one", "> three"]);
    let rows = Thread::begins(5, base) + &Thread::says(6, "four");
    let third = thread.write(5, true, &rows);
    for conv in &chats {
        assert_eq!(catches_up(conv, &third), ["> one", "> four"]);
    }
}

/// A thread in three files, as it went back twice. Whichever of them is missing,
/// or not all there, or cannot be read: nothing goes from the chat before they
/// all are there again.
#[test]
fn nothing_goes_from_a_chat_while_not_all_of_its_files_are_there() {
    let based = |id: &str, rows: &str| json!({ "thread_id": id, "end_byte_offset": rows.len() });
    let first = Thread::begins(1, serde_json::Value::Null)
        + &Thread::says(1, "one")
        + &Thread::says(2, "two");
    let middle = Thread::begins(4, based(Thread::ID, &first)) + &Thread::says(5, "four");
    let last = Thread::begins(7, based(&Thread::part(4), &middle)) + &Thread::says(8, "six");
    let all = [
        first + &Thread::says(3, "three"),
        middle + &Thread::says(6, "five"),
        last,
    ];
    for nth in 0..all.len() {
        for how in ["gone", "half a line", "fewer lines", "unreadable"] {
            for is_driven in [false, true] {
                let thread = Thread::new();
                let write = |nth: usize, rows: &str| thread.write([1, 4, 7][nth], nth > 0, rows);
                let conv = engine(&file());
                let paths = [0, 1].map(|nth| write(nth, &all[nth]));
                conv.import_chat("s", "codex", &paths[1], reader, &History::default())
                    .unwrap();
                let had = ["> one", "> two", "> four", "> five"];
                assert_eq!(said(&conv), had);

                let paths = [0, 1, 2].map(|nth| write(nth, &all[nth]));
                std::fs::remove_file(&paths[nth]).unwrap();
                let rows = &all[nth];
                match how {
                    "gone" => {}
                    "half a line" => drop(write(nth, &rows[..rows.len() - 20])),
                    "fewer lines" => {
                        let ends = rows.trim_end().rfind('\n').unwrap();
                        write(nth, &rows[..ends + 1]);
                    }
                    _ => cannot_be_read(&paths[nth]),
                }
                // Some of these are told of.
                if is_driven {
                    open(&conv, "s");
                    let _ = conv.catch_up("s", &paths[2], &*reader());
                    assert!(conv.flush_chats(LONG));
                    conv.forget("s");
                } else {
                    let history = History::default();
                    let _ = conv.import_chat("s", "codex", &paths[2], reader, &history);
                }
                let now = said(&conv);
                let mut kept = had[..3].iter();
                let case = format!("file {nth} {how}, driven {is_driven}: {now:?}");
                assert!(kept.all(|one| now.iter().any(|now| now == one)), "{case}");
                assert!(
                    now.is_sorted_by_key(|one| {
                        let order = ["> one", "> two", "> four", "> five", "> six"];
                        order.iter().position(|other| one == other)
                    }),
                    "{case}"
                );

                is_away(&paths[nth]);
                write(nth, rows);
                for _ in 0..2 {
                    conv.import_chat("s", "codex", &paths[2], reader, &History::default())
                        .unwrap();
                    assert_eq!(said(&conv), ["> one", "> two", "> four", "> six"], "{case}");
                }
            }
        }
    }
}

/// A thread that went back to after its `turns`th turn, and its newest file.
fn went_back_after(thread: &Thread, turns: usize) -> PathBuf {
    let mut rows = Thread::begins(1, serde_json::Value::Null);
    for turn in 0..turns {
        rows += &Thread::says(2, &format!("turn {turn}"));
    }
    let base = json!({ "thread_id": Thread::ID, "end_byte_offset": rows.len() });
    rows += &Thread::says(3, "taken back");
    thread.write(1, false, &rows);
    let rows = Thread::begins(4, base) + &Thread::says(5, "after it");
    thread.write(4, true, &rows)
}

fn turns_and_after(turns: usize) -> Vec<String> {
    let turns = (0..turns).map(|turn| format!("> turn {turn}"));
    turns.chain(["> after it".to_owned()]).collect()
}

#[test]
fn a_thread_that_builds_on_more_than_a_log_holds_has_all_of_it() {
    let thread = Thread::new();
    let turns = 4 * super::super::MAX_CONVERSATION_ITEMS + 500;
    let newest = went_back_after(&thread, turns);
    let conv = chat();
    assert!(catches_up(&conv, &newest) == turns_and_after(turns));
    // Of a session nobody runs, too.
    let conv = engine(&file());
    let done = conv.import_chat("s", "codex", &newest, reader, &History::default());
    done.unwrap();
    assert!(said(&conv) == turns_and_after(turns));
}

/// As `chats.db` cannot be opened.
#[test]
fn a_long_chat_that_is_saved_nowhere_ends_in_what_was_said_last() {
    let thread = Thread::new();
    let most = super::super::MAX_CONVERSATION_ITEMS;
    let mut rows = Thread::begins(1, serde_json::Value::Null);
    for turn in 0..most + 500 {
        rows += &Thread::says(2, &format!("turn {turn}"));
    }
    let conv = ConversationStore::new();
    open(&conv, "s");
    for last in ["one", "two"] {
        rows += &Thread::says(3, last);
        let path = thread.write(1, false, &rows);
        conv.catch_up("s", &path, &*reader()).unwrap();
        let (_, items) = conv.snapshot("s").unwrap();
        assert_eq!(items.len(), most);
        assert_eq!(shown(&items[most - 1..]), [format!("> {last}")]);
    }
}

#[test]
fn a_chat_whose_reading_was_cut_off_is_not_taken_for_whole() {
    let thread = Thread::new();
    let newest = went_back_after(&thread, 2000);
    let long = Scratch::new();
    let long = long.0.join("rollout.jsonl");
    let mut rows = Thread::begins(1, serde_json::Value::Null);
    for turn in 0..2000 {
        rows += &Thread::says(2, &format!("turn {turn}"));
    }
    rows += &Thread::says(5, "after it");
    std::fs::create_dir_all(long.parent().unwrap()).unwrap();
    std::fs::write(&long, rows).unwrap();
    for path in [&newest, &long] {
        for reads in [1, 2, 3] {
            let chats = file();
            let conv = engine(&chats);
            open(&conv, "s");
            let mut left = reads;
            let rests = || {
                left -= 1;
                match left {
                    0 => Err(std::io::Error::other("the engine ends")),
                    _ => Ok(()),
                }
            };
            let history = History::default();
            let settled = conv.settle("s", path, &*reader(), &history, rests);
            assert!(settled.is_err());
            assert!(conv.flush_chats(LONG));
            drop(conv);
            let conv = engine(&chats);
            assert!(said(&conv).len() < 2000);
            assert!(!conv.is_up_to("s", path).unwrap());
            let done = conv.import_chat("s", "codex", path, reader, &History::default());
            done.unwrap();
            assert_eq!(said(&conv), turns_and_after(2000));
        }
    }
}

fn catches_up(conv: &ConversationStore, path: &Path) -> Vec<String> {
    conv.catch_up("s", path, &*reader()).unwrap();
    said(conv)
}

#[test]
fn going_back_to_the_first_message_empties_the_chat_though_the_new_file_names_none() {
    let thread = Thread::new();
    let conv = chat();
    let nothing = serde_json::Value::Null;
    let rows =
        Thread::begins(1, nothing.clone()) + &Thread::says(1, "one") + &Thread::says(2, "two");
    let first = thread.write(1, false, &rows);
    assert_eq!(catches_up(&conv, &first), ["> one", "> two"]);
    let rows = Thread::begins(3, nothing) + &Thread::says(4, "three");
    let second = thread.write(3, true, &rows);
    assert_eq!(catches_up(&conv, &second), ["> three"]);
    assert_eq!(catches_up(&conv, &second), ["> three"]);
}

/// What its driver heard it knows; then the thread's newest file is away as the
/// chat is opened, and back as it was.
#[test]
fn a_turn_taken_back_goes_again_once_the_file_that_says_so_is_back() {
    let thread = Thread::new();
    let kept = Thread::begins(1, serde_json::Value::Null) + &Thread::says(1, "one");
    let first = thread.write(1, false, &kept);
    let conv = chat();
    hears(&conv, &first, 1);
    thread.write(1, false, &(kept.clone() + &Thread::says(2, "two")));
    let base = json!({ "thread_id": Thread::ID, "end_byte_offset": kept.len() });
    let newest = thread.write(3, true, &Thread::begins(3, base));
    assert!(conv.flush_chats(LONG));
    conv.forget("s");
    let imports = |path: &Path| {
        let history = History::default();
        if !conv.is_up_to("s", path).unwrap() {
            conv.import_chat("s", "codex", path, reader, &history)
                .unwrap();
        }
        said(&conv)
    };
    assert_eq!(imports(&newest), ["> one"]);
    let away = newest.with_extension("away");
    std::fs::rename(&newest, &away).unwrap();
    imports(&first);
    std::fs::rename(&away, &newest).unwrap();
    assert_eq!(imports(&newest), ["> one"]);
}

/// Each time a thread goes back, its new file begins with the same settings.
#[test]
fn going_back_again_is_seen_in_a_file_that_begins_like_the_one_before() {
    let thread = Thread::new();
    let conv = chat();
    let kept = Thread::begins(1, serde_json::Value::Null) + &Thread::says(1, "one");
    let first = thread.write(1, false, &(kept.clone() + &Thread::says(2, "two")));
    assert_eq!(catches_up(&conv, &first), ["> one", "> two"]);
    let base = json!({ "thread_id": Thread::ID, "end_byte_offset": kept.len() });
    let start = Thread::begins(3, base);
    let second = thread.write(3, true, &start);
    assert_eq!(catches_up(&conv, &second), ["> one"]);
    let kept = start + &Thread::says(4, "three");
    std::fs::write(&second, kept.clone() + &Thread::says(5, "four")).unwrap();
    // What the driver heard; it reads the file when it comes back.
    let handle = conv.from_source("s", "life");
    for text in ["three", "four"] {
        handle.begin(Step::Said);
        let said = json!({ "kind": "user_message", "text": text, "uuid": text });
        handle.push("s", vec![serde_json::from_value(said).unwrap()]);
        handle.heard(&turn_end(text));
        handle.end();
    }
    let base = json!({ "thread_id": Thread::part(3), "end_byte_offset": kept.len() });
    let third = thread.write(6, true, &Thread::begins(6, base));
    assert_eq!(catches_up(&conv, &third), ["> one", "> three"]);
}

/// Calls that Codex tells a driver nothing of, with their answers, after `said`
/// and before `reply`, if that is there already.
fn with_calls(calls: &[&str], reply: Option<&str>) -> String {
    let item = |payload| Thread::row(1, "response_item", payload);
    let call = |id: &&str| {
        item(
            json!({ "type": "function_call", "name": "view_image", "call_id": id, "arguments": "{}" }),
        ) + &item(
            json!({ "type": "function_call_output", "call_id": id, "output": "no such file" }),
        )
    };
    let said = json!({ "type": "UserMessage", "id": "one", "content": [{ "type": "text", "text": "one" }] });
    let began = json!({ "type": "task_started", "turn_id": "one" });
    let mut rows = Thread::begins(1, serde_json::Value::Null);
    rows += &Thread::row(1, "event_msg", began);
    rows += &Thread::row(
        1,
        "event_msg",
        json!({ "type": "item_completed", "item": said }),
    );
    rows.extend(calls.iter().map(call));
    if let Some(reply) = reply {
        let said = json!({ "type": "AgentMessage", "id": "msg_1", "content": [{ "type": "Text", "text": reply }] });
        let said = json!({ "type": "item_completed", "item": said });
        rows += &Thread::row(1, "event_msg", said);
        rows += &item(
            json!({ "type": "message", "role": "assistant", "id": "msg_1",
            "content": [{ "type": "output_text", "text": reply }] }),
        );
        rows += &Thread::row(
            1,
            "event_msg",
            json!({ "type": "task_complete", "turn_id": "one" }),
        );
    }
    rows
}

fn says_to(handle: &ConversationStore, items: &[serde_json::Value]) {
    for item in items {
        handle.begin(Step::Said);
        handle.push("s", vec![serde_json::from_value(item.clone()).unwrap()]);
        handle.end();
    }
}

fn sent() -> serde_json::Value {
    json!({ "kind": "user_message", "text": "one", "uuid": "one" })
}

fn words(text: &str) -> serde_json::Value {
    json!({ "kind": "assistant_text", "text": text, "message_id": "msg_1" })
}

const ONE_CALL: [&str; 4] = ["> one", "[view_image]", "[error: false]", "half a reply"];

/// An engine ended in the middle of an answer, and the agent went on.
#[test]
fn a_call_that_only_the_rollout_has_goes_before_the_answer_that_is_being_written() {
    let thread = Thread::new();
    let conv = chat();
    let driver = conv.from_source("s", "life");
    says_to(&driver, &[sent(), words("half ")]);
    let rollout = thread.write(1, false, &with_calls(&["call_one"], None));
    let epoch = || conv.logs.get("s").unwrap().epoch.0;
    let before = epoch();
    assert_eq!(catches_up(&conv, &rollout)[..3], ONE_CALL[..3]);
    // A reader that has the half of it begins again.
    assert_ne!(epoch(), before);
    says_to(&driver, &[words("a reply")]);
    assert_eq!(said(&conv), ONE_CALL);
    let found = || {
        let words = workspacer_kernel::search_text::Words::new("half reply");
        let found = conv.search(&words, None, 30, &Default::default()).unwrap();
        found.hits.iter().map(|hit| hit.item).collect::<Vec<_>>()
    };
    let moved = found();
    assert_eq!(moved.len(), 1, "once, though the file has the half of it");
    thread.write(1, false, &with_calls(&["call_one"], Some("half a reply")));
    assert_eq!(catches_up(&conv, &rollout), ONE_CALL);
    conv.close_chats(false, LONG);
    conv.forget("s");
    assert_eq!(said(&conv), ONE_CALL);
    assert_eq!(found(), moved);
}

/// As above, but the agent ended too: an import reads the rest.
#[test]
fn the_rest_of_an_answer_is_joined_to_it_behind_a_call_that_only_the_rollout_has() {
    let thread = Thread::new();
    let notice = json!({ "kind": "assistant_notice", "text": "the agent is gone", "notice": true });
    for (after, last) in [(vec![], 3), (vec![notice], 4)] {
        let conv = chat();
        let driver = conv.from_source("s", "life");
        says_to(&driver, &[sent(), words("half ")]);
        says_to(&driver, &after);
        let rows = with_calls(&["call_one"], Some("half a reply"));
        let rollout = thread.write(1, false, &rows);
        for _ in 0..2 {
            let said = catches_up(&conv, &rollout);
            assert_eq!(said[..4], ONE_CALL);
            assert_eq!(said.len(), last + 1);
        }
    }
}

/// What is new of a turn whose calls the chat has in part goes to its place;
/// what somebody said since, behind all.
#[test]
fn what_only_the_rollout_has_goes_where_it_is_there() {
    let thread = Thread::new();
    let conv = chat();
    let driver = conv.from_source("s", "life");
    let call = json!({ "kind": "tool_use", "id": "call_two", "name": "shell", "input": {} });
    let result = json!({ "kind": "tool_result", "tool_use_id": "call_two", "content": "", "is_error": false });
    says_to(&driver, &[sent(), call, result, words("half ")]);
    let calls = ["call_one", "call_two", "call_three"];
    let rows = with_calls(&calls, None) + &Thread::says(2, "two");
    let rollout = thread.write(1, false, &rows);
    let all = catches_up(&conv, &rollout);
    let answer = "[error: false]";
    let calls = [
        "[view_image]",
        answer,
        "[shell]",
        answer,
        "[view_image]",
        answer,
    ];
    assert_eq!(all[0], "> one");
    assert_eq!(all[1..7], calls);
    assert_eq!(all[7..], ["half ", "> two"]);
    // What had to make room is counted once.
    let used = conv.logs.get("s").unwrap().used.clone();
    assert_eq!((used.prompts, used.tool_calls), (2, 3));
}

/// The turn began before what the log still holds.
#[test]
fn a_long_turn_that_is_put_in_order_is_counted_once() {
    const CALLS: usize = 3000;
    let thread = Thread::new();
    let conv = chat();
    let driver = conv.from_source("s", "life");
    let ids: Vec<String> = (0..CALLS).map(|n| format!("call_{n}")).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    says_to(&driver, &[sent()]);
    for id in &ids[1..] {
        let call = json!({ "kind": "tool_use", "id": id, "name": "view_image", "input": {} });
        let result = json!({ "kind": "tool_result", "tool_use_id": id, "content": "no such file", "is_error": false });
        says_to(&driver, &[call, result]);
    }
    assert!(conv.flush_chats(LONG));
    let used = || {
        let log = conv.logs.get("s").unwrap();
        (log.used.prompts, log.used.tool_calls, log.items.len())
    };
    let (prompts, calls, held) = used();
    assert_eq!((prompts, calls), (1, CALLS as u64 - 1));
    assert!(held < 2 * CALLS - 1, "the log holds all of the turn");
    let rollout = thread.write(1, false, &with_calls(&ids, None));
    for _ in 0..2 {
        conv.catch_up("s", &rollout, &*reader()).unwrap();
        assert!(conv.flush_chats(LONG));
        assert_eq!(said(&conv).len(), 1 + 2 * CALLS);
        let (prompts, calls, _) = used();
        assert_eq!((prompts, calls), (1, CALLS as u64));
    }
}

/// Codex tells of a turn's end and is killed before that is in its rollout.
#[test]
fn a_turn_whose_end_is_not_in_the_rollout_was_heard_all_the_same() {
    let thread = Thread::new();
    let conv = chat();
    let driver = conv.from_source("s", "life");
    says_to(&driver, &[sent(), words("half a reply")]);
    driver.begin(Step::Said);
    driver.heard(&turn_end("one"));
    driver.end();
    let rows = with_calls(&["untold"], Some("half a reply"));
    let (begins, _) = rows.trim_end().rsplit_once('\n').unwrap();
    let rollout = thread.write(1, false, &format!("{begins}\n"));
    assert_eq!(catches_up(&conv, &rollout), ONE_CALL);
    // It goes on with the next one.
    let more = format!("{begins}\n{}", Thread::says(2, "two"));
    thread.write(1, false, &more);
    let all = [&ONE_CALL[..], &["> two"]].concat();
    assert_eq!(catches_up(&conv, &rollout), all);
}
