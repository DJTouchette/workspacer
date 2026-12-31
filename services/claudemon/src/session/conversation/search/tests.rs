use std::path::Path;

use serde_json::json;

use super::super::saving::tests::{engine, file, open, says, tool, user, LONG};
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
fn index_all(conv: &ConversationStore) {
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

fn sql(path: &Path, statement: &str) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.busy_timeout(LONG).unwrap();
    conn.execute_batch(statement).unwrap();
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
            item(json!({"kind": "tool_result", "tool_use_id": "t", "content": "marker in a result", "is_error": false})),
            item(json!({"kind": "reasoning", "item_id": "r", "text": "marker in a thought"})),
            item(json!({"kind": "assistant_notice", "notice": true, "text": "marker in a notice"})),
            item(json!({"kind": "command_output", "output": "marker in an output"})),
            item(json!({"kind": "slash_command", "name": "review", "args": "marker in a command"})),
            says("marker by the agent"),
        ],
    );
    let said = [
        "/review marker in a command",
        "marker by the agent",
        "marker by the user",
    ];
    assert_eq!(finds(&conv, "marker"), said, "from memory");
    written(&conv);
    assert_eq!(finds(&conv, "marker"), said, "from the file");
    index_all(&conv);
    assert_eq!(finds(&conv, "marker"), said, "from the index");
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
    conv.close_chats(true, LONG);
    drop(conv);
    // As a build without the index leaves it, some time ago.
    eventually("the writer let go of it", || {
        !path.with_extension("db-wal").exists()
    });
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
fn a_damaged_index_is_made_anew_and_holds_up_nothing() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("needle")]);
    index_all(&conv);
    // A list that ends in the middle of a number.
    sql(&path, "UPDATE search_index SET items = x'01ff'");
    assert_eq!(look(&conv, "needle").left_out, 1);
    conv.push("s", vec![says("another needle")]);
    written(&conv);
    eventually("it is found again", || {
        let found = look(&conv, "needle");
        (found.hits.len(), found.left_out) == (2, 0)
    });
}

#[test]
fn a_place_that_is_none_is_refused() {
    let place = Place {
        after: Some((12, 3)),
        skip: 30,
    };
    assert_eq!(place.to_string().parse(), Ok(place));
    for bad in ["", "1", "1.2", "a.b.c", "1.2.3.4", "1.2.-3"] {
        assert_eq!(bad.parse::<Place>(), Err(()), "{bad}");
    }
}

#[test]
fn a_store_without_a_file_searches_what_it_holds() {
    let conv = ConversationStore::new();
    conv.push("s", vec![user("needle"), tool("needle")]);
    assert_eq!(finds(&conv, "needle"), ["needle"]);
}
