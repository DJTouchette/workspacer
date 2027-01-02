use super::*;
use crate::session::conversation::saving::tests::{tool, user};

fn said(id: &str, text: &str) -> ConversationItem {
    ConversationItem::AssistantText {
        text: text.into(),
        message_id: Some(id.into()),
        timestamp: None,
        error: None,
    }
}

/// A message of the user's with an id.
fn sent(id: &str) -> ConversationItem {
    let mut item = user(id);
    if let ConversationItem::UserMessage { uuid, .. } = &mut item {
        *uuid = Some(id.into());
    }
    item
}

fn notice() -> ConversationItem {
    ConversationItem::Compaction {
        trigger: None,
        pre_tokens: None,
        post_tokens: None,
        timestamp: None,
    }
}

fn turn(items: &[ConversationItem], over: bool) -> Turn {
    Turn {
        items: items.iter().map(|item| (item.clone(), false)).collect(),
        over: over.then_some(1),
        ..Turn::default()
    }
}

/// What becomes of `chat`: its items by where they were in it, `+` before new
/// ones, and `|` where the turns that are over end.
fn settled(chat: &[ConversationItem], turns: &[Turn]) -> String {
    let (entries, over, _) = in_order(chat, turns, (true, true));
    let mut shown: Vec<String> = entries
        .iter()
        .map(|entry| match entry {
            Entry::Held(at) => at.to_string(),
            Entry::New(item) => match &**item {
                ConversationItem::AssistantText { text, .. } => format!("+{text}"),
                item => format!("+{}", &source_of(item).unwrap()[2..]),
            },
        })
        .collect();
    shown.insert(over, "|".into());
    shown.join(" ")
}

#[test]
fn what_only_the_file_has_goes_where_it_is_there() {
    let chat = [sent("u"), tool("b"), said("m", "done")];
    let all = [
        sent("u"),
        tool("a"),
        tool("b"),
        tool("c"),
        said("m", "done"),
    ];
    assert_eq!(settled(&chat, &[turn(&all, true)]), "0 +a 1 +c 2 |");
}

#[test]
fn an_answer_that_is_not_in_the_file_yet_is_the_last() {
    let chat = [sent("u"), said("m", "I am ")];
    let begun = turn(&[sent("u"), tool("a"), tool("b")], false);
    assert_eq!(settled(&chat, &[begun]), "| 0 +a +b 1");
}

#[test]
fn a_message_in_pieces_becomes_a_whole_one_where_the_file_has_it() {
    let chat = [sent("u"), said("m", "I am "), tool("a"), said("m", "done")];
    let all = [sent("u"), tool("a"), said("m", "I am done")];
    assert_eq!(settled(&chat, &[turn(&all, true)]), "0 2 +I am done |");
    // Only its start was heard.
    let all = turn(&[sent("u"), said("m", "I am done")], true);
    assert_eq!(settled(&chat[..2], &[all]), "0 +I am done |");
}

#[test]
fn an_id_says_which_call_it_is_only_within_its_turn() {
    let turns = [
        turn(&[sent("u1"), tool("call_0"), tool("call_1")], true),
        turn(&[sent("u2"), tool("call_0"), tool("call_1")], true),
    ];
    // The second turn's are missing, and then the first one's.
    let chat = [sent("u1"), tool("call_0"), tool("call_1"), sent("u2")];
    assert_eq!(settled(&chat, &turns), "0 1 2 3 +call_0 +call_1 |");
    let chat = [sent("u1"), sent("u2"), tool("call_0"), tool("call_1")];
    assert_eq!(settled(&chat, &turns), "0 +call_0 +call_1 1 2 3 |");
}

#[test]
fn what_is_there_twice_in_a_turn_is_so_once() {
    let chat = [sent("u"), tool("a"), tool("a"), tool("b")];
    let all = turn(&[sent("u"), tool("a"), tool("b")], true);
    assert_eq!(settled(&chat, &[all]), "0 1 3 |");
}

#[test]
fn a_message_that_waits_is_the_last_with_what_follows_it() {
    let chat = [sent("u1"), sent("u2"), tool("call_0")];
    let first = [sent("u1"), tool("call_0"), said("m", "done")];
    // `call_0` of the first turn, heard after the next message was sent.
    assert_eq!(settled(&chat, &[turn(&first, true)]), "0 2 +done | 1");
    // The turn that began with it is not in the file yet.
    let chat = [sent("u1"), tool("call_0"), sent("u2"), tool("call_0")];
    assert_eq!(settled(&chat, &[turn(&first, true)]), "0 1 +done | 2 3");
}

#[test]
fn what_is_in_no_file_stays_behind_what_it_followed() {
    let chat = [sent("u"), tool("a"), notice(), said("m", "done")];
    let all = [sent("u"), tool("a"), tool("b"), said("m", "done")];
    assert_eq!(settled(&chat, &[turn(&all, true)]), "0 1 2 +b 3 |");
}

#[test]
fn a_chat_that_has_it_all_stays_as_it_is() {
    let chat = [sent("u1"), tool("a"), sent("u2"), said("m", "so")];
    let turns = [
        turn(&[sent("u1"), tool("a")], true),
        turn(&[sent("u2"), said("m", "so")], false),
    ];
    assert_eq!(settled(&chat, &turns), "0 1 | 2 3");
}

#[test]
fn where_every_call_has_the_same_id_one_is_known_by_what_it_says() {
    let call = |command: &str| ConversationItem::ToolUse {
        id: "call_0".into(),
        name: "Bash".into(),
        input: serde_json::json!({ "command": command }),
        timestamp: None,
    };
    let result = |content: &str| ConversationItem::ToolResult {
        tool_use_id: "call_0".into(),
        content: content.into(),
        is_error: false,
        timestamp: None,
    };
    // Nobody was told of the second.
    let all = ["a", "b", "c"].map(|one| [call(one), result(one)]).concat();
    let chat = [call("a"), result("a"), call("c"), result("c")];
    assert_eq!(
        settled(&chat, &[turn(&all, true)]),
        "0 1 +call_0 +call_0 2 3 |"
    );
    // The third is not in the file yet.
    let begun = turn(&all[..4], false);
    assert_eq!(settled(&chat, &[begun]), "| 0 1 +call_0 +call_0 2 3");
}

#[test]
fn a_result_that_has_only_the_end_gets_the_rest() {
    let result = |id: &str, content: &str| ConversationItem::ToolResult {
        tool_use_id: id.into(),
        content: content.into(),
        is_error: true,
        timestamp: None,
    };
    let all = [
        sent("u"),
        tool("a"),
        result("a", "one\ntwo\n"),
        tool("b"),
        result("b", "rejected by user"),
        tool("c"),
        result("c", "two\n"),
    ];
    let mut chat = all.clone();
    chat[2] = result("a", "two\n");
    chat[4] = result("b", "");
    chat[6] = result("c", "one\ntwo\n");
    let (entries, ..) = in_order(&chat, &[turn(&all, true)], (true, true));
    let now = entries.iter().map(|entry| match entry {
        Entry::Held(at) => chat[*at].clone(),
        Entry::New(item) => (**item).clone(),
    });
    let mut whole = all;
    whole[6] = chat[6].clone();
    let text = |items: &[ConversationItem]| format!("{items:?}");
    assert_eq!(text(&now.collect::<Vec<_>>()), text(&whole));
}

#[test]
fn old_output_that_was_removed_does_not_come_back_where_ids_repeat() {
    let result = |content: &str| ConversationItem::ToolResult {
        tool_use_id: "call_0".into(),
        content: content.into(),
        is_error: false,
        timestamp: None,
    };
    let call = |script: String| ConversationItem::ToolUse {
        id: "call_0".into(),
        name: "Bash".into(),
        input: serde_json::json!({ "script": script }),
        timestamp: None,
    };
    let whole = [
        sent("u"),
        call("a".repeat(5000)),
        result("one"),
        call("b".repeat(5000)),
        result("two"),
    ];
    let cut = whole.iter().map(|item| {
        let body = serde_json::to_value(item).unwrap();
        let of = crate::store::chats::aging::Output {
            id: 0,
            kind: body["kind"].as_str().unwrap().into(),
            body: body.to_string(),
            call: None,
        };
        let cut = super::super::trim::trimmed(&of);
        cut.map_or(item.clone(), |body| serde_json::from_str(&body).unwrap())
    });
    let cut: Vec<_> = cut.collect();
    assert_eq!(settled(&cut, &[turn(&whole, false)]), "| 0 1 2 3 4");
    // What came after that is whole.
    let half = [&cut[..3], &whole[3..]].concat();
    assert_eq!(settled(&half, &[turn(&whole, false)]), "| 0 1 2 3 4");
    // The chat was never told of the first ones.
    let late = [&cut[..1], &cut[3..]].concat();
    assert_eq!(
        settled(&late, &[turn(&whole, false)]),
        "| 0 +call_0 +call_0 1 2"
    );
}

/// The chat after `heard` was said in it and then put in order with a file that
/// has `all`, and after the agent rested then: see `beside::tests::words`.
fn settled_with_links(heard: Vec<Vec<ConversationItem>>, all: &[ConversationItem]) -> String {
    use crate::session::conversation::beside::tests::{that_derives, words};
    let conv = that_derives(ConversationStore::new());
    for items in heard {
        conv.push("s", items);
    }
    let since = conv.since("s", 0).unwrap();
    let turns = [turn(all, true)];
    let history = History::default();
    let changes = conv.changes("s", &since, &turns, &history, (true, true));
    assert_eq!(changes.items.len(), changes.were.len());
    if let Some(over) = changes.over {
        assert!(over <= since.seq + changes.items.len() as u64);
    }
    assert!(conv.change("s", &since, changes, &mut Place::default()));
    conv.message_over("s");
    let (_, items) = conv.snapshot("s").unwrap();
    words(&items).join(" ")
}

#[test]
fn what_follows_from_what_was_missed_comes_with_it_once() {
    use crate::session::conversation::beside::tests::result;
    let all = [
        sent("u"),
        tool("a"),
        result("a", "1"),
        said("m", "On o/r#2 not o/r#3"),
        tool("b"),
        result("b", "2"),
        said("n", "And o/r#4"),
    ];
    let heard = vec![
        vec![sent("u")],
        vec![tool("a")],
        vec![result("a", "1")],
        vec![said("m", "On o/r#2")],
        vec![tool("b")],
    ];
    let settled = settled_with_links(heard, &all);
    for link in ["@a=1", "@o/r#2", "@o/r#3", "@b=2", "@o/r#4"] {
        assert_eq!(settled.matches(link).count(), 1, "{link}: {settled}");
    }
}

#[test]
fn a_message_that_was_being_written_has_its_links_once_its_turn_is_in_order() {
    use crate::session::conversation::beside::tests::result;
    let start = || vec![sent("u")];
    // The file has it whole.
    let all = [sent("u"), said("m", "On o/r#2 not o/r#3")];
    let heard = vec![start(), vec![said("m", "On o/r#2")]];
    assert_eq!(
        settled_with_links(heard, &all),
        ">u \"On o/r#2 not o/r#3 @o/r#2 @o/r#3"
    );
    // All of it was heard, and not what came behind it.
    let all = [
        sent("u"),
        said("m", "On o/r#2"),
        tool("b"),
        result("b", "2"),
    ];
    let heard = || vec![start(), vec![said("m", "On o/")], vec![said("m", "r#2")]];
    let whole = ">u \"On o/r#2 @o/r#2 !b =b @b=2";
    assert_eq!(settled_with_links(heard(), &all), whole);
    assert_eq!(
        settled_with_links(heard(), &all[..2]),
        ">u \"On o/r#2 @o/r#2"
    );
}

#[test]
fn a_message_that_was_being_written_has_its_links_where_it_is_moved_to() {
    use crate::session::conversation::beside::tests::result;
    let m = || vec![said("m", "On o/r#2")];
    // It is the last one only now.
    let heard = vec![vec![sent("u"), tool("a")], m(), vec![result("a", "1")]];
    let all = [
        sent("u"),
        tool("a"),
        result("a", "1"),
        said("m", "On o/r#2"),
    ];
    let settled = settled_with_links(heard, &all);
    assert_eq!(settled.matches("@o/r#2").count(), 1, "{settled}");
    assert!(settled.ends_with("\"On o/r#2 @o/r#2"), "{settled}");
    // Something is missing on both sides of it.
    let all = [sent("u"), tool("a"), said("m", "On o/r#2"), tool("b")];
    assert_eq!(
        settled_with_links(vec![vec![sent("u")], m()], &all),
        ">u !a \"On o/r#2 @o/r#2 !b"
    );
}

#[test]
fn a_result_behind_a_message_that_is_being_written_does_not_end_it() {
    use crate::session::conversation::beside::tests::result;
    let m = || said("m", "On o/r#2");
    let mut heard = vec![vec![sent("u"), tool("a")], vec![m()]];
    // Only the result is missing.
    let all = [sent("u"), tool("a"), m(), result("a", "1")];
    let settled = settled_with_links(heard.clone(), &all);
    for link in ["@a=1", "@o/r#2"] {
        assert_eq!(settled.matches(link).count(), 1, "{settled}");
    }
    // It was heard, and what the agent did next was not.
    heard.push(vec![result("a", "1")]);
    let all = [&all[..], &[tool("b")]].concat();
    let settled = settled_with_links(heard, &all);
    for link in ["@a=1", "@o/r#2"] {
        assert_eq!(settled.matches(link).count(), 1, "{settled}");
    }
    assert!(settled.ends_with("!b"), "{settled}");
}

#[test]
fn a_call_with_the_id_of_another_has_what_follows_from_it() {
    use crate::session::conversation::beside::tests::result;
    let all = [
        sent("u"),
        tool("a"),
        result("a", "1"),
        tool("a"),
        result("a", "2"),
    ];
    let heard = vec![vec![sent("u")], vec![tool("a")], vec![result("a", "1")]];
    let settled = settled_with_links(heard, &all);
    assert_eq!(settled.matches("@a=1").count(), 1, "{settled}");
    assert_eq!(settled.matches('!').count(), 2, "{settled}");
    assert_eq!(settled.matches("@a=2").count(), 1, "{settled}");
}
