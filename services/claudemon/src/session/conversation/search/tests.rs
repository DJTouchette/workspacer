use std::path::Path;

use serde_json::json;

use super::super::import::tests::Transcript;
use super::super::saving::tests::{engine, file, open, says, tool, user, LONG};
use super::super::saving::Deleted;
use super::super::{child_chat, ConversationStore};
use super::*;

fn look(conv: &ConversationStore, query: &str) -> Found {
    let words = Words::new(query);
    conv.search(&words, None, 100, &Stop::default()).unwrap()
}

/// The snippets of what is found.
fn finds(conv: &ConversationStore, query: &str) -> Vec<String> {
    let mut found: Vec<_> = { look(conv, query).hits.into_iter() }
        .map(|hit| hit.snippet)
        .collect();
    found.sort();
    found
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LONG;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn written(conv: &ConversationStore) {
    assert!(conv.flush_chats(LONG));
}

/// Index everything now, also what may go on.
pub(crate) fn index_all(conv: &ConversationStore) {
    written(conv);
    let saver = conv.saver().unwrap();
    let mut reader = saver.db.reader().unwrap();
    loop {
        let behind = reader.behind().unwrap();
        if behind.is_empty() {
            return;
        }
        for (chat, ..) in behind {
            if let Some(part) = reader.next_part(chat, true, said_in).unwrap() {
                saver.db.writer().index(&part).unwrap();
            }
        }
    }
}

/// [`index_all`] as in a long chat: what comes next is a part of its own, and
/// nothing reads these messages again on its account.
pub(crate) fn index_all_for_good(conv: &ConversationStore) {
    index_all(conv);
    let full = "UPDATE search_parts SET bytes = 1000000";
    conv.hold_writer().connection().execute_batch(full).unwrap();
}

/// How a search for each thing said in the chat `key` differs from a look at
/// every message of it. What is in no message any more is in one of them, or is
/// found as well, and the index has nothing of what is not there any more.
pub(crate) fn search_differs(conv: &ConversationStore, key: &str) -> Option<String> {
    let stale = conv.saver().unwrap().db.reader().unwrap().of_nothing();
    if !stale.is_empty() {
        return Some(format!("the index still has the deleted {stale:?}"));
    }
    let chat = conv.snapshot_window(key, None, None, Some(100_000))?;
    let all: Vec<(u64, String)> = { chat.item_ids.iter().zip(&chat.items) }
        .filter_map(|(id, item)| Some((*id, said(item)?.1)))
        .collect();
    let mut asked = std::collections::HashSet::new();
    for (_, text) in &all {
        // The beginning alone finds others of the same turn too.
        for query in [text.as_str(), text.split(' ').next().unwrap_or_default()] {
            let words = Words::new(&format!("\"{query}\""));
            if !words.is_enough() || !asked.insert(query.to_owned()) {
                continue;
            }
            let there = { all.iter() }.filter(|(_, text)| words.all_in(&fold(text)));
            let there: Vec<u64> = there.map(|(id, _)| *id).collect();
            let found = conv.search(&words, None, 1000, &Stop::default()).unwrap();
            let hits = found.hits.iter().filter(|hit| hit.session_id == key);
            let hits: Vec<u64> = hits.map(|hit| hit.item).collect();
            let is_right = hits.iter().all(|id| there.contains(id))
                // More for the moment that some are only in memory.
                && hits.len() >= there.len().min(PER_CHAT)
                && found.left_out == 0;
            if !is_right {
                return Some(format!("{query:?} is in {there:?}, and found in {hits:?}"));
            }
        }
    }
    None
}

fn sql(path: &Path, statement: &str) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.busy_timeout(LONG).unwrap();
    conn.execute_batch(statement).unwrap();
}

fn text(path: &Path, what: &str) -> String {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row(&format!("SELECT {what}"), [], |r| r.get(0))
        .unwrap()
}

fn count(path: &Path, what: &str) -> i64 {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row(&format!("SELECT COUNT(*) FROM {what}"), [], |r| r.get(0))
        .unwrap()
}

const EVERYTHING: &[&str] = &[
    "Fix the FLAKY   parser\nin src/store/chats.rs, foo.bar() fails with E0382",
    "C++ and snake_case_name, issue #123 (or #1234), it's \"quoted text\"",
    "\u{dc}ber die Stra\u{df}e nach caf\u{e9}, na\u{ef}ve \u{1ec7} \u{0130}stanbul",
    "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{691c}\u{7d22}\u{3092}\u{8a66}\u{3059}\u{3001}\u{4e2d}\u{6587}\u{641c}\u{7d22}\u{6d4b}\u{8bd5}",
    "a b c \u{1f600}\u{1f600} x\u{0301}y 100% https://example.com/a?b=c&d",
    "ok",
    "aaa aaaa aaaaa",
];

/// Whatever is typed, the index must not lose a message that a look at every
/// one finds: with it, without it, and with only a part in it.
#[test]
fn the_index_finds_what_looking_at_every_message_finds() {
    let conv = engine(&file());
    open(&conv, "s");
    for text in EVERYTHING {
        conv.push("s", vec![user(text), tool("t")]);
    }
    written(&conv);
    let new = ["nothing of note", "new words"];
    let mut queries: Vec<String> = Vec::new();
    for text in EVERYTHING {
        let chars: Vec<char> = text.chars().collect();
        for length in [1, 2, 3, 4, 7, 12] {
            queries.extend(chars.windows(length).map(|part| part.iter().collect()));
        }
    }
    queries.extend(
        [
            "flaky",
            "FLAKY PARSER",
            "\"flaky parser\"",
            "parser flaky",
            "foo.bar()",
            "c++",
            "#123",
            "snake_case",
            "strasse",
            "uber cafe",
            "naive",
            "istanbul",
            "\"",
            "'",
            "*",
            "aaaa aaa",
            "fix quoted",
            "chats.rs e0382",
            "\u{691c}\u{7d22}",
            "\u{641c}\u{7d22}\u{6d4b}\u{8bd5}",
        ]
        .map(String::from),
    );
    let check = |said: &[&str], when: &str| {
        let folded: Vec<_> = said.iter().map(|text| fold(text)).collect();
        for query in &queries {
            let words = Words::new(query);
            if words.is_empty() {
                continue;
            }
            let all = folded.iter().filter(|text| words.all_in(text)).count();
            // PER_CHAT is less than all of them.
            let found = look(&conv, query).hits.len();
            assert_eq!(found, all.min(PER_CHAT), "{query:?} {when}");
        }
    };
    check(EVERYTHING, "before anything is indexed");
    index_all(&conv);
    check(EVERYTHING, "from the index");
    conv.push("s", vec![says(new[0]), user(new[1])]);
    written(&conv);
    check(
        &[EVERYTHING, &new].concat(),
        "with something new behind the index",
    );
}

#[test]
fn only_what_somebody_said_is_found() {
    let conv = engine(&file());
    open(&conv, "s");
    let item = |value| serde_json::from_value::<ConversationItem>(value).unwrap();
    conv.push(
        "s",
        vec![
            user("marker by the user"),
            tool("marker by a tool"),
            item(json!({"kind": "decision", "subject": "question", "outcome": "answered", "questions": [
                {"question": "Which marker?", "options": ["marker not taken", "red"], "answer": "the red marker"}]})),
            item(json!({"kind": "decision", "subject": "approval", "outcome": "denied", "summary": "echo marker", "note": "no marker there"})),
            item(json!({"kind": "decision", "subject": "approval", "outcome": "blocked", "note": "a rule about the marker"})),
            item(json!({"kind": "tool_result", "tool_use_id": "t", "content": "marker in a result", "is_error": false})),
            item(json!({"kind": "reasoning", "item_id": "r", "text": "marker in a thought"})),
            item(json!({"kind": "assistant_notice", "notice": true, "text": "marker in a notice"})),
            item(json!({"kind": "command_output", "output": "marker in an output"})),
            item(json!({"kind": "slash_command", "name": "review", "args": "marker in a command"})),
            says("marker by the agent"),
            user("[fleet] session:abc (Juno, the user's assistant) says:\nmarker by Juno"),
            user("[fleet] Reports from agents you started:\n- marker in a report\nWrite to the user only when it is done; otherwise answer only: Noted."),
            user("[Request interrupted by user]\nI typed a marker after it"),
            user("<command-line>make marker zqaax</command-line>"),
            user("<command-name>/x</command-name>\n<command-args>marker in the CLI's own</command-args>"),
        ],
    );
    let said = [
        "/review marker in a command",
        "<command-line>make marker zqaax</command-line>",
        "Which marker? the red marker",
        "[Request interrupted by user] I typed a marker after it",
        "marker by Juno",
        "marker by the agent",
        "marker by the user",
        "no marker there",
    ];
    // Of one chat only the best are shown.
    let check = |when: &str| {
        let each = [
            "\"a command\"",
            "\"the agent\"",
            "\"by the user\"",
            "typed",
            "zqaax",
            "there",
            "which red",
            "juno",
        ];
        let mut found: Vec<_> = each
            .iter()
            .flat_map(|of| finds(&conv, &format!("marker {of}")))
            .collect();
        found.sort();
        assert_eq!(found, said, "{when}");
        for never in [
            "tool",
            "result",
            "thought",
            "notice",
            "output",
            "echo",
            "rule",
            "taken",
            "assistant",
            "report",
            "own",
        ] {
            assert_eq!(finds(&conv, &format!("marker {never}")), [""; 0], "{when}");
        }
        assert_eq!(look(&conv, "juno").hits[0].kind, "assistant", "{when}");
        let best = look(&conv, "marker").hits;
        assert_eq!(
            best.iter().map(|hit| hit.more).collect::<Vec<_>>(),
            [false, false, true]
        );
    };
    check("from memory");
    written(&conv);
    check("from the file");
    index_all(&conv);
    check("from the index");
}

/// The Hub knows when it was an agent that wrote the first message.
#[test]
fn a_match_says_when_nothing_was_asked_before_it() {
    let conv = engine(&file());
    for key in ["s", &child_chat("s", "a1")] {
        open(&conv, key);
        let asked = ["a walrus task", "another walrus"];
        conv.push(
            key,
            asked
                .iter()
                .flat_map(|text| [user(text), says("A walrus.")])
                .collect(),
        );
    }
    let check = |when: &str| {
        let hits = look(&conv, "walrus task").hits;
        let opens: Vec<_> = { hits.iter() }
            .map(|hit| (hit.agent_id.as_deref(), hit.kind, hit.opening.as_deref()))
            .collect();
        assert!(
            opens.contains(&(None, "user", Some("a walrus task"))),
            "{when} {opens:?}"
        );
        // Nobody else than the agent talks to its subagent.
        assert!(
            opens.contains(&(Some("a1"), "assistant", None)),
            "{when} {opens:?}"
        );
        assert_eq!(
            look(&conv, "another walrus").hits[0].opening,
            None,
            "{when}"
        );
    };
    check("from memory");
    written(&conv);
    check("from the file");
    index_all(&conv);
    check("from the index");
}

#[test]
fn a_reply_is_found_while_it_streams_and_costs_the_index_nothing() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("go on")]);
    index_all(&conv);
    let before = count(&path, "search_parts");
    for part in ["The first ", "words, then ", "the zebra", " and more"] {
        conv.push("s", vec![says(part)]);
        // Some of it is in the file and all of it in memory: one match.
        if part == "words, then " {
            written(&conv);
        }
    }
    assert_eq!(
        finds(&conv, "zebra"),
        ["The first words, then the zebra and more"]
    );
    written(&conv);
    let hits = look(&conv, "zebra").hits;
    assert_eq!((hits.len(), hits[0].item), (1, 2));
    assert_eq!(count(&path, "search_parts"), before);
}

#[test]
fn what_is_taken_back_is_not_found_and_what_replaces_it_is() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    for n in 0..5 {
        conv.push(
            "s",
            vec![user(&format!("question {n}")), says(&format!("answer {n}"))],
        );
    }
    index_all(&conv);
    // As a rewind does it, by whichever build.
    sql(
        &path,
        "DELETE FROM items WHERE id >= 5; UPDATE chats SET seq = seq + 1, revision = revision + 1",
    );
    assert_eq!(count(&path, "search_index"), 0, "the part went with it");
    assert_eq!(finds(&conv, "question"), ["question 0", "question 1"]);
    sql(
        &path,
        r#"UPDATE items SET body = '{"text":"another first"}' WHERE id = 1"#,
    );
    index_all(&conv);
    assert_eq!(finds(&conv, "question"), ["question 1"]);
    assert_eq!(finds(&conv, "another"), ["another first"]);
}

#[test]
fn clearing_what_a_tool_answered_does_not_touch_the_index() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("run it"), tool("t"), says("done")]);
    index_all(&conv);
    let before = count(&path, "search_index");
    sql(&path, "UPDATE items SET body = '{}' WHERE kind = 'tool_use'; DELETE FROM items WHERE kind = 'tool_use'");
    assert_eq!(count(&path, "search_index"), before);
    let upto = count(&path, "search_chats WHERE upto = 4 AND seq = 3");
    assert_eq!(upto, 1);
}

#[test]
fn a_long_chat_is_indexed_in_parts_and_loses_only_those_after_a_rewind() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let filler = "lorem ipsum dolor sit amet ".repeat(400);
    for n in 0..60 {
        conv.push(
            "s",
            vec![user(&format!("word{n:02} {filler}")), says("yes")],
        );
    }
    index_all(&conv);
    let parts = count(&path, "search_parts");
    assert!((4..=7).contains(&parts), "{parts}");
    for n in [0, 17, 59] {
        assert_eq!(look(&conv, &format!("word{n:02}")).hits.len(), 1);
    }
    sql(&path, "DELETE FROM items WHERE id > 60");
    let left = count(&path, "search_parts");
    assert!(left > 0 && left < parts, "{left} of {parts}");
    assert_eq!(look(&conv, "word17").hits.len(), 1);
    assert_eq!(look(&conv, "word59").hits.len(), 0);
}

#[test]
fn a_fork_and_a_subagents_chat_are_found_as_their_own() {
    let conv = engine(&file());
    open(&conv, "s");
    conv.push("s", vec![user("the common beginning"), says("yes")]);
    written(&conv);
    conv.copy_chat("s", "fork", None, None).unwrap();
    let child = child_chat("s", "helper");
    open(&conv, &child);
    conv.push(&child, vec![user("the common task")]);
    index_all(&conv);
    let mut found: Vec<_> = { look(&conv, "common").hits.into_iter() }
        .map(|hit| (hit.session_id, hit.agent_id))
        .collect();
    found.sort();
    let of = |id: &str, agent: Option<&str>| (id.to_owned(), agent.map(str::to_owned));
    assert_eq!(
        found,
        [of("fork", None), of("s", None), of("s", Some("helper"))]
    );
    conv.delete_chat("s").finish().unwrap();
    assert_eq!(finds(&conv, "common"), ["the common beginning"]);
}

fn named(uuid: &str, text: &str) -> ConversationItem {
    ConversationItem::UserMessage {
        text: text.into(),
        uuid: Some(uuid.into()),
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    }
}

/// An import adds, takes back and leaves out like anybody who writes, though it
/// dates a chat to when something was said in it.
/// As an engine saved and indexed it that did not know of Claude's mark.
#[test]
fn a_message_saved_with_claudes_mark_is_found_by_its_words_alone() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![named("u1", "one")]);
    written(&conv);
    let marked =
        "\n\n<pasted_content id=\"da83\">\nmend the fence\n</pasted_content id=\"da83\">\n";
    let body = json!({ "text": marked, "uuid": "u1" });
    sql(&path, &format!("UPDATE items SET body = '{body}'"));
    let raw = |_: &str, body: &str| {
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        Some(body["text"].as_str().unwrap().to_owned())
    };
    let db = &conv.saver().unwrap().db;
    let chat = db.reader().unwrap().behind().unwrap()[0].0;
    let part = db.reader().unwrap().next_part(chat, true, raw).unwrap();
    db.writer().index(&part.unwrap()).unwrap();
    assert!(db.reader().unwrap().behind().unwrap().is_empty());
    assert_eq!(finds(&conv, "fence mend"), ["mend the fence"]);
    assert!(finds(&conv, "pasted").is_empty());
}

#[test]
fn what_an_import_adds_is_found_and_what_it_takes_back_is_not() {
    let path = file();
    let conv = engine(&path);
    let mut transcript = Transcript::new();
    transcript.says("u1", "the walnut");
    transcript.replies("a1", "a walnut it is");
    let there = transcript.tip.clone();
    transcript.says("u2", "the hazelnut");
    for n in 0..PARTS_OF_AN_IMPORT {
        transcript.replies(&format!("h{n}"), &format!("hazelnut number {n}"));
    }
    transcript.import(&conv, "s");
    assert_eq!(finds(&conv, "walnut"), ["a walnut it is", "the walnut"]);
    assert_eq!(finds(&conv, "hazelnut").len(), PER_CHAT);
    index_all(&conv);
    assert_eq!(finds(&conv, "\"hazelnut number 1201\"").len(), 1);
    // The user went back, outside of Workspacer.
    transcript.tip = there;
    transcript.says("u3", "the almond");
    transcript.import(&conv, "s");
    for when in ["before", "after"] {
        assert!(finds(&conv, "hazelnut").is_empty(), "{when} it is indexed");
        assert_eq!(finds(&conv, "almond"), ["the almond"]);
        assert_eq!(finds(&conv, "walnut").len(), 2);
        index_all(&conv);
    }
    // Not at once while somebody else reads the file.
    eventually("nothing of it is left", || !on_disk(&path, b"hazelnut"));
}

/// More items than one part of an import has.
const PARTS_OF_AN_IMPORT: usize = 1300;

#[test]
fn a_fork_up_to_a_message_has_only_what_is_before_it() {
    let conv = engine(&file());
    Transcript::conversation().import(&conv, "s");
    index_all(&conv);
    conv.copy_chat("s", "fork", Some("u2"), None).unwrap();
    for when in ["before", "after"] {
        assert_eq!(look(&conv, "first").hits.len(), 2, "{when} it is indexed");
        let of = look(&conv, "second").hits;
        assert_eq!(of.len(), 1, "{when} it is indexed");
        assert_eq!(of[0].session_id, "s");
        index_all(&conv);
    }
}

/// As with what an older engine had added a second time.
#[test]
fn an_item_that_is_taken_out_or_gets_its_id_is_found_as_before_or_not_at_all() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    for n in 0..4 {
        conv.push("s", vec![user(&format!("walnut {n}"))]);
    }
    index_all(&conv);
    let ids = [(3, "u:three".to_owned())];
    conv.hold_writer().name("s", &[2, 4], &ids).unwrap();
    for when in ["before", "after"] {
        let found = finds(&conv, "walnut");
        assert_eq!(found, ["walnut 0", "walnut 2"], "{when} it is indexed");
        index_all(&conv);
    }
    let before = count(&path, "search_index");
    let ids = [(3, "u:four".to_owned())];
    conv.hold_writer().name("s", &[], &ids).unwrap();
    assert_eq!(
        count(&path, "search_index"),
        before,
        "its words are as before"
    );
    assert_eq!(finds(&conv, "walnut"), ["walnut 0", "walnut 2"]);
}

/// The writer may be at something else, or the disk refuse.
#[test]
fn what_was_taken_back_is_not_found_while_it_is_still_in_the_file() {
    let conv = engine(&file());
    open(&conv, "s");
    conv.push("s", vec![named("u1", "the walnut"), says("yes")]);
    conv.push("s", vec![named("u2", "the hazelnut")]);
    // More than are shown of a chat.
    conv.push("s", vec![says("a walnut, a walnut"); 2 * PER_CHAT]);
    index_all(&conv);
    let writer = conv.hold_writer();
    conv.truncate_before_user("s", "u2");
    conv.push("s", vec![named("u3", "the almond")]);
    for (word, found) in [("walnut", 1), ("hazelnut", 0), ("almond", 1)] {
        assert_eq!(look(&conv, word).hits.len(), found, "{word}");
    }
    drop(writer);
}

fn on_disk(path: &Path, text: &[u8]) -> bool {
    ["", "-wal"].iter().any(|end| {
        let mut name = path.as_os_str().to_owned();
        name.push(end);
        let bytes = std::fs::read(name).unwrap_or_default();
        memchr::memmem::find(&bytes, text).is_some()
    })
}

/// The index has no words to look for, but numbers for two characters.
fn as_indexed(a: char, b: char) -> [u8; 6] {
    let pair = 1_i64 << 42 | (a as i64) << 21 | b as i64;
    pair.to_be_bytes()[2..].try_into().unwrap()
}

#[test]
fn a_delete_leaves_neither_the_text_nor_its_index_on_the_disk() {
    let path = file();
    let conv = engine(&path);
    for (id, rare) in [("gone", "\u{2603}\u{2604}"), ("kept", "\u{2605}\u{2606}")] {
        open(&conv, id);
        let text = format!("{id}marker {rare} {}", "some more ".repeat(2000));
        conv.push(id, vec![user(&text), says("yes")]);
    }
    index_all(&conv);
    let gone = as_indexed('\u{2603}', '\u{2604}');
    assert!(on_disk(&path, b"gonemarker") && on_disk(&path, &gone));
    conv.delete_chat("gone").finish().unwrap();
    assert!(!on_disk(&path, b"gonemarker") && !on_disk(&path, &gone));
    let kept = as_indexed('\u{2605}', '\u{2606}');
    assert!(on_disk(&path, b"keptmarker") && on_disk(&path, &kept));
    assert_eq!(count(&path, "search_chats"), 1);
}

#[test]
fn a_rewind_leaves_nothing_of_what_it_took_back_on_the_disk() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let sent = |uuid: &str, text: &str| -> ConversationItem {
        serde_json::from_value(json!({"kind": "user_message", "text": text, "uuid": uuid})).unwrap()
    };
    conv.push(
        "s",
        vec![
            sent("u1", "stays"),
            says("yes"),
            sent("u2", "takenback \u{2603}\u{2604}"),
            says("no"),
        ],
    );
    index_all(&conv);
    assert!(on_disk(&path, b"takenback"));
    conv.truncate_before_user("s", "u2");
    written(&conv);
    eventually("it is off the disk", || {
        !on_disk(&path, b"takenback") && !on_disk(&path, &as_indexed('\u{2603}', '\u{2604}'))
    });
    assert_eq!(finds(&conv, "takenback"), [""; 0]);
    assert_eq!(finds(&conv, "stays"), ["stays"]);
}

#[test]
fn the_pages_of_a_search_have_every_match_once() {
    let conv = engine(&file());
    for n in 0..250 {
        let id = format!("s{n}");
        open(&conv, &id);
        conv.push(&id, vec![user(&format!("needle {n}"))]);
    }
    index_all(&conv);
    let (mut from, mut seen, mut pages) = (None, HashSet::new(), 0);
    loop {
        let page = conv
            .search(&Words::new("needle"), from, 30, &Stop::default())
            .unwrap();
        assert!(page.hits.len() <= 30);
        for hit in page.hits {
            assert!(
                seen.insert(hit.session_id.clone()),
                "{} twice",
                hit.session_id
            );
        }
        pages += 1;
        match page.next {
            // As it comes back from a client.
            Some(next) => from = Some(next.to_string().parse().unwrap()),
            None => break,
        }
    }
    assert_eq!(seen.len(), 250);
    assert!(pages >= 9);
}

/// The chats are gone through from the one used last. Whoever searches wants
/// all that was there when he began, whatever is said and deleted meanwhile.
#[test]
fn chats_that_change_between_the_pages_hide_no_match_and_repeat_none_of_others() {
    let conv = engine(&file());
    let all: Vec<String> = (0..300).map(|n| format!("s{n}")).collect();
    for id in &all {
        open(&conv, id);
        conv.push(id, vec![user(&format!("needle in {id}"))]);
    }
    index_all(&conv);
    let words = Words::new("needle");
    let (mut from, mut seen, mut used) = (None, Vec::new(), Vec::new());
    for page in 0.. {
        let found = conv.search(&words, from, 30, &Stop::default()).unwrap();
        seen.extend(found.hits.into_iter().map(|hit| hit.session_id));
        let Some(next) = found.next else { break };
        from = Some(next);
        if page == 1 {
            // One that was shown, and the others of this group and the next.
            used = vec![seen[0].clone()];
            used.extend(
                all.iter()
                    .filter(|id| !seen.contains(id))
                    .step_by(40)
                    .cloned(),
            );
            for id in &used {
                conv.push(id, vec![says("and more")]);
            }
            written(&conv);
            conv.delete_chat(&seen[1]).finish().unwrap();
        }
    }
    let mut missing = all.iter().filter(|id| !seen.contains(id)).peekable();
    assert!(
        missing.peek().is_none(),
        "{:?}",
        missing.collect::<Vec<_>>()
    );
    let others = seen.iter().filter(|id| !used[..1].contains(id));
    assert_eq!(others.count(), 299, "none of them twice");
}

/// What an import adds was said before the search began, and puts the chat
/// between ones that were gone through already.
#[test]
fn a_chat_that_an_import_adds_to_between_the_pages_is_not_left_out() {
    let path = file();
    let conv = engine(&path);
    let mut transcript = Transcript::new();
    transcript.says("u1", "needle in the old one");
    transcript.import(&conv, "old");
    for n in 0..300 {
        let id = format!("s{n}");
        open(&conv, &id);
        conv.push(&id, vec![user(&format!("needle in {id}"))]);
    }
    index_all(&conv);
    sql(&path, "UPDATE chats SET updated_at = rowid");
    let words = Words::new("needle");
    let first = conv.search(&words, None, 250, &Stop::default()).unwrap();
    assert!(first.hits.iter().all(|hit| hit.session_id != "old"));
    transcript.says("u2", "it went on");
    transcript.import(&conv, "old");
    sql(
        &path,
        "UPDATE chats SET updated_at = 1000 WHERE session_id = 'old'",
    );
    let (mut from, mut old) = (first.next, 0);
    while let Some(place) = from {
        let found = (conv.search(&words, Some(place), 250, &Stop::default())).unwrap();
        old += found
            .hits
            .iter()
            .filter(|hit| hit.session_id == "old")
            .count();
        from = found.next;
    }
    assert_eq!(old, 1);
}

/// A chat shows its best three, and what is new in it ranks above what was there.
/// Neither that nor what an import adds may take the place of a match that is
/// still to come.
#[test]
fn what_a_chat_says_or_gets_between_the_pages_does_not_hide_its_older_match() {
    // Where the rest takes more pages, and where it is all on the next one.
    for limit in [2, 5] {
        older_matches_come(limit);
    }
}

fn older_matches_come(limit: usize) {
    let says_now = |text: &str| ConversationItem::AssistantText {
        text: text.into(),
        message_id: None,
        timestamp: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .ok(),
        error: None,
    };
    let conv = engine(&file());
    let mut transcript = Transcript::new();
    transcript.says("u1", "needle in the old one");
    transcript.import(&conv, "imported");
    open(&conv, "busy");
    conv.push("busy", vec![says_now("needle in the busy one")]);
    written(&conv);
    std::thread::sleep(Duration::from_millis(20));
    for n in 0..5 {
        let id = format!("s{n}");
        open(&conv, &id);
        conv.push(&id, vec![says_now("needle")]);
    }
    index_all(&conv);
    let words = Words::new("needle");
    let page = |from| conv.search(&words, from, limit, &Stop::default()).unwrap();
    let texts = |found: &Found| -> Vec<String> {
        found.hits.iter().map(|hit| hit.snippet.clone()).collect()
    };
    let first = page(None);
    let mut seen = texts(&first);
    assert!(seen.iter().all(|text| text == "needle"), "{seen:?}");
    std::thread::sleep(Duration::from_millis(20));
    for n in 0..4 {
        // Of one chat all in a row would be one message.
        conv.push("busy", vec![says_now("needle"), user("go on")]);
        transcript.says(&format!("v{n}"), "needle");
    }
    transcript.import(&conv, "imported");
    let mut from = first.next;
    while let Some(place) = from {
        // Saved or not yet, it is the same.
        let found = page(Some(place));
        seen.extend(texts(&found));
        from = found.next;
    }
    for old in ["needle in the old one", "needle in the busy one"] {
        assert_eq!(
            seen.iter().filter(|text| *text == old).count(),
            1,
            "{seen:?}"
        );
    }
    let of_busy = look(&conv, "needle").hits.into_iter();
    assert_eq!(of_busy.filter(|hit| hit.session_id == "busy").count(), 3);
}

#[test]
fn a_chat_that_goes_on_all_the_time_is_indexed_too() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    for n in 0..200 {
        conv.push("s", vec![user(&format!("short {n}"))]);
    }
    written(&conv);
    let mut reader = conv.saver().unwrap().db.reader().unwrap();
    let part = reader.next_part(1, false, said_in).unwrap();
    // Or somebody was faster.
    let is_indexed = count(&path, "search_parts") > 0;
    assert!(part.is_some() || is_indexed, "though somebody works in it");
}

#[test]
fn words_side_by_side_and_new_ones_come_first() {
    let conv = engine(&file());
    let at = |text: &str, day: &str| -> ConversationItem {
        serde_json::from_value(
            json!({"kind": "user_message", "text": text, "timestamp": format!("{day}T10:00:00Z")}),
        )
        .unwrap()
    };
    for (id, text, day) in [
        ("apart", "the parser was not flaky", "2026-06-02"),
        ("old", "a flaky parser", "2025-01-01"),
        ("new", "a flaky parser", "2026-06-02"),
    ] {
        open(&conv, id);
        conv.push(id, vec![at(text, day)]);
    }
    index_all(&conv);
    let ids: Vec<_> = { look(&conv, "flaky parser").hits.into_iter() }
        .map(|hit| hit.session_id)
        .collect();
    assert_eq!(ids[0], "new");
}

#[test]
fn a_file_without_an_index_gets_one_by_itself() {
    let path = file();
    let conv = engine(&path);
    for n in 0..20 {
        let id = format!("s{n}");
        open(&conv, &id);
        conv.push(&id, vec![user(&format!("needle {n}"))]);
    }
    closed(conv, &path);
    // As a build without the index leaves it, some time ago.
    sql(&path, "DROP TRIGGER search_item_deleted; DROP TRIGGER search_item_changed; DROP TRIGGER search_chat_deleted;
        DROP TABLE search_index; DROP TABLE search_parts; DROP TABLE search_chats;
        UPDATE chats SET updated_at = updated_at - 60000");
    let conv = engine(&path);
    assert_eq!(
        look(&conv, "needle").hits.len(),
        20,
        "and is searched meanwhile"
    );
    eventually("all is indexed", || count(&path, "search_chats") == 20);
    assert_eq!(look(&conv, "needle").hits.len(), 20);
}

/// What an engine that knows nothing of the index adds is found and indexed.
#[test]
fn a_chat_that_went_on_elsewhere_is_looked_through_again() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    index_all(&conv);
    sql(
        &path,
        r#"INSERT INTO items (chat, id, seq, kind, body) SELECT rowid, 2, 2, 'user_message', '{"text":"from elsewhere"}' FROM chats;
        UPDATE chats SET seq = 2, revision = revision + 1"#,
    );
    assert_eq!(finds(&conv, "elsewhere"), ["from elsewhere"]);
    index_all(&conv);
    assert_eq!(finds(&conv, "elsewhere"), ["from elsewhere"]);
}

#[test]
fn a_part_made_from_an_older_chat_is_not_written() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    written(&conv);
    let db = &conv.saver().unwrap().db;
    let mut reader = db.reader().unwrap();
    let part = reader.next_part(1, true, said_in).unwrap().unwrap();
    sql(
        &path,
        "DELETE FROM items; UPDATE chats SET revision = revision + 1",
    );
    assert!(!db.writer().index(&part).unwrap());
    assert_eq!(count(&path, "search_index"), 0);
}

#[test]
fn a_part_of_a_deleted_chat_is_not_written_for_the_one_that_got_its_row() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one")]);
    written(&conv);
    let db = &conv.saver().unwrap().db;
    let part = (db.reader().unwrap()).next_part(1, true, said_in).unwrap();
    sql(
        &path,
        "CREATE TEMP TABLE was AS SELECT rowid AS chat, * FROM chats;
        DELETE FROM items; DELETE FROM chats;
        INSERT INTO chats (rowid, session_id, seq, revision, created_at, updated_at)
        SELECT chat, 'other', seq, revision, created_at + 1, updated_at FROM was",
    );
    assert!(!db.writer().index(&part.unwrap()).unwrap());
    assert_eq!(count(&path, "search_index"), 0);
}

/// The names of the tables of an index, whether it is still one.
fn index_tables(path: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut found = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name GLOB 'search_index*' ORDER BY name")
        .unwrap();
    let names = found.query_map([], |r| r.get(0)).unwrap();
    names.map(Result::unwrap).collect()
}

#[test]
fn a_damaged_index_is_made_anew_and_holds_up_nothing() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("needle")]);
    index_all(&conv);
    // A list that ends in the middle of a number.
    sql(&path, "UPDATE search_index SET items = x'01ff'");
    let found = look(&conv, "needle");
    assert_eq!((found.hits.len(), found.left_out, found.damaged), (1, 0, 0));
    eventually("there is a new one", || {
        count(&path, "search_index WHERE items = x'01ff'") == 0
    });
    assert!(!look(&conv, "needle").index_damaged);
    eventually("the old one is gone", || {
        index_tables(&path) == ["search_index"]
    });
    assert_eq!(conv.chats_problem(), None);
}

#[test]
fn an_index_that_lacks_a_table_or_a_trigger_is_made_anew() {
    for part in [
        "TABLE search_index",
        "TABLE search_parts",
        "TRIGGER search_item_deleted",
        // Every row of it, by somebody else.
        "",
    ] {
        let path = file();
        let conv = engine(&path);
        open(&conv, "s");
        conv.push("s", vec![user("needle")]);
        index_all(&conv);
        closed(conv, &path);
        match part {
            "" => sql(&path, "DELETE FROM search_index"),
            _ => sql(&path, &format!("DROP {part}")),
        }
        let conv = engine(&path);
        assert_eq!(finds(&conv, "needle"), ["needle"], "{part}");
        index_all(&conv);
        assert_eq!(finds(&conv, "needle"), ["needle"], "{part}");
        sql(&path, "DELETE FROM items");
        assert_eq!(count(&path, "search_index"), 0, "{part}");
    }
}

fn closed(conv: ConversationStore, path: &Path) {
    conv.close_chats(true, LONG);
    drop(conv);
    eventually("the writer let go of it", || {
        !path.with_extension("db-wal").exists()
    });
}

/// Twelve chats, their index and noise in a third of the pages of `table`. The
/// chats that have something in there, by their rows.
fn with_noise_in(table: &str) -> (std::path::PathBuf, HashSet<i64>) {
    let path = file();
    let conv = engine(&path);
    for n in 0..12 {
        let id = format!("s{n}");
        open(&conv, &id);
        let words: Vec<_> = (0..300)
            .map(|w| format!("{:x}", (w + 1) * (n + 7) * 7919))
            .collect();
        conv.push(
            &id,
            vec![
                user(&format!("needle{n:02} {}", words.join(" "))),
                says("yes"),
            ],
        );
    }
    index_all(&conv);
    closed(conv, &path);
    let reading = rusqlite::Connection::open(&path).unwrap();
    let mut pages = reading
        .prepare("SELECT pageno FROM dbstat WHERE name = ?1 AND pagetype = 'leaf' ORDER BY pageno")
        .unwrap();
    let pages: Vec<i64> = pages
        .query_map([table], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    use std::io::{Seek, SeekFrom, Write};
    let mut file = std::fs::File::options().write(true).open(&path).unwrap();
    for page in &pages[pages.len() / 3..pages.len() * 2 / 3] {
        let at = (page - 1) as u64 * 4096;
        file.seek(SeekFrom::Start(at)).unwrap();
        file.write_all(&[0xa5; 4096]).unwrap();
    }
    let conn = rusqlite::Connection::open(&path).unwrap();
    let hit = |chat: &i64| {
        let all = format!("SELECT * FROM {table} WHERE chat = {chat}");
        let mut rows = conn.prepare(&all).unwrap();
        let mut rows = rows.query([]).unwrap();
        let whole = loop {
            match rows.next() {
                Ok(Some(_)) => {}
                Ok(None) => break true,
                Err(_) => break false,
            }
        };
        !whole
    };
    let hit = (1..=12).filter(hit).collect();
    (path, hit)
}

/// SQLite cannot drop a table with a damaged page. What of a deleted chat is
/// left in one, somebody has to know, and it goes once there is a new index.
#[test]
fn an_index_that_cannot_be_deleted_is_given_up_and_nothing_of_it_stays() {
    let (path, hit) = with_noise_in("search_index");
    assert!(!hit.is_empty() && hit.len() < 12, "{hit:?}");
    let conv = engine(&path);
    // Before there is a whole new one.
    let chat = *hit.iter().min().unwrap();
    let session = text(
        &path,
        &format!("session_id FROM chats WHERE rowid = {chat}"),
    );
    match conv.delete_chat(&session).finish().unwrap() {
        Deleted::Later(why) => assert!(why.contains("search index"), "{why}"),
        Deleted::Gone => panic!("its index is damaged"),
    }
    assert!(!conv.has_saved(&session));
    assert_eq!(count(&path, &format!("items WHERE chat = {chat}")), 0);
    let kept: Vec<_> = (0..12).filter(|n| format!("s{n}") != session).collect();
    let all_found = |when: &str| {
        for n in &kept {
            let found = look(&conv, &format!("needle{n:02}"));
            assert_eq!(
                (found.hits.len(), found.left_out, found.damaged),
                (1, 0, 0),
                "{n} {when}"
            );
        }
    };
    all_found("while it is made");
    eventually("nothing is left of the old one", || {
        index_tables(&path) == ["search_index"]
            && count(&path, "sqlite_master WHERE name = 'search_rebuild'") == 0
            && count(&path, &format!("chats WHERE rowid = {chat}")) == 0
            && !path
                .with_extension("db-wal")
                .metadata()
                .is_ok_and(|log| log.len() > 0)
    });
    assert!(!on_disk(&path, &[0xa5; 64]), "its pages are gone");
    assert_eq!(text(&path, "* FROM pragma_integrity_check"), "ok");
    assert_eq!(conv.chats_problem(), None, "every chat can be read");
    all_found("from the new one");
    let session = format!("s{}", kept[0]);
    let deleted = conv.delete_chat(&session).finish().unwrap();
    assert!(matches!(deleted, Deleted::Gone));
    assert_eq!(finds(&conv, &format!("needle{:02}", kept[0])), [""; 0]);
    assert_eq!(finds(&conv, &format!("needle{:02}", kept[1])).len(), 1);
}

/// It takes half a minute for a file of a few GB, and has the writer meanwhile.
#[test]
fn a_stop_gives_up_writing_the_file_anew_and_the_next_start_does_it() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("needle"); 2000]);
    closed(conv, &path);
    let db = ChatDb::open(&path).unwrap();
    sql(&path, "CREATE TABLE search_rebuild (x)");
    assert!(!db.stop_rewriting(), "nothing was going on");
    let err = db.writer().drop_old_indexes().unwrap_err();
    assert!(err.to_string().contains("interrupted"), "{err}");
    let is_due = || count(&path, "sqlite_master WHERE name = 'search_rebuild'") == 1;
    assert!(is_due());
    drop(db);
    let db = ChatDb::open(&path).unwrap();
    assert!(db.writer().drop_old_indexes().unwrap());
    assert!(!is_due());
}

#[test]
fn a_rewrite_that_fails_leaves_nothing_in_the_log() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("needle"); 2000]);
    closed(conv, &path);
    // The log has the new index by then.
    sql(
        &path,
        "CREATE TABLE search_rebuild (x); DELETE FROM search_chats",
    );
    let conv = engine(&path);
    conv.stop_rewriting();
    let is_empty = || {
        let log = path.with_extension("db-wal").metadata();
        count(&path, "search_chats WHERE seq > 0") == 1 && log.is_ok_and(|log| log.len() == 0)
    };
    eventually("the log is empty", is_empty);
}

#[test]
fn damage_in_the_chats_leaves_their_index_alone_and_is_told_apart() {
    let (path, hit) = with_noise_in("items");
    assert!(!hit.is_empty() && hit.len() < 12, "{hit:?}");
    let conv = ConversationStore::new();
    conv.save_chats_in(
        &path,
        &crate::store::Db::open(path.with_extension("state")).unwrap(),
    );
    for n in 0..12 {
        let found = look(&conv, &format!("needle{n:02}"));
        assert!(found.hits.len() + found.damaged >= 1, "{n}");
        assert_eq!(found.left_out, 0);
    }
    let problem = conv.chats_problem().unwrap();
    assert!(problem.contains("cannot be read"), "{problem}");
    let sessions: Vec<_> = (0..12).map(|n| format!("s{n}")).collect();
    let left = sessions.iter().filter(|session| {
        let deleted = conv.delete_chat(session).finish().unwrap();
        matches!(deleted, Deleted::Later(_))
    });
    // A delete needs the pages beside its own too.
    let left = left.count();
    assert!((hit.len()..12).contains(&left), "{left}");
    assert_eq!(index_tables(&path), ["search_index"]);
    assert_eq!(count(&path, "search_chats"), left as i64);
}

#[test]
fn a_place_that_is_none_is_refused() {
    let start = Place {
        began: 1_700_000_000_000,
        after: (12, 3),
        shown: None,
    };
    let within = Place {
        shown: Some((LAST, (-0.25, 7, 30))),
        ..start
    };
    for place in [start, within] {
        assert_eq!(place.to_string().parse(), Ok(place));
    }
    for bad in ["", "1", "1.2", "a.b.c", "1.2.3.4", "1.2.3.4.5.-6.7.8"] {
        assert_eq!(bad.parse::<Place>(), Err(()), "{bad}");
    }
}

#[test]
fn a_store_without_a_file_searches_what_it_holds() {
    let conv = ConversationStore::new();
    conv.push("s", vec![user("needle"), tool("needle")]);
    assert_eq!(finds(&conv, "needle"), ["needle"]);
}

/// What a chat links to is found by its name, and what is only mentioned by its
/// number: the message beside it says the rest.
#[test]
fn what_a_chat_links_to_is_found() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let item = |value| serde_json::from_value::<ConversationItem>(value).unwrap();
    let linked = |value: serde_json::Value, open: &str, target: &str| {
        let mut all =
            json!({"by": {"who": "agent"}, "via": "hub", "link": {"open": open, "target": target}});
        all.as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        item(all)
    };
    let url = "https://x.org";
    conv.push("s", vec![
        linked(json!({"kind": "agent", "id": "a1", "label": "Reviewer", "provider": "codex", "by": {"who": "user"}}), "session", "a1"),
        user("see https://github.com/acme/shop/pull/12 and https://github.com/acme/shop/issues/7"),
    ]);
    conv.put_beside("s", vec![
        linked(json!({"kind": "board", "id": "b1", "title": "Load test", "summary": "by route", "revision": 1}), "board", "b1"),
        linked(json!({"kind": "pull_request", "id": "x#5", "repo": "acme/tools", "number": 5, "title": "Add a lathe", "action": "created"}), "url", url),
        linked(json!({"kind": "ticket", "id": "x/PROJ-9", "key": "PROJ-9", "title": "Broken gauge", "action": "attached"}), "url", url),
        linked(json!({"kind": "file", "id": "/w/zebra", "path": "/w/zebra", "change": "added"}), "file", "/w/zebra"),
    ]);
    let check = |when: &str| {
        for (query, found) in [
            ("load route", "Load test by route"),
            ("tools#5", "acme/tools#5 Add a lathe"),
            ("lathe", "acme/tools#5 Add a lathe"),
            ("proj-9", "PROJ-9 Broken gauge"),
            ("reviewer", "Reviewer"),
            ("shop#12", "acme/shop#12"),
            ("shop#7", "acme/shop#7"),
        ] {
            assert_eq!(finds(&conv, query), [found], "{query} {when}");
        }
        // The address has all of it: one hit, and that is the message.
        for query in ["acme shop", "shop 12", "#12"] {
            let by_address = look(&conv, query).hits;
            assert_eq!(by_address.len(), 1, "{query} {when}");
            assert!(by_address[0].snippet.starts_with("see "), "{query} {when}");
        }
        assert!(finds(&conv, "zebra").is_empty(), "{when}");
        let agent = &look(&conv, "reviewer").hits[0];
        assert_eq!((agent.kind, &agent.opening), ("user", &None), "{when}");
    };
    check("in memory");
    written(&conv);
    check("saved");
    index_all_for_good(&conv);
    check("indexed");
}

/// An index that an earlier version made does not hear when such an item goes:
/// its triggers are made anew.
#[test]
fn triggers_of_an_earlier_version_are_renewed() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("one walnut")]);
    index_all_for_good(&conv);
    drop(conv);
    let of_now = text(
        &path,
        "sql FROM sqlite_master WHERE name = 'search_item_deleted'",
    );
    let before = of_now.replace(
        ",\n          'board', 'pull_request', 'ticket', 'agent'",
        "",
    );
    assert_ne!(before, of_now);
    sql(
        &path,
        &format!("DROP TRIGGER search_item_deleted; {before};"),
    );
    let parts = count(&path, "search_parts");
    let conv = engine(&path);
    let now = text(
        &path,
        "sql FROM sqlite_master WHERE name = 'search_item_deleted'",
    );
    assert_eq!(now, of_now);
    assert_eq!(
        count(&path, "sqlite_master WHERE name LIKE 'search_%old%'"),
        0
    );
    assert_eq!(count(&path, "search_parts"), parts);
    assert_eq!(finds(&conv, "walnut"), ["one walnut"]);
}
