use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::*;
use crate::session::conversation::{Decision, Step};
use crate::session::evidence::SessionUse;
use crate::session::SessionStore;

pub(in crate::session::conversation) const LONG: Duration = Duration::from_secs(20);

pub(in crate::session::conversation) fn file() -> PathBuf {
    crate::testtmp::db_path("chats")
}

/// An engine on the chats in `path`.
pub(in crate::session::conversation) fn engine(path: &Path) -> ConversationStore {
    let conv = ConversationStore::new();
    conv.save_chats_in(path, &state(path));
    assert_eq!(conv.chats_problem(), None);
    conv
}

/// One on a file that is damaged, which it may find out at once.
fn engine_on_damage(path: &Path) -> ConversationStore {
    let conv = ConversationStore::new();
    conv.save_chats_in(path, &state(path));
    conv
}

/// The session database beside the chats in `path`.
fn state(path: &Path) -> Db {
    Db::open(path.with_extension("state")).unwrap()
}

fn delete(conv: &ConversationStore, id: &str) -> anyhow::Result<Deleted> {
    conv.delete_chat(id).finish()
}

/// What spawning, resuming or reattaching does.
pub(in crate::session::conversation) fn open(conv: &ConversationStore, id: &str) {
    conv.open_chat(id, "acp", Some("/work"), conv.load_chat(id));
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
        error: None,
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

fn chat(conv: &ConversationStore, id: &str) -> Option<WholeChat> {
    conv.whole_chat(id).expect("a chat is read")
}

fn all(conv: &ConversationStore, id: &str) -> Vec<String> {
    texts(&chat(conv, id).expect("there is a chat").items)
}

/// The writer fails while this is set, as on a full disk.
pub(in crate::session::conversation) fn refuse_writes(conv: &ConversationStore, refuse: bool) {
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
    assert!(chat(&conv, "claude").is_none());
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
    conv.open_chat("s", "acp", None, loaded);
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
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    assert_eq!(conv.idle_epoch("s"), None, "it has a live log");
    conv.close_chats(false, LONG);
    let conv = engine(&path);
    let named = conv.idle_epoch("s");
    assert!(named.is_some());
    let read = conv.snapshot_window("s", None, None, Some(1)).unwrap();
    assert_eq!(read.idle_epoch, named);
    open(&conv, "s");
    conv.push("s", vec![says("two")]);
    conv.forget("s");
    eventually("the log goes", || !conv.has_conversation("s"));
    let after = conv.idle_epoch("s");
    assert!(after.is_some());
    assert_ne!(after, named);
    assert_eq!(engine(&path).idle_epoch("s"), after);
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
        assert!(!chat(conv, "s").unwrap().truncated);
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

fn notice(text: &str) -> ConversationItem {
    ConversationItem::AssistantNotice {
        text: text.into(),
        notice: true,
        timestamp: None,
    }
}

/// The ids of what a read of some `kinds` gives.
fn of_kinds(
    conv: &ConversationStore,
    kinds: &str,
    (since, before): (Option<u64>, Option<u64>),
    limit: Option<usize>,
) -> Vec<u64> {
    let kinds = Kinds::parse(kinds);
    let window = conv.read_window("s", since, before, limit, kinds.as_ref());
    let window = window.unwrap().unwrap();
    let last = conv.snapshot_window("s", None, None, Some(0)).unwrap();
    assert_eq!((window.seq, window.first_seq), (last.seq, last.first_seq));
    // Nothing streams here: an item's id is its sequence.
    assert_eq!(window.window_first_seq, window.item_ids.first().copied());
    assert_eq!(window.items.len(), window.item_ids.len());
    window.item_ids
}

/// In the log, in the store, and where a page needs both.
#[test]
fn a_read_of_some_kinds_is_as_if_there_were_no_others() {
    const ITEMS: u64 = 12_000;
    const ALL: (Option<u64>, Option<u64>) = (None, None);
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    // Every 1000th is a notice, and the one behind it what the agent says.
    let item = |n: u64| match n % 1000 {
        0 => notice(&n.to_string()),
        1 => says(&n.to_string()),
        _ => tool(&n.to_string()),
    };
    for start in (0..ITEMS).step_by(500) {
        conv.push("s", (start + 1..=start + 500).map(item).collect());
    }
    assert!(conv.flush_chats(LONG));
    let held = conv.snapshot("s").unwrap().1.len() as u64;
    assert!(held < ITEMS - 4000, "some are in the store only: {held}");
    let notices: Vec<u64> = (1..=12).map(|n| n * 1000).collect();

    let check = |conv: &ConversationStore| {
        let read = |kinds: &str, at, limit| of_kinds(conv, kinds, at, limit);
        assert_eq!(read("assistant_notice", ALL, None), notices);
        for limit in 1..=13 {
            let end = &notices[12usize.saturating_sub(limit)..];
            assert_eq!(read("assistant_notice", ALL, Some(limit)), end, "{limit}");
            // Back from the end, as a client pages.
            let (mut paged, mut before) = (Vec::new(), None);
            loop {
                let page = read("assistant_notice", (None, before), Some(limit));
                let Some(first) = page.first() else { break };
                before = Some(*first);
                paged.splice(0..0, page);
            }
            assert_eq!(paged, notices, "{limit}");
        }
        for since in [0, 999, 1000, 1001, 6999, 7000, 11_500, 12_000] {
            let after: Vec<u64> = notices.iter().copied().filter(|n| *n > since).collect();
            let at = (Some(since), None);
            assert_eq!(read("assistant_notice", at, Some(99)), after, "{since}");
        }
        let between = (Some(3000), Some(6000));
        assert_eq!(read("assistant_notice", between, None), [4000, 5000]);
        // Both go out as `assistant_text`, and are two kinds.
        assert_eq!(read("assistant_text", ALL, Some(2)), [10_001, 11_001]);
        let both = "assistant_text, assistant_notice";
        assert_eq!(read(both, ALL, Some(3)), [11_000, 11_001, 12_000]);
        assert!(read("hologram", ALL, None).is_empty());
        assert_eq!(read("hologram,assistant_notice", ALL, Some(1)), [12_000]);
    };
    check(&conv);
    // No log, then one that took up the end of the chat.
    let conv = engine(&path);
    check(&conv);
    open(&conv, "s");
    check(&conv);
}

#[test]
fn a_log_that_is_not_saved_is_read_by_kind_too() {
    let conv = ConversationStore::new();
    conv.push("s", vec![user("one"), tool("t"), notice("n"), says("two")]);
    let all = (None, None);
    assert_eq!(of_kinds(&conv, "tool_use,user_message", all, None), [1, 2]);
    assert_eq!(of_kinds(&conv, "assistant_text", all, Some(5)), [4]);
    assert!(of_kinds(&conv, "board", all, None).is_empty());
    assert_eq!(Kinds::parse(" , "), None, "no names are no filter");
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
    push(4 * MAX_CONVERSATION_ITEMS);
    assert!(!conv.history_truncated("s"));
    push(10);
    assert!(conv.history_truncated("s"));
    let chat = chat(&conv, "s").unwrap();
    assert!(chat.truncated);
    assert_eq!(chat.items.len(), 4 * MAX_CONVERSATION_ITEMS);
    let window = conv.snapshot_window("s", None, None, None).unwrap();
    assert_eq!(window.first_seq, 11);
}

/// A file that is no use to this engine, with what it must do about it.
fn chats_stay_in_memory(path: &Path) {
    let before = std::fs::read(path).unwrap();
    let conv = ConversationStore::new();
    conv.save_chats_in(path, &state(path));
    let problem = conv.chats_unavailable().unwrap().to_owned();
    let told = conv.chats_problem().unwrap();
    assert!(
        told.starts_with(&problem) && told.contains("lost"),
        "{told}"
    );
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    assert_eq!(all(&conv, "s"), ["user: one"]);
    assert!(conv.flush_chats(LONG));
    // Its deletes stay to be done.
    assert_eq!(delete(&conv, "s").unwrap(), Deleted::Later(problem));
    conv.forget("s");
    assert!(chat(&conv, "s").is_none());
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
    assert_eq!(delete(&conv, "gone").unwrap(), Deleted::Gone);
    assert!(!in_the_files(&path, "the gone secret"));
    assert!(chat(&conv, "gone").is_none());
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
        delete(&conv, "s").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        stop.store(true, Ordering::Relaxed);
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(chat(&conv, "s").is_none());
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

#[tokio::test]
async fn a_row_counts_what_the_chat_has_also_after_something_was_taken_back() {
    let path = file();
    let conv = engine(&path);
    let used = |store: &SessionStore| {
        let used = store.session_use("s");
        (used.prompts, used.tool_calls)
    };
    let store = SessionStore::new();
    store.register_managed("s", "/work", "codex");
    open(&conv, "s");
    let with_id = |text: &str| {
        let mut item = user(text);
        if let ConversationItem::UserMessage { uuid, .. } = &mut item {
            *uuid = Some(text.into());
        }
        item
    };
    let said = vec![with_id("one"), tool("a"), with_id("two"), tool("b")];
    conv.push("s", said);
    store.count_use(&conv, "s");
    assert_eq!(used(&store), (2, 2));
    assert!(conv.truncate_before_user("s", "two"));
    assert!(conv.flush_chats(LONG));

    // A row from before it was taken back, in the next engine.
    let next = engine(&path);
    store.recount_use(&next, "s");
    assert_eq!(
        used(&store),
        (2, 2),
        "nothing is known of a chat not opened"
    );
    open(&next, "s");
    store.recount_use(&next, "s");
    assert_eq!(used(&store), (1, 1));
    assert!(next.truncate_before_user("s", "one"));
    store.recount_use(&next, "s");
    assert_eq!(used(&store), (0, 0));
}

#[tokio::test]
async fn a_count_that_is_not_known_lowers_nothing() {
    let store = SessionStore::new();
    store.register_managed("s", "/work", "codex");
    let on_record = SessionUse {
        prompts: 5,
        tool_calls: 5,
        first_prompt: None,
    };
    store.raise_use("s", &on_record);
    let used = |conv: &ConversationStore| {
        store.recount_use(conv, "s");
        store.session_use("s").prompts
    };
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    assert!(conv.flush_chats(LONG));

    // It could not be read how much the chat has.
    let next = engine(&path);
    let mut chat = next.load_chat("s").unwrap();
    assert_eq!(chat.used, Some((1, 0)));
    chat.used = None;
    next.open_chat("s", "codex", None, Some(chat));
    assert_eq!(used(&next), 5);
    // Nor without a file with saved chats: this one may be older.
    let unsaved = ConversationStore::new();
    open(&unsaved, "s");
    unsaved.push("s", vec![user("two")]);
    assert_eq!(used(&unsaved), 5);

    // Said since, and not written yet.
    refuse_writes(&conv, true);
    conv.push("s", vec![user("two"), tool("a")]);
    conv.forget("s");
    open(&conv, "s");
    assert_eq!(used(&conv), 2);
}

#[test]
fn claudes_chats_and_imports_are_not_counted() {
    let conv = engine(&file());
    for (id, provider, counted) in [("s", "codex", true), ("c", "claude", false)] {
        conv.open_chat(id, provider, None, None);
        conv.push(id, vec![user("one"), tool("a")]);
        assert!(conv.flush_chats(LONG));
        let used = |counts| conv.load_end(id, 10, counts).unwrap().used;
        assert_eq!(used(true), counted.then_some((1, 1)), "{provider}");
        assert_eq!(used(false), None, "{provider}");
    }
}

#[test]
fn what_was_taken_back_does_not_come_again_with_the_session_before_it_is_written() {
    let conv = engine(&file());
    open(&conv, "s");
    let mut first = user("one");
    if let ConversationItem::UserMessage { uuid, .. } = &mut first {
        *uuid = Some("u1".into());
    }
    conv.push("s", vec![first, says("a")]);
    assert!(conv.flush_chats(LONG));
    refuse_writes(&conv, true);
    assert!(conv.truncate_before_user("s", "u1"));
    conv.forget("s");
    open(&conv, "s");
    conv.push("s", vec![user("instead")]);
    assert_eq!(all(&conv, "s"), ["user: instead"]);
    let window = conv.snapshot_window("s", None, None, None).unwrap();
    assert_eq!(window.first_seq, 3, "there is nothing before it");
    refuse_writes(&conv, false);
    assert!(conv.flush_chats(LONG));
    assert_eq!(all(&conv, "s"), ["user: instead"]);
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
    let read = as_json(&chat(&engine(&path), "s").unwrap().items);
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

/// Several chats that were saved and are at rest, each of `turns` messages
/// that name it.
fn at_rest(path: &Path, ids: &[&str], turns: usize) {
    let conv = engine(path);
    for id in ids {
        open(&conv, id);
        let secret = |n| format!("the {id} secret {n} {}", "x".repeat(200));
        conv.push(id, (0..turns).map(|n| user(&secret(n))).collect());
        assert!(conv.flush_chats(LONG));
    }
    conv.close_chats(false, LONG);
}

#[test]
fn a_delete_the_disk_refuses_leaves_the_chat_and_can_be_tried_again() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    assert!(conv.flush_chats(LONG));
    refuse_writes(&conv, true);
    conv.push("s", vec![says("not on disk yet")]);
    let before = all(&conv, "s");
    let deletion = conv.delete_chat("s");
    assert!(chat(&conv, "s").is_none(), "gone while it is deleted");
    assert!(!conv.has_saved("s") && conv.snapshot_window("s", None, None, None).is_none());
    assert!(deletion.finish().is_err());
    assert_eq!(all(&conv, "s"), before);
    refuse_writes(&conv, false);
    eventually("it is saved as ever", || !conv.has_conversation("s"));
    assert_eq!(all(&conv, "s"), before);
    // Called off for another reason.
    drop(conv.delete_chat("s"));
    assert_eq!(all(&conv, "s"), before);
    assert_eq!(delete(&conv, "s").unwrap(), Deleted::Gone);
    assert!(chat(&conv, "s").is_none());
    // At once, unless the index was being written.
    eventually("the words are gone", || {
        !in_the_files(&path, "not on disk yet")
    });
}

/// Somebody else has the file open, in the middle of a transaction.
fn meanwhile(path: &Path, sql: &str) -> rusqlite::Connection {
    let other = rusqlite::Connection::open(path).unwrap();
    other.execute_batch(sql).unwrap();
    other
}

#[test]
fn a_delete_does_not_wait_for_a_reader_and_the_text_goes_when_that_is_done() {
    let path = file();
    at_rest(&path, &["gone", "kept"], 50);
    let conv = engine(&path);
    let reader = meanwhile(&path, "BEGIN; SELECT COUNT(*) FROM items");
    let began = Instant::now();
    assert_eq!(delete(&conv, "gone").unwrap(), Deleted::Gone);
    assert!(began.elapsed() < Duration::from_secs(1));
    assert!(chat(&conv, "gone").is_none());
    assert!(in_the_files(&path, "the gone secret"));
    open(&conv, "kept");
    conv.push("kept", vec![user("saved meanwhile")]);
    assert!(conv.flush_chats(LONG));
    drop(reader);
    eventually("the text goes by itself", || {
        !in_the_files(&path, "the gone secret")
    });
}

#[test]
fn a_noted_delete_is_done_while_the_engine_runs_and_nobody_reads_the_chat_until_then() {
    let path = file();
    at_rest(&path, &["gone", "kept"], 50);
    state(&path).forget_history("gone").unwrap();
    let writer = meanwhile(&path, "BEGIN IMMEDIATE");
    let conv = engine(&path);
    assert!(!conv.has_saved("gone") && chat(&conv, "gone").is_none());
    assert!(conv.load_chat("gone").is_none());
    assert!(state(&path).history_row("gone").unwrap().is_none());
    assert_eq!(all(&conv, "kept").len(), 50);
    assert_eq!(state(&path).deleted_sessions().unwrap(), ["gone"]);
    drop(writer);
    eventually("the writer deletes it", || {
        state(&path).deleted_sessions().unwrap().is_empty()
            && !in_the_files(&path, "the gone secret")
    });
}

#[test]
fn an_id_used_again_before_its_deleted_chat_was_gone_starts_a_new_chat() {
    let path = file();
    at_rest(&path, &["s"], 50);
    state(&path).forget_history("s").unwrap();
    let writer = meanwhile(&path, "BEGIN IMMEDIATE");
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("anew")]);
    assert_eq!(all(&conv, "s"), ["user: anew"]);
    drop(writer);
    eventually("it is written", || conv.flush_chats(LONG));
    eventually("the old one is gone", || {
        !in_the_files(&path, "the s secret")
    });
    eventually("and forgotten", || {
        state(&path).deleted_sessions().unwrap().is_empty()
    });
    conv.close_chats(false, LONG);
    assert_eq!(all(&engine(&path), "s"), ["user: anew"]);
}

#[test]
fn a_note_left_over_does_not_delete_a_chat_in_use_again() {
    let path = file();
    let conv = engine(&path);
    state(&path).forget_history("s").unwrap();
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    conv.close_chats(false, LONG);
    let next = engine(&path);
    assert_eq!(all(&next, "s"), ["user: one"]);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(all(&engine(&path), "s"), ["user: one"]);
}

/// Have everything of the chats in `path` in the one file.
fn checkpoint(path: &Path) {
    let conn = rusqlite::Connection::open(path).unwrap();
    eventually("the log is emptied", || {
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            r.get::<_, i64>(0)
        })
        .is_ok_and(|busy| busy == 0)
    });
}

/// Overwrite the page `find` says, as a bad sector does.
fn damage(path: &Path, find: impl Fn(&[u8]) -> bool) {
    use std::io::{Seek, Write};
    checkpoint(path);
    let bytes = std::fs::read(path).unwrap();
    let page = bytes.chunks(4096).position(find).expect("the page");
    let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(std::io::SeekFrom::Start(page as u64 * 4096))
        .unwrap();
    file.write_all(&[0; 4096]).unwrap();
}

#[test]
fn one_damaged_page_costs_one_chat_and_is_said() {
    // In the middle of the chat, and where it begins.
    for (ids, item) in [(["a", "b", "c"], 90), (["b", "a", "c"], 0)] {
        let path = file();
        at_rest(&path, &ids, 200);
        let secret = format!("the b secret {item} ");
        damage(&path, |page| {
            memchr::memmem::find(page, secret.as_bytes()).is_some()
        });
        let conv = engine_on_damage(&path);
        assert_eq!(all(&conv, "a").len(), 200);
        assert!(conv.has_saved("b"), "it is there");
        assert!(conv.whole_chat("b").is_err(), "and not empty");
        assert!(conv.read_window("b", None, None, None, None).is_err());
        let problem = conv.chats_problem().unwrap();
        assert!(problem.contains("damaged"), "{problem}");

        for id in ["a", "c"] {
            state(&path).forget_history(id).unwrap();
        }
        state(&path).forget_history("b").unwrap();
        let conv = engine_on_damage(&path);
        eventually("the others are deleted", || {
            state(&path).deleted_sessions().unwrap() == ["b"]
        });
        for id in ["a", "c"] {
            // The index may be reading them.
            eventually("their text is gone", || {
                !in_the_files(&path, &format!("the {id} secret"))
            });
        }
        eventually("and it is said that one is not", || {
            conv.chats_problem().is_some()
        });
        assert!(chat(&conv, "b").is_none(), "nobody reads it");
    }
}

#[test]
fn a_chat_in_a_damaged_part_is_given_up_and_the_others_are_still_saved() {
    let path = file();
    at_rest(&path, &["a", "between", "b"], 2_000);
    checkpoint(&path);
    // The page of the index where new items of `a` go.
    let page = {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let mut leaves = conn
            .prepare(
                "SELECT pageno, ncell FROM dbstat
                  WHERE name = 'sqlite_autoindex_items_1' AND pagetype = 'leaf' ORDER BY path",
            )
            .unwrap();
        let leaves = leaves
            .query_map([], |r| {
                Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)?))
            })
            .unwrap();
        let mut entries = 0;
        let mut leaves = leaves.map(Result::unwrap);
        leaves
            .find(|(_, cells)| {
                // One more is in the page above.
                entries += cells + 1;
                entries > 2_000
            })
            .unwrap()
            .0
    };
    let whole = std::fs::read(&path).unwrap();
    let damaged = whole.chunks(4096).nth(page - 1).unwrap().to_owned();
    damage(&path, |page| page == damaged);
    let conv = engine_on_damage(&path);
    for id in ["a", "b"] {
        open(&conv, id);
        conv.push(id, vec![user("more")]);
    }
    assert!(conv.flush_chats(LONG), "nothing is waited for");
    let problem = conv.chats_problem().unwrap();
    assert!(problem.contains("no longer be saved"), "{problem}");
    assert_eq!(all(&conv, "a").last().unwrap(), "user: more");
    conv.close_chats(false, LONG);
    assert_eq!(all(&engine_on_damage(&path), "b").len(), 2_001);
}

/// Everything the file holds of `id`.
fn in_the_store(path: &Path, id: &str) -> Vec<String> {
    let file = rusqlite::Connection::open(path).unwrap();
    let mut all = file
        .prepare(
            "SELECT c.revision || ' ' || c.seq || ' ' || i.id || i.body
               FROM chats c JOIN items i ON i.chat = c.rowid WHERE session_id = ?1 ORDER BY i.id",
        )
        .unwrap();
    let all = all.query_map([id], |r| r.get(0)).unwrap();
    all.collect::<Result<_, _>>().unwrap()
}

#[test]
fn a_chat_of_a_provider_a_later_version_saves_is_left_as_it_is() {
    let path = file();
    at_rest(&path, &["another agent", "copilot"], 2);
    drop(meanwhile(&path, "UPDATE chats SET provider = session_id"));
    let before = in_the_store(&path, "another agent");
    assert!(!before.is_empty());

    let conv = engine(&path);
    assert!(!conv.has_saved("another agent"));
    assert!(conv.load_chat("another agent").is_none());
    assert!(chat(&conv, "another agent").is_none());
    let found = |words: &str| {
        let words = workspacer_kernel::search_text::Words::new(words);
        let found = conv.search(&words, None, 30, &Default::default()).unwrap();
        found.hits.len()
    };
    assert_eq!((found("agent secret"), found("copilot secret")), (0, 2));
    assert!(state(&path).history_row("another agent").unwrap().is_none());
    conv.push("another agent", vec![user("heard here")]);
    assert_eq!(found("heard here"), 1);
    conv.push("copilot", vec![user("goes on")]);
    assert!(!conv.is_saved("another agent"));
    assert_eq!(all(&conv, "another agent"), ["user: heard here"]);
    assert!(conv.flush_chats(LONG));
    conv.forget("another agent");
    assert!(chat(&conv, "another agent").is_none());
    assert_eq!(in_the_store(&path, "another agent"), before);
    assert_eq!(all(&conv, "copilot").last().unwrap(), "user: goes on");

    // A delete the disk refuses takes nothing, and one it does not all of it.
    refuse_writes(&conv, true);
    assert!(delete(&conv, "another agent").is_err());
    drop(conv.delete_chat("another agent"));
    refuse_writes(&conv, false);
    conv.close_chats(false, LONG);
    assert_eq!(in_the_store(&path, "another agent"), before);
    let conv = engine(&path);
    assert_eq!(delete(&conv, "another agent").unwrap(), Deleted::Gone);
    assert!(in_the_store(&path, "another agent").is_empty());
    // The id is free: what is started under it is shown.
    conv.push("another agent", vec![user("anew")]);
    assert_eq!(all(&conv, "another agent"), ["user: anew"]);
}

#[test]
fn a_chat_another_engine_writes_is_not_written_over() {
    let path = file();
    at_rest(&path, &["s"], 1);
    let (first, second) = (engine(&path), engine(&path));
    for conv in [&first, &second] {
        open(conv, "s");
        open(conv, "own");
    }
    first.push("s", vec![user("from the first")]);
    assert!(first.flush_chats(LONG));
    second.push("s", vec![user("from the second")]);
    second.push("own", vec![user("not in question")]);
    assert!(second.flush_chats(LONG));
    let problem = second.chats_problem().unwrap();
    assert!(problem.contains("another Workspacer engine"), "{problem}");
    assert_eq!(all(&second, "s").last().unwrap(), "user: from the second");
    first.push("s", vec![says("and on")]);
    assert!(first.flush_chats(LONG));
    assert_eq!(first.chats_problem(), None);

    // Its session over, the file's chat is what there is, and goes on.
    second.forget("s");
    assert_eq!(second.chats_problem(), None);
    let saved = all(&second, "s");
    assert_eq!(saved[1..], ["user: from the first", "agent: and on"]);
    open(&second, "s");
    second.push("s", vec![user("resumed")]);
    assert!(second.flush_chats(LONG));
    assert_eq!(second.chats_problem(), None);
    let next = engine(&path);
    assert_eq!(all(&next, "s").last().unwrap(), "user: resumed");
    assert_eq!(all(&next, "own"), ["user: not in question"]);
}

/// An engine that was killed right after it had said why an agent is gone.
#[test]
fn a_notice_the_chat_ends_in_is_not_said_again() {
    let path = file();
    let say = |conv: &ConversationStore, notice: &str| {
        crate::providers::say(conv, "s", notice.to_owned());
    };
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("go")]);
    say(&conv, "cut off");
    say(&conv, "not sent");
    conv.close_chats(true, LONG);
    let conv = engine(&path);
    open(&conv, "s");
    say(&conv, "cut off");
    say(&conv, "not sent");
    assert_eq!(all(&conv, "s").len(), 3);
    conv.push("s", vec![user("on")]);
    say(&conv, "cut off");
    assert_eq!(all(&conv, "s").len(), 5);
}
