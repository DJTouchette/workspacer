//! A fake driver with a journal like a shim's, and an engine killed wherever
//! it can be.

use std::path::Path;
use std::time::Duration;

use super::*;
use crate::session::conversation::saving::tests::{engine, file, open, says, tool, user};
use crate::session::conversation::ConversationItem;

const LONG: Duration = Duration::from_secs(20);

/// One line of the journal: what the driver pushes for it, push by push.
#[derive(Clone)]
struct Line(Step, Vec<Vec<ConversationItem>>);

fn said(pushes: Vec<Vec<ConversationItem>>) -> Line {
    Line(Step::Said, pushes)
}

fn sent(text: &str) -> Line {
    Line(Step::Sent, vec![vec![user(text)]])
}

/// Two turns: text streamed in pieces, records of several pushes, records that
/// mean nothing, and a message sent while the agent speaks.
fn talk() -> Vec<Line> {
    vec![
        said(vec![]),
        sent("first"),
        said(vec![vec![says("It")]]),
        said(vec![vec![says(" is")]]),
        said(vec![vec![says(" fine")], vec![says(".")]]),
        said(vec![vec![tool("t1")], vec![tool("t2"), says("so")]]),
        said(vec![vec![says(" far")]]),
        sent("steered"),
        said(vec![vec![says("Right")]]),
        said(vec![]),
        said(vec![vec![says(" away")], vec![tool("t3")]]),
        sent("second"),
        said(vec![vec![says("Done")]]),
    ]
}

/// The driver takes in `line`, up to `pushes` of what it pushes for it.
fn take_in(conv: &ConversationStore, line: &Line, pushes: usize) {
    conv.begin(line.0);
    for items in line.1.iter().take(pushes) {
        conv.push("s", items.clone());
    }
    if pushes >= line.1.len() {
        conv.end();
    }
}

fn play(conv: &ConversationStore, lines: &[Line]) {
    for line in lines {
        take_in(conv, line, usize::MAX);
    }
}

/// The items without the ids the engine names messages by, which differ from
/// run to run.
fn plain(items: &[ConversationItem]) -> Vec<serde_json::Value> {
    items
        .iter()
        .map(|item| {
            let mut value = serde_json::to_value(item).unwrap();
            value.as_object_mut().unwrap().remove("message_id");
            value
        })
        .collect()
}

fn chat(conv: &ConversationStore) -> Vec<serde_json::Value> {
    conv.whole_chat("s")
        .unwrap()
        .map_or(Vec::new(), |c| plain(&c.items))
}

/// What the chat is when nothing ever goes wrong.
fn undisturbed(lines: &[Line]) -> Vec<serde_json::Value> {
    let conv = engine(&file());
    open(&conv, "s");
    play(&conv.from_source("s", "life"), lines);
    chat(&conv)
}

/// An engine that takes in what the journal holds and goes on live.
fn pick_up<'a>(path: &Path, journal: &[Line], live: &'a [Line]) -> (ConversationStore, &'a [Line]) {
    let conv = engine(path);
    open(&conv, "s");
    let source = conv.from_source("s", "life");
    play(&source, journal);
    source.caught_up();
    play(&source, live);
    (conv, live)
}

#[test]
fn an_engine_killed_at_any_point_neither_doubles_nor_loses_anything() {
    let talk = talk();
    let whole = undisturbed(&talk);
    // Killed after `at` lines and `pushes` pushes of the next, having last
    // written after `wrote` lines; the journal is always a little ahead.
    for at in 0..talk.len() {
        for pushes in 0..=talk[at].1.len().saturating_sub(1) {
            for wrote in 0..=at {
                let path = file();
                let conv = engine(&path);
                open(&conv, "s");
                let source = conv.from_source("s", "life");
                play(&source, &talk[..wrote]);
                assert!(conv.flush_chats(LONG));
                play(&source, &talk[wrote..at]);
                take_in(&source, &talk[at], pushes);
                kill(conv, source);
                let replayed = at + 1;
                let (conv, _) = pick_up(&path, &talk[..replayed], &talk[replayed..]);
                let what = format!("killed at {at}.{pushes}, written at {wrote}");
                assert_eq!(chat(&conv), whole, "{what}");
                // And it is all on disk the same way.
                assert!(conv.flush_chats(LONG));
                conv.forget("s");
                assert_eq!(chat(&engine(&path)), whole, "{what}, on disk");
            }
        }
    }
}

/// `kill -9`: nothing is written any more, no driver winds down.
fn kill(conv: ConversationStore, source: ConversationStore) {
    conv.close_chats_as_killed();
    drop((conv, source));
}

#[test]
fn a_write_in_the_middle_of_a_record_takes_neither_half_of_it() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let source = conv.from_source("s", "life");
    let talk = talk();
    play(&source, &talk[..5]);
    take_in(&source, &talk[5], 1);
    assert!(!conv.flush_chats(Duration::from_millis(60)));
    kill(conv, source);
    let conv = engine(&path);
    assert_eq!(chat(&conv), Vec::<serde_json::Value>::new());
    let (conv, _) = pick_up(&path, &talk, &[]);
    assert_eq!(chat(&conv), undisturbed(&talk));
}

#[test]
fn an_engine_killed_again_and_again_neither_doubles_nor_loses_anything() {
    let talk = talk();
    let whole = undisturbed(&talk);
    for step in 1..5 {
        let path = file();
        for at in (0..talk.len()).step_by(step) {
            // Also killed during the replay, with nothing taken in for good.
            let conv = engine(&path);
            open(&conv, "s");
            let source = conv.from_source("s", "life");
            play(&source, &talk[..at / 2]);
            conv.flush_chats(LONG);
            kill(conv, source);

            let (conv, _) = pick_up(&path, &talk[..at], &talk[at..talk.len().min(at + step)]);
            conv.flush_chats(LONG);
            drop(conv);
        }
        let (conv, _) = pick_up(&path, &talk, &[]);
        assert_eq!(chat(&conv), whole, "{step} lines at a time");
    }
}

#[test]
fn a_message_that_reached_the_journal_elsewhere_is_still_shown_once() {
    // The engine sent it after reading three pieces; the shim had already
    // journaled a fourth by then, or had not yet the third.
    let pieces =
        |from: usize, to: usize| (from..to).map(|n| said(vec![vec![says(&n.to_string())]]));
    for lived in 0..=5 {
        for journaled in 0..=5 {
            let live: Vec<Line> = pieces(0, lived)
                .chain([sent("hello")])
                .chain(pieces(lived, 5))
                .collect();
            let journal: Vec<Line> = pieces(0, journaled)
                .chain([sent("hello")])
                .chain(pieces(journaled, 5))
                .collect();
            for wrote in 0..=live.len() {
                let path = file();
                let conv = engine(&path);
                open(&conv, "s");
                let source = conv.from_source("s", "life");
                play(&source, &live[..wrote]);
                assert!(conv.flush_chats(LONG));
                kill(conv, source);
                let (conv, _) = pick_up(&path, &journal, &[]);
                let items = chat(&conv);
                let text: String = items.iter().filter_map(|i| i["text"].as_str()).collect();
                let spoken: String = text.replacen("hello", "", 1);
                assert_eq!(spoken, "01234", "{lived} {journaled} {wrote}: {text}");
            }
        }
    }
}

#[test]
fn a_message_saved_but_never_sent_does_not_swallow_the_next_one() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let source = conv.from_source("s", "life");
    play(&source, &[sent("one"), sent("lost on the way")]);
    assert!(conv.flush_chats(LONG));
    kill(conv, source);
    let (conv, _) = pick_up(&path, &[sent("one")], &[sent("two")]);
    assert!(conv.flush_chats(LONG));
    let texts = |conv: &ConversationStore| -> Vec<String> {
        let items = chat(conv).into_iter();
        items.map(|i| i["text"].as_str().unwrap().into()).collect()
    };
    let all = ["one", "lost on the way", "two"];
    assert_eq!(texts(&conv), all);
    drop(conv);
    let (conv, _) = pick_up(&path, &[sent("one"), sent("two")], &[sent("three")]);
    assert_eq!(texts(&conv)[..3], all);
    assert_eq!(texts(&conv)[3], "three");
}

#[test]
fn another_life_of_the_agent_is_heard_from_its_first_word() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let source = conv.from_source("s", "first");
    assert!(!source.had_messages());
    play(
        &source,
        &[sent("one"), said(vec![vec![says("same words")]])],
    );
    conv.close_chats(false, LONG);
    let conv = engine(&path);
    open(&conv, "s");
    let source = conv.from_source("s", "second");
    assert!(source.had_messages());
    play(&source, &[said(vec![vec![says("same words")]])]);
    assert_eq!(chat(&conv).len(), 3);
}

#[test]
fn whether_there_were_messages_is_answered_alike_when_the_life_is_picked_up_again() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let source = conv.from_source("s", "life");
    // The agent recites an earlier conversation, as no chat of it was saved.
    play(&source, &[said(vec![vec![user("recited")]])]);
    assert!(conv.flush_chats(LONG));
    kill(conv, source);
    let conv = engine(&path);
    open(&conv, "s");
    assert!(!conv.from_source("s", "life").had_messages());
    assert!(conv.from_source("s", "next").had_messages());
}

#[test]
fn an_error_of_the_driver_alone_is_no_message() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let error = ConversationItem::AssistantText {
        text: "⚠️ Error: it did not start".into(),
        message_id: None,
        timestamp: None,
        error: None,
    };
    conv.push("s", vec![error]);
    conv.close_chats(false, LONG);
    let conv = engine(&path);
    open(&conv, "s");
    assert!(!conv.from_source("s", "next").had_messages());
}

#[test]
fn what_others_push_during_a_replay_is_not_of_the_source() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let source = conv.from_source("s", "life");
    play(&source, &[sent("one")]);
    assert!(conv.flush_chats(LONG));
    kill(conv, source);
    let conv = engine(&path);
    open(&conv, "s");
    let source = conv.from_source("s", "life");
    source.begin(Step::Sent);
    source.push("s", vec![user("one")]);
    conv.push("s", vec![tool("a notice")]);
    source.end();
    assert_eq!(chat(&conv).len(), 2);
}

#[test]
fn output_that_is_not_replayed_is_counted_all_the_same() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let source = conv.from_source("s", "life");
    source.skip(2);
    source.caught_up();
    play(&source, &[said(vec![vec![says("third")]])]);
    assert!(conv.flush_chats(LONG));
    kill(conv, source);
    let before = || said(vec![vec![tool("never shown")]]);
    let journal = [before(), before(), said(vec![vec![says("third")]])];
    let (conv, _) = pick_up(&path, &journal, &[]);
    assert_eq!(chat(&conv).len(), 1);
}
