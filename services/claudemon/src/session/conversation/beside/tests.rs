use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::session::conversation::import::tests::Transcript;
use crate::session::conversation::saving::tests::{engine, file, open, says, tool, user};
use crate::session::conversation::source::Step;
use crate::session::conversation::{ApiErrorMarking, ClaudeFile, FileReader, History};

const CASES: &str = include_str!("../../../../../../contracts/schemas/chat-item-cases.json");
const LONG: Duration = Duration::from_secs(20);

fn linked(id: &str, via: &str, call: Option<&str>) -> ConversationItem {
    let mut by = json!({"who": "agent"});
    if let Some(call) = call {
        by["tool_use_id"] = json!(call);
    }
    serde_json::from_value(json!({
        "kind": "file", "id": id, "path": id, "change": "modified",
        "link": {"open": "file", "target": id}, "by": by, "via": via
    }))
    .unwrap()
}

/// A file for each result, and for every word of a message with a `#`.
const SOME: Derive = Derive {
    of_result: |_, call, result| {
        let ConversationItem::ToolUse { id, .. } = call else {
            panic!("no call: {call:?}");
        };
        let ConversationItem::ToolResult { content, .. } = result else {
            panic!("no result: {result:?}");
        };
        vec![linked(&format!("{id}={content}"), "tool", Some(id))]
    },
    of_message: |_, message| {
        if matches!(message, ConversationItem::SlashCommand { .. }) {
            return Vec::new();
        }
        let (ConversationItem::AssistantText { text, .. }
        | ConversationItem::UserMessage { text, .. }) = message
        else {
            panic!("no message: {message:?}");
        };
        let links = text.split_whitespace().filter(|word| word.contains('#'));
        links.map(|word| linked(word, "text", None)).collect()
    },
};

pub(in crate::session::conversation) fn that_derives(
    mut conv: ConversationStore,
) -> ConversationStore {
    conv.derive = SOME;
    conv
}

fn a_chat() -> ConversationStore {
    that_derives(ConversationStore::new())
}

pub(in crate::session::conversation) fn result(id: &str, content: &str) -> ConversationItem {
    ConversationItem::ToolResult {
        tool_use_id: id.into(),
        content: content.into(),
        is_error: false,
        timestamp: None,
    }
}

fn thinks(id: &str, text: &str) -> ConversationItem {
    ConversationItem::Reasoning {
        item_id: id.into(),
        text: text.into(),
        timestamp: None,
    }
}

fn board(id: &str) -> ConversationItem {
    linked(id, "hub", None)
}

/// Each item in a word: `>` the user, `"` the agent, `~` its thoughts, `!` a
/// call, `=` its result, `@` a linked one.
pub(in crate::session::conversation) fn words(items: &[ConversationItem]) -> Vec<String> {
    let words = items.iter().map(|item| match item {
        ConversationItem::UserMessage { text, .. } => format!(">{text}"),
        ConversationItem::AssistantText { text, .. } => format!("\"{text}"),
        ConversationItem::Reasoning { text, .. } => format!("~{text}"),
        ConversationItem::ToolUse { id, .. } => format!("!{id}"),
        ConversationItem::ToolResult { tool_use_id, .. } => format!("={tool_use_id}"),
        ConversationItem::AssistantNotice { text, .. } => format!("({text})"),
        item => format!("@{}", item.linked().expect("no such item here").id),
    });
    words.collect()
}

fn chat(conv: &ConversationStore) -> Vec<String> {
    let chat = match conv.saver() {
        Some(_) => conv.whole_chat("s").unwrap().map(|chat| chat.items),
        None => conv.snapshot("s").map(|(_, items)| items),
    };
    words(&chat.unwrap_or_default())
}

/// What a client has that took every delta from the beginning, and that they
/// were without a gap.
fn heard(deltas: &mut tokio::sync::broadcast::Receiver<ConversationDelta>) -> Vec<String> {
    let (mut items, mut seq): (Vec<ConversationItem>, u64) = Default::default();
    while let Ok(delta) = deltas.try_recv() {
        if delta.reset {
            items.clear();
        } else {
            assert_eq!(delta.seq, seq + delta.items.len() as u64, "a gap");
        }
        seq = delta.seq;
        for item in delta.items {
            let more = items.last_mut().is_some_and(|last| goes_on(last, &item));
            match items.last_mut().filter(|_| more) {
                Some(last) => assert!(super::super::coalesce(last, &item)),
                None => items.push(item),
            }
        }
    }
    words(&items)
}

#[test]
fn what_follows_from_a_result_comes_with_it() {
    let conv = a_chat();
    let mut deltas = conv.subscribe();
    conv.push("s", vec![user("go")]);
    conv.push("s", vec![tool("t1"), tool("t2")]);
    conv.push("s", vec![result("t2", "b"), result("t1", "a")]);
    // Told again, and one of a call nobody knows.
    conv.push("s", vec![result("t1", "a")]);
    conv.push("s", vec![result("t9", "a")]);
    // The id once more, in the same batch.
    conv.push("s", vec![tool("t1"), result("t1", "c")]);
    let all = [
        ">go", "!t1", "!t2", "=t2", "@t2=b", "=t1", "@t1=a", "=t1", "=t9", "!t1", "=t1", "@t1=c",
    ];
    assert_eq!(chat(&conv), all);
    assert_eq!(heard(&mut deltas), all);
}

#[test]
fn links_are_looked_for_in_the_whole_message_once_it_is_over() {
    let conv = a_chat();
    let mut deltas = conv.subscribe();
    conv.push("s", vec![user("see o/r#7")]);
    for piece in ["It is o/r#", "1", "2", " now"] {
        conv.push("s", vec![says(piece)]);
    }
    assert_eq!(chat(&conv)[2..], ["\"It is o/r#12 now"]);
    conv.push("s", vec![tool("t1")]);
    // The last piece and what ends it in one batch, and a rest.
    conv.push("s", vec![says("o/r#")]);
    conv.push("s", vec![says("3"), thinks("r", "o/r#4")]);
    conv.push("s", vec![says("o/r#5")]);
    conv.message_over("s");
    conv.message_over("s");
    conv.push("s", vec![user("go on")]);
    let chat = chat(&conv);
    let links = |chat: &[String]| {
        let links = chat.iter().filter(|word| word.starts_with('@'));
        links.cloned().collect::<Vec<_>>()
    };
    assert_eq!(links(&chat), ["@o/r#7", "@o/r#12", "@o/r#3", "@o/r#5"]);
    assert_eq!(
        chat[..5],
        [
            ">see o/r#7",
            "@o/r#7",
            "\"It is o/r#12 now",
            "@o/r#12",
            "!t1"
        ]
    );
    assert_eq!(links(&heard(&mut deltas)), links(&chat));
}

#[test]
fn what_the_hub_puts_there_waits_for_the_end_of_a_message() {
    let conv = a_chat();
    conv.push("s", vec![user("go")]);
    conv.put_beside("s", vec![board("b0")]);
    assert_eq!(chat(&conv), [">go", "@b0"], "nothing is being written");
    conv.push("s", vec![says("Hel")]);
    conv.put_beside("s", vec![board("b1")]);
    conv.push("s", vec![says("lo")]);
    conv.put_beside("s", vec![board("b2")]);
    assert_eq!(chat(&conv)[2..], ["\"Hello"]);
    // What others put in the middle does not end it.
    let notice = ConversationItem::AssistantNotice {
        text: "note".into(),
        notice: true,
        timestamp: None,
    };
    conv.push("s", vec![notice]);
    assert_eq!(chat(&conv)[2..], ["\"Hello", "(note)"]);
    conv.push("s", vec![tool("t1")]);
    assert_eq!(chat(&conv)[4..], ["@b1", "@b2", "!t1"]);
    // Nor is a thought cut.
    conv.push("s", vec![thinks("r", "Hm")]);
    conv.put_beside("s", vec![board("b3")]);
    conv.push("s", vec![thinks("r", "m")]);
    conv.push("s", vec![says("Done")]);
    assert_eq!(chat(&conv)[7..], ["~Hmm", "@b3", "\"Done"]);
    conv.put_beside("s", vec![board("b4")]);
    conv.message_over("s");
    conv.put_beside("s", vec![board("b5")]);
    assert_eq!(chat(&conv)[10..], ["@b4", "@b5"]);
}

#[test]
fn a_linked_item_says_when_it_was() {
    let conv = a_chat();
    conv.put_beside("s", vec![board("b")]);
    let (_, items) = conv.snapshot("s").unwrap();
    assert!(items[0].linked().unwrap().timestamp.is_some());
}

#[test]
fn what_waits_is_kept_when_the_session_ends_or_goes_on_and_goes_with_its_turn() {
    let path = file();
    let conv = that_derives(engine(&path));
    open(&conv, "s");
    conv.push("s", vec![user("go"), says("Half o/r#1")]);
    conv.put_beside("s", vec![board("b1")]);
    conv.forget("s");
    assert!(conv.flush_chats(LONG));
    // Nobody heard the end of the address.
    assert_eq!(chat(&conv), [">go", "\"Half o/r#1", "@b1"]);
    open(&conv, "s");
    conv.push("s", vec![says("More")]);
    conv.put_beside("s", vec![board("b2")]);
    open(&conv, "s");
    assert_eq!(chat(&conv)[3..], ["\"More", "@b2"]);

    let asked = ConversationItem::UserMessage {
        text: "again".into(),
        uuid: Some("u".into()),
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    };
    conv.push("s", vec![asked, says("No")]);
    conv.put_beside("s", vec![board("b3")]);
    assert!(conv.truncate_before_user("s", "u"));
    conv.message_over("s");
    assert_eq!(chat(&conv)[3..], ["\"More", "@b2"]);

    conv.push("s", vec![says("Last")]);
    conv.put_beside("s", vec![board("b4")]);
    conv.close_chats(true, LONG);
    assert_eq!(chat(&engine(&path))[5..], ["\"Last", "@b4"]);
}

#[test]
fn results_that_got_behind_a_message_go_before_it_with_what_follows_from_them() {
    let conv = a_chat();
    conv.push("s", vec![tool("t1"), tool("t2")]);
    conv.begin_message("s", "m1");
    conv.push("s", vec![says("Hel")]);
    conv.push("s", vec![result("t1", "a")]);
    assert!(conv.push_before("s", "m1", vec![result("t2", "b")]));
    conv.push("s", vec![says("lo")]);
    let all = ["!t1", "!t2", "=t1", "@t1=a", "=t2", "@t2=b", "\"Hello"];
    assert_eq!(chat(&conv), all);
}

#[test]
fn a_reader_of_the_end_looks_past_what_is_beside() {
    let conv = a_chat();
    conv.push("s", vec![says("⚠️ Error: lost o/r#1\n")]);
    conv.put_beside("s", vec![board("b")]);
    assert_eq!(
        chat(&conv),
        ["\"⚠️ Error: lost o/r#1\n", "@b"],
        "an error is whole"
    );
    assert!(conv.ends_in_error("s", "lost o/r#1"));
    assert!(conv.ends_in_assistant_text("s"));
}

#[test]
fn an_error_is_neither_added_to_nor_added() {
    let conv = a_chat();
    let error = |id: &str| -> ConversationItem {
        serde_json::from_value(json!({
            "kind": "assistant_text", "text": "⚠️ Error: lost\n",
            "error": {"id": id, "scope": "turn", "message": "lost", "by": {"who": "agent"}}
        }))
        .unwrap()
    };
    conv.push("s", vec![error("e1")]);
    conv.push("s", vec![error("e2")]);
    conv.push("s", vec![says("So")]);
    let (_, items) = conv.snapshot("s").unwrap();
    assert_eq!(items.len(), 3);
    assert!(items[0].message_id().is_none() && items[2].message_id().is_some());
}

// ── A driver that tells again what the chat has ──────────────────────────

#[derive(Clone)]
enum Does {
    Says(Vec<ConversationItem>),
    Rests,
}

fn talk() -> Vec<Does> {
    let says_ = |text: &str| Does::Says(vec![says(text)]);
    vec![
        Does::Says(vec![user("o/r#1")]),
        says_("It is o/"),
        says_("r#2"),
        Does::Says(vec![tool("t1")]),
        Does::Says(vec![result("t1", "a")]),
        says_("Then o/r"),
        says_("#3 and"),
        says_(" no more"),
        Does::Rests,
        Does::Says(vec![user("go on")]),
        Does::Says(vec![tool("t1"), result("t1", "b")]),
        says_("o/r#"),
        says_("4"),
        Does::Rests,
    ]
}

fn play(conv: &ConversationStore, talk: &[Does]) {
    for does in talk {
        conv.begin(Step::Said);
        match does {
            Does::Says(items) => conv.push("s", items.clone()),
            Does::Rests => conv.message_over("s"),
        }
        conv.end();
    }
}

fn engine_on(path: &Path) -> (ConversationStore, ConversationStore) {
    let conv = that_derives(engine(path));
    open(&conv, "s");
    let source = conv.from_source("s", "life");
    (conv, source)
}

#[test]
fn nothing_follows_twice_or_never_when_the_engine_is_killed() {
    let talk = talk();
    let whole = {
        let (conv, source) = engine_on(&file());
        play(&source, &talk);
        chat(&conv)
    };
    let links = whole.iter().filter(|word| word.starts_with('@'));
    let links: Vec<_> = links.map(String::as_str).collect();
    assert_eq!(
        links,
        ["@o/r#1", "@o/r#2", "@t1=a", "@o/r#3", "@t1=b", "@o/r#4"]
    );
    for at in 0..=talk.len() {
        for wrote in 0..=at {
            let path = file();
            let (conv, source) = engine_on(&path);
            play(&source, &talk[..wrote]);
            assert!(conv.flush_chats(LONG));
            play(&source, &talk[wrote..at]);
            conv.close_chats_as_killed();
            drop((conv, source));

            let (conv, source) = engine_on(&path);
            play(&source, &talk[..at]);
            source.caught_up();
            play(&source, &talk[at..]);
            assert_eq!(chat(&conv), whole, "killed at {at}, written at {wrote}");
        }
    }
}

#[test]
fn what_the_hub_puts_there_during_a_replay_waits_until_it_is_known_where() {
    let pieces = [Does::Says(vec![says("Hel")]), Does::Says(vec![says("lo")])];
    for rests in [false, true] {
        let path = file();
        let (conv, source) = engine_on(&path);
        play(&source, &pieces[..1]);
        if rests {
            play(&source, &[Does::Rests]);
        }
        assert!(conv.flush_chats(LONG));
        conv.close_chats_as_killed();
        drop((conv, source));

        let (conv, source) = engine_on(&path);
        conv.put_beside("s", vec![board("b")]);
        assert_eq!(chat(&conv), ["\"Hel"]);
        play(&source, &pieces[..1]);
        if rests {
            play(&source, &[Does::Rests]);
        }
        source.caught_up();
        if rests {
            assert_eq!(chat(&conv), ["\"Hel", "@b"]);
        } else {
            play(&source, &pieces[1..]);
            play(&source, &[Does::Rests]);
            assert_eq!(chat(&conv), ["\"Hello", "@b"]);
        }
    }
}

#[test]
fn a_message_the_last_engine_heard_to_its_end_has_its_links_without_a_replay() {
    let path = file();
    let (conv, source) = engine_on(&path);
    source.push("s", vec![says("On o/r#1")]);
    assert!(conv.flush_chats(LONG));
    conv.close_chats_as_killed();
    drop((conv, source));
    // Codex and OpenCode say nothing twice.
    let (conv, source) = engine_on(&path);
    source.caught_up();
    conv.put_beside("s", vec![board("b")]);
    assert_eq!(chat(&conv), ["\"On o/r#1"]);
    let sessions = crate::session::SessionStore::new();
    conv.end_what_rests(&sessions);
    conv.end_what_rests(&sessions);
    conv.message_over("s");
    assert_eq!(chat(&conv), ["\"On o/r#1", "@o/r#1", "@b"]);
}

#[test]
fn what_waits_is_kept_when_the_engine_is_killed() {
    let pieces = [Does::Says(vec![says("Hel")]), Does::Says(vec![says("lo")])];
    // The driver tells it again or not, or another agent goes on.
    for (life, again) in [("life", true), ("life", false), ("another", false)] {
        let path = file();
        let (conv, source) = engine_on(&path);
        play(&source, &pieces[..1]);
        conv.put_beside("s", vec![board("b")]);
        assert!(conv.save_now("s", LONG));
        conv.close_chats_as_killed();
        drop((conv, source));

        // Killed again before anything comes of it.
        for _ in 0..2 {
            let conv = that_derives(engine(&path));
            open(&conv, "s");
            conv.close_chats_as_killed();
        }

        let conv = that_derives(engine(&path));
        open(&conv, "s");
        let source = conv.from_source("s", life);
        play(&source, &pieces[..usize::from(again)]);
        source.caught_up();
        let all = if life == "life" {
            assert_eq!(chat(&conv), ["\"Hel"]);
            play(&source, &pieces[1..]);
            play(&source, &[Does::Rests]);
            vec!["\"Hello", "@b"]
        } else {
            play(&source, &[Does::Says(vec![user("on")])]);
            vec!["\"Hel", "@b", ">on"]
        };
        assert_eq!(chat(&conv), all, "{life} {again}");
        // And it waits no more.
        conv.put_beside("s", vec![board("c")]);
        assert!(conv.save_now("s", LONG));
        conv.close_chats_as_killed();
        drop((conv, source));
        let conv = that_derives(engine(&path));
        open(&conv, "s");
        assert!(conv.logs.get("s").unwrap().beside.waiting.is_empty());
        assert_eq!(chat(&conv), [&all[..], &["@c"]].concat());
    }
}

/// A driver that winds down says a last word.
#[test]
fn nothing_waits_in_a_session_that_is_over_and_its_place_stays() {
    let path = file();
    let (conv, source) = engine_on(&path);
    play(&source, &[Does::Says(vec![user("go")])]);
    conv.forget("s");
    assert!(conv.flush_chats(LONG));
    let place = || conv.saver().unwrap().db.cursor("s", "").unwrap();
    let before = place();
    assert!(before.is_some());
    conv.push("s", vec![says("Bye")]);
    conv.put_beside("s", vec![board("b")]);
    assert!(conv.save_now("s", LONG));
    assert!(conv.logs.get("s").is_none());
    assert_eq!(chat(&conv), [">go", "\"Bye", "@b"]);
    assert_eq!(place(), before);
}

#[test]
fn a_message_goes_on_though_its_agent_is_said_to_rest() {
    let conv = a_chat();
    let sessions = crate::session::SessionStore::new();
    sessions.register_managed("s", "/w", "opencode");
    assert_eq!(sessions.get("s").unwrap().mode, SessionMode::Input);
    for piece in ["On o/r#1", "2"] {
        conv.push("s", vec![says(piece)]);
        conv.end_what_rests(&sessions);
        conv.end_what_rests(&sessions);
    }
    assert_eq!(chat(&conv), ["\"On o/r#12"]);
    assert!(conv.is_quiet("s", Duration::ZERO));
    let long_ago = std::time::Instant::now().checked_sub(QUIET).unwrap();
    let mut log = conv.logs.get_mut("s").unwrap();
    log.beside.quiet.as_mut().unwrap().1 = long_ago;
    drop(log);
    conv.end_what_rests(&sessions);
    assert_eq!(chat(&conv), ["\"On o/r#12", "@o/r#12"]);
}

#[test]
fn what_waits_in_a_replay_is_kept_when_the_engine_stops_in_it() {
    let path = file();
    let (conv, source) = engine_on(&path);
    play(&source, &[Does::Says(vec![says("Hel")])]);
    conv.close_chats(true, LONG);
    drop((conv, source));
    let (conv, _source) = engine_on(&path);
    conv.put_beside("s", vec![board("b")]);
    conv.close_chats(true, LONG);
    assert_eq!(chat(&engine(&path)), ["\"Hel", "@b"]);
}

// ── A chat that is read from a file ──────────────────────────────────────

fn transcript() -> (Transcript, [&'static str; 7]) {
    let mut file = Transcript::new();
    file.says("u1", "see o/r#1");
    file.replies("m1", "On o/r#2");
    file.calls("t1");
    file.answers("t1");
    let all = [
        ">see o/r#1",
        "@o/r#1",
        "\"On o/r#2",
        "@o/r#2",
        "!t1",
        "=t1",
        "@t1=out of t1",
    ];
    (file, all)
}

fn claude() -> Box<dyn FileReader> {
    Box::new(ClaudeFile::new(false, ApiErrorMarking::Tailer))
}

#[test]
fn what_is_read_as_it_is_written_has_what_follows_too_and_an_import_has_not() {
    let (file_, all) = transcript();
    let conv = that_derives(engine(&file()));
    open(&conv, "s");
    let mut following = conv.follow("s", &file_.path, claude).unwrap();
    let news = following.read(|_, _| {}).unwrap();
    conv.take_news("s", &following, news);
    assert_eq!(chat(&conv), all);

    let conv = that_derives(engine(&file()));
    let history = History::default();
    conv.import_chat("s", "claude", &file_.path, claude, &history)
        .unwrap();
    let said = all.into_iter().filter(|word| !word.starts_with('@'));
    assert_eq!(chat(&conv), said.collect::<Vec<_>>());
}

#[test]
fn a_message_that_a_file_ends_has_the_links_of_all_of_it() {
    let named = |text: &str| ConversationItem::AssistantText {
        text: text.into(),
        message_id: Some("m".into()),
        timestamp: None,
        error: None,
    };
    for rest in [
        vec![named("r#1"), tool("t1"), result("t1", "a")],
        vec![tool("t1"), result("t1", "a")],
    ] {
        let conv = that_derives(engine(&file()));
        open(&conv, "s");
        let start = if rest.len() == 3 { "On o/" } else { "On o/r#1" };
        conv.push("s", vec![named(start)]);
        conv.put_beside("s", vec![board("b")]);
        conv.add("s", rest, &History::default(), false);
        conv.message_over("s");
        let all = ["\"On o/r#1", "@o/r#1", "@b", "!t1", "=t1", "@t1=a"];
        assert_eq!(chat(&conv), all);
    }
}

#[test]
fn what_waits_goes_with_a_turn_that_a_file_takes_back() {
    let conv = that_derives(engine(&file()));
    open(&conv, "s");
    conv.push("s", vec![user("go"), says("Done")]);
    let asked = ConversationItem::UserMessage {
        text: "again".into(),
        uuid: Some("u".into()),
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    };
    conv.push("s", vec![tool("t1"), asked, says("No")]);
    conv.put_beside("s", vec![board("b")]);
    let back = crate::session::conversation::file::TakenBack {
        uuid: "u".into(),
        at: None,
        with: None,
    };
    conv.go_back("s", &back, &Default::default());
    conv.message_over("s");
    assert_eq!(chat(&conv), [">go", "\"Done", "!t1"]);
}

// ── What is beside, and what an app shows ────────────────────────────────

/// The engine's own log after the streams that all readers are tried with.
#[test]
fn nothing_beside_changes_what_was_said() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let item = |item: &Value| serde_json::from_value::<ConversationItem>(item.clone()).unwrap();
    let all = cases["cases"].as_array().unwrap().iter();
    let besides = all.map(|case| item(&case["item"]));
    let besides: Vec<_> = besides.filter(|item| item.linked().is_some()).collect();
    assert!(besides.len() >= 5);
    for stream in cases["streams"].as_array().unwrap() {
        for beside in &besides {
            let conv = ConversationStore::new();
            for next in stream["items"].as_array().unwrap() {
                match next["kind"].as_str() {
                    Some("*") => conv.put_beside("s", vec![beside.clone()]),
                    _ => conv.push("s", vec![item(next)]),
                }
            }
            conv.message_over("s");
            let (_, items) = conv.snapshot("s").unwrap();
            let said = items.iter().filter_map(|item| match item {
                ConversationItem::UserMessage { text, .. } => Some(("user", text)),
                ConversationItem::AssistantText { text, .. } => Some(("agent", text)),
                ConversationItem::AssistantQuestions { text, .. } => Some(("agent", text)),
                _ => None,
            });
            let said: Vec<_> = said
                .map(|(by, text)| json!({"by": by, "text": text}))
                .collect();
            assert_eq!(json!(said), stream["says"], "{}", stream["name"]);
        }
    }
}

#[test]
fn what_is_said_before_a_message_leaves_what_follows_from_it() {
    let conv = a_chat();
    let mut deltas = conv.subscribe();
    let mut question = user("see o/r#1");
    if let ConversationItem::UserMessage { message_id, .. } = &mut question {
        *message_id = Some("q".into());
    }
    conv.push("s", vec![question, tool("t")]);
    conv.push("s", vec![result("t", "a"), says("On o/")]);
    conv.put_beside("s", vec![board("b")]);
    conv.before_message("s", "q", || {
        conv.push("s", vec![says("Late o/r#0")]);
    });
    conv.push("s", vec![says("r#2")]);
    conv.message_over("s");
    let chat = chat(&conv);
    assert_eq!(
        chat.join(" "),
        "\"Late o/r#0 @o/r#0 >see o/r#1 @o/r#1 !t =t @t=a \"On o/r#2 @o/r#2 @b"
    );
    assert_eq!(heard(&mut deltas), chat);
}
