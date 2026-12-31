use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::*;
use crate::session::conversation::{Decision, Step};

const LONG: Duration = Duration::from_secs(20);

pub(in crate::session::conversation) fn file() -> PathBuf {
    crate::testtmp::db_path("chats")
}

/// An engine on the chats in `path`.
pub(in crate::session::conversation) fn engine(path: &Path) -> ConversationStore {
    let conv = ConversationStore::new();
    conv.save_chats_in(path);
    assert_eq!(conv.chats_problem(), None);
    conv
}

/// What spawning, resuming or reattaching does.
pub(in crate::session::conversation) fn open(conv: &ConversationStore, id: &str) {
    conv.open_chat(id, "acp", conv.load_chat(id));
}

pub(in crate::session::conversation) fn user(text: &str) -> ConversationItem {
    ConversationItem::UserMessage {
        text: text.into(),
        uuid: None,
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    }
}

pub(in crate::session::conversation) fn says(text: &str) -> ConversationItem {
    ConversationItem::AssistantText {
        text: text.into(),
        message_id: None,
        timestamp: None,
    }
}

pub(in crate::session::conversation) fn tool(id: &str) -> ConversationItem {
    ConversationItem::ToolUse {
        id: id.into(),
        name: "Bash".into(),
        input: json!({ "command": format!("echo {id}") }),
        timestamp: None,
    }
}

fn result(id: &str, content: &str) -> ConversationItem {
    ConversationItem::ToolResult {
        tool_use_id: id.into(),
        content: content.into(),
        is_error: false,
        timestamp: None,
    }
}

fn as_json(items: &[ConversationItem]) -> Vec<serde_json::Value> {
    items
        .iter()
        .map(|item| serde_json::to_value(item).unwrap())
        .collect()
}

fn texts(items: &[ConversationItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            ConversationItem::UserMessage { text, .. } => format!("user: {text}"),
            ConversationItem::AssistantText { text, .. } => format!("agent: {text}"),
            ConversationItem::ToolUse { id, .. } => format!("tool: {id}"),
            other => format!("{other:?}"),
        })
        .collect()
}

fn all(conv: &ConversationStore, id: &str) -> Vec<String> {
    texts(&conv.whole_chat(id).expect("there is a chat").items)
}

/// The writer fails while this is set, as on a full disk.
fn refuse_writes(conv: &ConversationStore, refuse: bool) {
    let writer = conv.hold_writer();
    let on = if refuse { "ON" } else { "OFF" };
    writer
        .connection()
        .execute_batch(&format!("PRAGMA query_only = {on}"))
        .unwrap();
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LONG;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_chat_is_read_after_its_session_ended_and_by_the_next_engine() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("hello"), says("hi")]);
    conv.push("s", vec![says(" there")]);
    conv.push("s", vec![tool("t1")]);
    let live = conv.snapshot_window("s", None, None, None).unwrap();
    conv.forget("s");
    eventually("the log goes once it is written", || {
        !conv.has_conversation("s")
    });
    for conv in [conv, engine(&path)] {
        let read = conv.snapshot_window("s", None, None, None).unwrap();
        assert_eq!(as_json(&read.items), as_json(&live.items));
        assert_eq!(read.item_ids, live.item_ids);
        assert_eq!((read.seq, read.first_seq), (live.seq, live.first_seq));
        assert_eq!(read.window_first_seq, live.window_first_seq);
        assert_eq!(read.epoch, None);
        assert_eq!(
            all(&conv, "s"),
            ["user: hello", "agent: hi there", "tool: t1"]
        );
    }
}

#[test]
fn a_session_that_was_not_opened_is_not_saved() {
    let path = file();
    let conv = engine(&path);
    conv.push("claude", vec![user("hello")]);
    assert!(conv.flush_chats(LONG));
    conv.forget("claude");
    assert!(conv.whole_chat("claude").is_none());
    assert!(engine(&path).load_chat("claude").is_none());
}

#[test]
fn a_resumed_session_continues_its_saved_chat() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one"), says("first")]);
    assert!(conv.flush_chats(LONG));
    drop(conv);

    let conv = engine(&path);
    let mut deltas = conv.subscribe();
    open(&conv, "s");
    let delta = deltas.try_recv().unwrap();
    assert!(delta.reset);
    assert_eq!((delta.seq, delta.items.len()), (2, 2));
    // Another life of the agent: its words are a message of their own.
    conv.push("s", vec![says("second")]);
    let delta = deltas.try_recv().unwrap();
    assert!(!delta.reset);
    assert_eq!(delta.seq, 3);
    assert_eq!(
        all(&conv, "s"),
        ["user: one", "agent: first", "agent: second"]
    );
    let window = conv.snapshot_window("s", None, None, None).unwrap();
    assert_eq!(window.item_ids, [1, 2, 3]);
    assert!(window.epoch.is_some());
}

#[test]
fn a_session_resumed_before_its_last_words_were_written_keeps_them() {
    let conv = engine(&file());
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    assert!(conv.flush_chats(LONG));
    conv.push("s", vec![says("late")]);
    // Loaded, then written and let go, then opened with what was loaded.
    let loaded = conv.load_chat("s");
    conv.forget("s");
    eventually("the log goes", || !conv.has_conversation("s"));
    conv.open_chat("s", "acp", loaded);
    assert_eq!(all(&conv, "s"), ["user: one", "agent: late"]);

    // And while the disk refuses, only the log has them.
    refuse_writes(&conv, true);
    conv.push("s", vec![user("two")]);
    conv.forget("s");
    open(&conv, "s");
    assert_eq!(all(&conv, "s"), ["user: one", "agent: late", "user: two"]);
    refuse_writes(&conv, false);
    eventually("it is written", || conv.flush_chats(LONG));
}

#[test]
fn a_session_with_nothing_said_has_no_chat() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    assert!(conv.snapshot_window("s", None, None, None).is_none());
    assert!(conv.snapshot("s").is_none());
    assert!(!conv.has_conversation("s"));
    let source = conv.from_source("s", "life");
    source.begin(Step::Said);
    source.end();
    conv.forget("s");
    assert!(conv.flush_chats(LONG));
    assert!(!conv.has_saved("s"));
    assert!(engine(&path).load_chat("s").is_none());
}

#[test]
fn an_idle_chat_is_named_the_same_until_it_changes() {
    let path = file();
    let store = crate::session::SessionStore::new();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    assert_eq!(conv.idle_epoch(&store, "s"), None, "it has a live log");
    conv.close_chats(false, LONG);
    let conv = engine(&path);
    let named = conv.idle_epoch(&store, "s");
    assert!(named.is_some());
    let read = conv.snapshot_window("s", None, None, Some(1)).unwrap();
    assert_eq!(read.idle_epoch, named);
    open(&conv, "s");
    conv.push("s", vec![says("two")]);
    conv.forget("s");
    eventually("the log goes", || !conv.has_conversation("s"));
    let after = conv.idle_epoch(&store, "s");
    assert!(after.is_some());
    assert_ne!(after, named);
    assert_eq!(engine(&path).idle_epoch(&store, "s"), after);
}

/// Every page back through a chat, newest first, as a client asks for them.
fn pages(conv: &ConversationStore, id: &str, limit: usize) -> Vec<ConversationWindow> {
    let mut pages = vec![conv.snapshot_window(id, None, None, Some(limit)).unwrap()];
    loop {
        let last = pages.last().unwrap();
        let Some(first) = last
            .window_first_seq
            .filter(|first| *first > last.first_seq)
        else {
            return pages;
        };
        pages.push(
            conv.snapshot_window(id, None, Some(first), Some(limit))
                .unwrap(),
        );
    }
}

#[test]
fn a_long_chat_is_paged_through_memory_and_store_without_gap_or_repeat() {
    const ITEMS: usize = 20_000;
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    for start in (0..ITEMS).step_by(500) {
        let items = (start..start + 500).map(|n| tool(&n.to_string()));
        conv.push("s", items.collect());
    }
    assert!(conv.flush_chats(LONG));
    let expected: Vec<String> = (0..ITEMS).map(|n| format!("tool: {n}")).collect();
    let check = |conv: &ConversationStore| {
        let held = conv.snapshot("s").map(|(_, items)| items.len());
        assert!(held.is_none_or(|held| held <= MAX_CONVERSATION_ITEMS));
        assert_eq!(all(conv, "s"), expected);
        assert!(!conv.whole_chat("s").unwrap().truncated);
        // 700 does not divide 5000, so one page crosses the boundary.
        let pages = pages(conv, "s", 700);
        assert!(pages.iter().all(|page| page.first_seq == 1));
        let mut ids: Vec<u64> = Vec::new();
        for page in pages.iter().rev() {
            assert_eq!(page.items.len(), page.item_ids.len());
            ids.extend(&page.item_ids);
        }
        assert!(ids.iter().copied().eq(1..=ITEMS as u64));
        // From a cursor the log no longer reaches, and from one it does.
        for since in [100, 14_999, 15_000, 15_001, 19_990, 20_000] {
            let window = conv
                .snapshot_window("s", Some(since), None, Some(ITEMS))
                .unwrap();
            assert!(window.item_ids.iter().copied().eq(since + 1..=ITEMS as u64));
        }
    };
    check(&conv);
    let conv = engine(&path);
    check(&conv);
    open(&conv, "s");
    assert_eq!(conv.snapshot("s").unwrap().1.len(), MAX_CONVERSATION_ITEMS);
    check(&conv);
}

#[test]
fn paging_and_cursors_work_around_a_message_that_streamed_over_many_sequences() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    for word in ["a", "b", "c", "d"] {
        conv.push("s", vec![says(word)]);
    }
    conv.push("s", vec![user("two")]);
    conv.close_chats(false, LONG);
    for conv in [&conv, &engine(&path)] {
        // The reply is item 2 and was last updated at 5.
        for since in [1, 2, 4] {
            let window = conv.snapshot_window("s", Some(since), None, None).unwrap();
            assert_eq!(texts(&window.items), ["agent: abcd", "user: two"]);
        }
        let window = conv.snapshot_window("s", Some(5), None, None).unwrap();
        assert_eq!(texts(&window.items), ["user: two"]);
        let window = conv.snapshot_window("s", None, Some(5), Some(9)).unwrap();
        assert_eq!(texts(&window.items), ["user: one"]);
        let window = conv.snapshot_window("s", None, Some(6), Some(1)).unwrap();
        assert_eq!(texts(&window.items), ["agent: abcd"]);
        assert_eq!(window.window_first_seq, Some(5));
    }
}

#[test]
fn a_push_never_waits_for_the_disk() {
    let conv = engine(&file());
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    let writer = conv.hold_writer();
    let pushed = {
        let conv = conv.clone();
        std::thread::spawn(move || {
            for n in 0..3_000 {
                conv.push("s", vec![says(&n.to_string()), tool(&n.to_string())]);
            }
        })
    };
    eventually("every push returns while the writer is held", || {
        pushed.is_finished()
    });
    pushed.join().unwrap();
    assert!(!conv.flush_chats(Duration::from_millis(50)));
    drop(writer);
    assert!(conv.flush_chats(LONG));
    assert_eq!(all(&conv, "s").len(), 6_001);
}

#[test]
fn nothing_is_lost_while_the_disk_refuses_and_it_is_written_once_it_does_not() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one"), says("a")]);
    assert!(conv.flush_chats(LONG));
    refuse_writes(&conv, true);
    conv.push("s", vec![says("b")]);
    conv.push("s", vec![user("two")]);
    let many: Vec<_> = (0..6_000).map(|n| tool(&n.to_string())).collect();
    conv.push("s", many);
    assert!(!conv.flush_chats(LONG));
    let problem = conv.chats_problem().unwrap();
    assert!(problem.contains("cannot be saved"), "{problem}");
    // The session ends meanwhile, and stays readable.
    conv.forget("s");
    assert_eq!(all(&conv, "s").len(), 6_003);
    refuse_writes(&conv, false);
    eventually("the writer tries again by itself", || {
        !conv.has_conversation("s") && conv.chats_problem().is_none()
    });
    for conv in [conv, engine(&path)] {
        let chat = all(&conv, "s");
        assert_eq!(chat.len(), 6_003);
        assert_eq!(chat[..3], ["user: one", "agent: ab", "user: two"]);
        assert_eq!(chat[6_002], "tool: 5999");
    }
}

#[test]
fn a_chat_that_cannot_be_saved_is_held_only_so_far_and_says_what_is_gone() {
    let conv = engine(&file());
    refuse_writes(&conv, true);
    open(&conv, "s");
    let push = |count: usize| {
        let items = (0..count).map(|n| tool(&n.to_string()));
        conv.push("s", items.collect());
    };
    push(MAX_UNSAVED_ITEMS);
    assert!(!conv.history_truncated("s"));
    push(10);
    assert!(conv.history_truncated("s"));
    let chat = conv.whole_chat("s").unwrap();
    assert!(chat.truncated);
    assert_eq!(chat.items.len(), MAX_UNSAVED_ITEMS);
    let window = conv.snapshot_window("s", None, None, None).unwrap();
    assert_eq!(window.first_seq, 11);
}

/// A file that is no use to this engine, with what it must do about it.
fn chats_stay_in_memory(path: &Path) {
    let before = std::fs::read(path).unwrap();
    let conv = ConversationStore::new();
    conv.save_chats_in(path);
    assert!(conv.chats_problem().is_some());
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    assert_eq!(all(&conv, "s"), ["user: one"]);
    assert!(conv.flush_chats(LONG));
    // Its deletes stay to be done.
    assert!(conv.delete_chats(&["s".into()]).is_err());
    conv.forget("s");
    assert!(conv.whole_chat("s").is_none());
    conv.close_chats(false, LONG);
    assert_eq!(
        std::fs::read(path).unwrap(),
        before,
        "the file is untouched"
    );
}

#[test]
fn a_damaged_file_is_left_as_it_is_and_chats_stay_in_memory() {
    let path = file();
    std::fs::write(&path, "no database at all".repeat(500)).unwrap();
    chats_stay_in_memory(&path);
}

#[test]
fn a_file_of_a_later_version_is_left_as_it_is_and_chats_stay_in_memory() {
    let path = file();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA user_version = 2; CREATE TABLE chats (all_new TEXT);")
        .unwrap();
    drop(conn);
    chats_stay_in_memory(&path);
}

#[test]
fn what_a_driver_still_says_after_its_session_ended_goes_on_the_saved_chat() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    conv.forget("s");
    eventually("the log goes", || !conv.has_conversation("s"));
    let mut deltas = conv.subscribe();
    conv.push("s", vec![says("last words")]);
    let delta = deltas.try_recv().unwrap();
    assert!(!delta.reset, "a client keeps what it shows");
    assert_eq!(delta.seq, 2);
    assert_eq!(all(&conv, "s"), ["user: one", "agent: last words"]);
    let window = conv.snapshot_window("s", None, None, None).unwrap();
    assert_eq!((window.first_seq, window.items.len()), (1, 2));
    eventually("and is written in its turn", || !conv.has_conversation("s"));
    assert_eq!(all(&engine(&path), "s"), ["user: one", "agent: last words"]);
}

fn in_the_files(path: &Path, text: &str) -> bool {
    ["", "-wal", "-shm"].iter().any(|end| {
        let file = PathBuf::from(format!("{}{end}", path.display()));
        std::fs::read(file)
            .is_ok_and(|bytes| memchr::memmem::find(&bytes, text.as_bytes()).is_some())
    })
}

#[test]
fn a_deleted_chat_is_not_in_the_file_any_more_and_does_not_come_back() {
    let path = file();
    let conv = engine(&path);
    for id in ["gone", "kept"] {
        open(&conv, id);
        for n in 0..300 {
            let secret = format!("the {id} secret {n} {}", "x".repeat(n * 10));
            conv.push(id, vec![user(&secret), says(&secret)]);
        }
    }
    assert!(conv.flush_chats(LONG));
    assert!(in_the_files(&path, "the gone secret"));
    // Some of it is only in the log yet, the rest is being written.
    conv.push("gone", vec![user("the gone secret, unwritten")]);
    conv.delete_chats(&["gone".into()]).unwrap();
    assert!(!in_the_files(&path, "the gone secret"));
    assert!(conv.whole_chat("gone").is_none());
    assert!(!conv.has_saved("gone"));

    // Its driver is still winding down.
    conv.push("gone", vec![says("the gone secret, too late")]);
    assert!(conv.snapshot("gone").is_none());
    conv.forget("gone");
    assert!(conv.flush_chats(LONG));
    assert!(!in_the_files(&path, "the gone secret"));
    assert_eq!(all(&conv, "kept").len(), 600);

    // The same id started again is a new chat.
    open(&conv, "gone");
    conv.push("gone", vec![user("anew")]);
    assert!(conv.flush_chats(LONG));
    let next = engine(&path);
    assert_eq!(all(&next, "gone"), ["user: anew"]);
    assert_eq!(all(&next, "kept").len(), 600);
}

#[test]
fn a_chat_deleted_while_it_is_being_written_stays_deleted() {
    for _ in 0..30 {
        let path = file();
        let conv = engine(&path);
        open(&conv, "s");
        let stop = Arc::new(AtomicBool::new(false));
        let threads = [
            {
                let (conv, stop) = (conv.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        conv.push("s", vec![user("secret"), tool("t")]);
                    }
                })
            },
            {
                let (conv, stop) = (conv.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        conv.flush_chats(LONG);
                    }
                })
            },
        ];
        std::thread::sleep(Duration::from_millis(5));
        conv.delete_chats(&["s".into()]).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        stop.store(true, Ordering::Relaxed);
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(conv.whole_chat("s").is_none());
        assert!(engine(&path).load_chat("s").is_none());
    }
}

#[test]
fn a_message_taken_back_is_taken_back_from_the_store_and_numbers_go_on() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let mut second = user("two");
    if let ConversationItem::UserMessage { uuid, .. } = &mut second {
        *uuid = Some("u2".into());
    }
    conv.push("s", vec![user("one"), says("a"), second, says("b")]);
    assert!(conv.flush_chats(LONG));
    assert!(conv.truncate_before_user("s", "u2"));
    assert_eq!(all(&conv, "s"), ["user: one", "agent: a"]);
    conv.push("s", vec![user("instead")]);
    let ids = conv
        .snapshot_window("s", None, None, None)
        .unwrap()
        .item_ids;
    assert_eq!(ids, [1, 2, 5], "a number names one item for good");
    assert!(conv.flush_chats(LONG));
    let next = engine(&path);
    assert_eq!(all(&next, "s"), ["user: one", "agent: a", "user: instead"]);
}

#[test]
fn a_decision_made_just_before_the_engine_died_is_put_back_once() {
    let decision = |request: &str, call: Option<&str>, at: &str| -> Decision {
        serde_json::from_value(serde_json::json!({
            "subject": "approval", "outcome": "allowed",
            "request_id": request, "tool_use_id": call, "timestamp": at,
        }))
        .unwrap()
    };
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let said = ConversationItem::UserMessage {
        text: "go".into(),
        uuid: None,
        receipt_uuid: None,
        message_id: None,
        timestamp: Some("2026-12-31T10:00:00Z".into()),
    };
    conv.push("s", vec![said, tool("t1"), tool("t2")]);
    let saved = conv.record_decision("s", decision("r1", Some("t1"), "2026-12-31T10:00:01Z"));
    conv.close_chats(false, LONG);

    // The state database had them all at once.
    let known = vec![
        saved.unwrap(),
        // Its call was read again from a chat that begins later.
        decision("r0", Some("t0"), "2026-12-31T09:00:00Z"),
        decision("r2", Some("t2"), "2026-12-31T10:00:02Z"),
        decision("r3", None, "2026-12-31T10:00:03Z"),
        // Older than the chat's end: it was let go of, or never in there.
        decision("r4", None, "2026-12-31T09:30:00Z"),
    ];
    for _ in 0..2 {
        let conv = engine(&path);
        conv.set_decisions("s", known.clone());
        open(&conv, "s");
        let requests: Vec<String> = conv
            .snapshot("s")
            .unwrap()
            .1
            .iter()
            .filter_map(|item| match item {
                ConversationItem::Decision(d) => d.request_id.clone(),
                _ => None,
            })
            .collect();
        assert_eq!(requests, ["r1", "r2", "r3"]);
        conv.close_chats(false, LONG);
    }
}

#[test]
fn long_tool_output_is_stored_shortened_and_what_was_said_is_not() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let long = format!("start{}end", "ä".repeat(200_000));
    conv.push("s", vec![says(&long), result("t", &long)]);
    let live = conv.snapshot("s").unwrap().1;
    assert!(
        as_json(&live)[1]["content"] == long,
        "in memory it is whole"
    );
    conv.close_chats(false, LONG);
    let read = as_json(&engine(&path).whole_chat("s").unwrap().items);
    assert_eq!(read[0]["text"], long);
    let kept = read[1]["content"].as_str().unwrap();
    assert!(kept.starts_with("startä") && kept.ends_with("äend"));
    assert!(kept.contains("characters are left out here"));
    assert!(kept.len() < stored::TEXT_CAP + 200);
}

#[test]
fn a_stopping_engine_writes_everything_and_nothing_after() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    conv.close_chats(false, LONG);
    conv.push("s", vec![user("after")]);
    assert!(!conv.flush_chats(LONG));
    assert_eq!(all(&engine(&path), "s"), ["user: one"]);
}

#[test]
fn a_quiet_engine_does_not_wake_up_to_save() {
    let conv = engine(&file());
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    assert!(conv.flush_chats(LONG));
    let answered = || conv.saver().unwrap().bell.lock().answered;
    let before = answered();
    std::thread::sleep(WRITE_EVERY * 2);
    assert_eq!(answered(), before);
    assert!(conv.saver().unwrap().bell.lock().waiting.is_empty());
}
