use super::super::codex_file::tests::{home, items, records, shown};
use super::super::saving::tests::{engine, file, open, LONG};
use super::super::tests::Scratch;
use super::super::{turn_end, CodexFile, ConversationItem, Step};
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

fn said(conv: &ConversationStore) -> Vec<String> {
    let chat = conv.whole_chat("s").unwrap();
    shown(&chat.map(|chat| chat.items).unwrap_or_default())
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
            let mut following = conv.follow("s", &rollout.path(), reader()).unwrap();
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
        reader(),
    )
    .unwrap();
    assert!(said(&conv).contains(&"> three".to_owned()));
    for _ in 0..2 {
        conv.catch_up("s", &newest, reader()).unwrap();
        assert_eq!(said(&conv), shown(&items(&newest, false)));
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
                conv.catch_up("s", &path, reader()).unwrap();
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
    let back = records(&newest, false)
        .into_iter()
        .find_map(|record| record.took_back.into_iter().next())
        .unwrap();
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.catch_up("s", &first, reader()).unwrap();
    assert!(conv.flush_chats(LONG));
    let busy = rusqlite::Connection::open(&path).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(conv.truncate_before_user("s", &back.uuid));
    let kept = said(&conv);
    assert!(!kept.is_empty());
    conv.catch_up("s", &newest, reader()).unwrap();
    assert_eq!(said(&conv)[..kept.len()], kept);
    busy.execute_batch("COMMIT").unwrap();
    assert_eq!(said(&conv), shown(&items(&newest, false)));
}

/// Each time a thread goes back, its new file begins with the same settings.
#[test]
fn going_back_again_is_seen_in_a_file_that_begins_like_the_one_before() {
    let dir = Scratch::new();
    let _home = HomeInUse::new(&dir.0);
    let thread = "01a2cc97-58bf-7bd1-854f-653d2e1a9207";
    let sessions = dir.0.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let row = |at: u32, kind: &str, payload: serde_json::Value| {
        let time = format!("2026-12-31T10:00:{at:02}.000Z");
        format!("{{\"timestamp\":\"{time}\",\"type\":\"{kind}\",\"payload\":{payload}}}\n")
    };
    let says = |at: u32, turn: &str| {
        let said = json!({ "type": "UserMessage", "id": turn, "content": [{ "type": "text", "text": turn }] });
        row(
            at,
            "event_msg",
            json!({ "type": "task_started", "turn_id": turn }),
        ) + &row(
            at,
            "event_msg",
            json!({ "type": "item_completed", "item": said }),
        ) + &row(
            at,
            "event_msg",
            json!({ "type": "task_complete", "turn_id": turn }),
        )
    };
    let begins = |at: u32, base: serde_json::Value| {
        let settings = json!({ "type": "thread_settings_applied", "settings": "s".repeat(600) });
        row(
            at,
            "session_meta",
            json!({ "id": thread, "history_base": base }),
        ) + &row(at, "event_msg", settings)
    };
    let write = |at: u32, part: &str, rows: &str| {
        let name = format!("rollout-2026-12-31T10-00-{at:02}-{thread}{part}.jsonl");
        std::fs::write(sessions.join(&name), rows).unwrap();
        sessions.join(name)
    };
    let id = |n: u32| format!("01a2cc97-0000-7000-8000-00000000000{n}");
    let conv = chat();
    let reads = |path: &Path| {
        conv.catch_up("s", path, reader()).unwrap();
        said(&conv)
    };

    let kept = begins(1, serde_json::Value::Null) + &says(1, "one");
    let first = write(1, "", &(kept.clone() + &says(2, "two")));
    assert_eq!(reads(&first), ["> one", "> two"]);
    let base = json!({ "thread_id": thread, "end_byte_offset": kept.len() });
    let start = begins(3, base);
    let second = write(3, &format!("_{}", id(3)), &start);
    assert_eq!(reads(&second), ["> one"]);
    let kept = start + &says(4, "three");
    std::fs::write(&second, kept.clone() + &says(5, "four")).unwrap();
    // What the driver heard; it reads the file when it comes back.
    let handle = conv.from_source("s", "life");
    for text in ["three", "four"] {
        handle.begin(Step::Said);
        let said = json!({ "kind": "user_message", "text": text, "uuid": text });
        handle.push("s", vec![serde_json::from_value(said).unwrap()]);
        handle.heard(&turn_end(text));
        handle.end();
    }
    let base = json!({ "thread_id": id(3), "end_byte_offset": kept.len() });
    let third = write(6, &format!("_{}", id(6)), &begins(6, base));
    assert_eq!(reads(&third), ["> one", "> three"]);
}
