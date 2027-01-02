use std::sync::{Arc, Mutex};

use super::*;
use crate::session::conversation::child_chat;
use crate::session::conversation::file::TakenBack;
use crate::session::conversation::saving::tests::{engine, file, open, says, tool, user, LONG};
use crate::session::state::{Provider, SessionMode};
use crate::session::{SessionState, SessionStore};
use crate::store::{history::HistoryFacts, Db};

type Told = Arc<Mutex<Vec<(String, (u64, u64), Option<String>)>>>;

fn listening(conv: &ConversationStore) -> Told {
    let told = Told::default();
    let keep = told.clone();
    conv.set_use_store(move |id, used| {
        let said = (id.to_owned(), numbers(used), used.first_prompt.clone());
        keep.lock().unwrap().push(said);
        true
    });
    told
}

fn last(told: &Told) -> ((u64, u64), Option<String>) {
    let told = told.lock().unwrap();
    let (_, numbers, first) = told.last().expect("something was told").clone();
    (numbers, first)
}

#[test]
fn a_chat_is_counted_on_through_lives_and_what_was_taken_back() {
    let path = file();
    {
        let conv = engine(&path);
        let told = listening(&conv);
        open(&conv, "s");
        conv.push("s", vec![user("first"), says("yes"), tool("c1")]);
        assert_eq!(last(&told), ((1, 1), Some("first".into())));
        let second = ConversationItem::UserMessage {
            text: "second".into(),
            uuid: Some("u2".into()),
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        };
        conv.push("s", vec![second]);
        assert!(conv.truncate_before_user("s", "u2"));
        conv.push("s", vec![user("other")]);
        assert_eq!(last(&told), ((3, 1), Some("first".into())));
        conv.flush_chats(LONG);
    }
    let conv = engine(&path);
    let told = listening(&conv);
    open(&conv, "s");
    // Told as it is opened, before the agent says anything.
    assert_eq!(last(&told), ((3, 1), Some("first".into())));
    conv.push("s", vec![tool("c2")]);
    assert_eq!(last(&told), ((3, 2), Some("first".into())));
}

#[test]
fn what_is_put_before_an_answer_is_counted_and_the_answer_is_not_again() {
    let conv = engine(&file());
    let told = listening(&conv);
    open(&conv, "s");
    let answer = ConversationItem::AssistantText {
        text: "half".into(),
        message_id: Some("m1".into()),
        timestamp: None,
        error: None,
    };
    conv.push("s", vec![user("first"), answer, user("waits")]);
    assert!(conv.push_before("s", "m1", vec![tool("c1")]));
    assert_eq!(last(&told), ((2, 1), Some("first".into())));
}

#[test]
fn what_makes_room_for_an_earlier_word_is_counted_once() {
    let conv = ConversationStore::new();
    let told = listening(&conv);
    let second = ConversationItem::UserMessage {
        text: "second".into(),
        uuid: None,
        receipt_uuid: None,
        message_id: Some("m2".into()),
        timestamp: None,
    };
    conv.push("s", vec![second, tool("c2")]);
    conv.before_message("s", "m2", || {
        conv.push("s", vec![user("first"), tool("c1")])
    });
    assert_eq!(last(&told), ((2, 2), Some("first".into())));
}

#[test]
fn a_rewind_in_the_file_leaves_the_totals() {
    let conv = engine(&file());
    let told = listening(&conv);
    open(&conv, "s");
    let sent = |id: &str| ConversationItem::UserMessage {
        text: id.into(),
        uuid: Some(id.into()),
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    };
    conv.push(
        "s",
        vec![sent("first"), tool("c1"), sent("second"), tool("c2")],
    );
    for id in ["second", "first"] {
        let back = TakenBack {
            uuid: id.into(),
            at: None,
            with: None,
        };
        conv.go_back("s", &back, &Default::default());
    }
    assert!(conv.snapshot("s").unwrap().1.is_empty());
    conv.push("s", vec![sent("other")]);
    assert_eq!(last(&told), ((3, 2), Some("first".into())));
}

#[test]
fn a_subagents_words_are_not_its_sessions() {
    let conv = ConversationStore::new();
    let told = listening(&conv);
    conv.push(&child_chat("s", "a"), vec![user("task"), tool("c1")]);
    assert!(told.lock().unwrap().is_empty());
    conv.push("s", vec![user("mine")]);
    assert_eq!(last(&told), ((1, 0), Some("mine".into())));

    // Nor once they are written, which tells it again.
    let conv = engine(&file());
    let told = listening(&conv);
    open(&conv, "s");
    conv.push("s", vec![user("mine")]);
    let key = child_chat("s", "a");
    conv.open_log(&key, "opencode", None, None, false);
    conv.push(&key, vec![user("task"), tool("c1"), tool("c2")]);
    assert!(conv.flush_chats(LONG));
    let told = told.lock().unwrap();
    assert!(
        told.iter()
            .all(|(id, numbers, _)| id == "s" && *numbers == (1, 0)),
        "{told:?}"
    );
}

#[test]
fn only_sessions_whose_driver_does_not_count_are_raised() {
    let store = SessionStore::new();
    for (id, provider) in [("c", "claude"), ("o", "opencode")] {
        store.register_managed(id, "/work", provider);
    }
    let used = SessionUse {
        prompts: 2,
        tool_calls: 3,
        first_prompt: Some("hello".into()),
    };
    assert!(store.counted_in_chat("c", &used));
    assert!(store.counted_in_chat("o", &used));
    assert!(!store.counted_in_chat("gone", &used));
    assert_eq!(store.get("c").unwrap().user_prompts, 0);
    let counted = store.get("o").unwrap();
    assert_eq!((counted.user_prompts, counted.tool_calls), (2, 3));
}

/// A session stopped before its prompts were counted gets them at the next
/// start, from its chat.
#[test]
fn history_learns_the_first_prompt_of_earlier_chats() {
    let path = file();
    {
        let conv = engine(&path);
        open(&conv, "s");
        conv.push("s", vec![user("find me"), tool("c1")]);
        conv.flush_chats(LONG);
    }
    let db = Db::open(path.with_extension("state")).unwrap();
    let mut state = SessionState::new("s".into(), Some("/work".into()));
    state.provider = Provider::from("acp");
    state.mode = SessionMode::Stopped;
    db.record_history(&[(HistoryFacts::from_state(&state), true)])
        .unwrap();
    assert_eq!(db.never_prompted().unwrap(), ["s"]);

    let conv = ConversationStore::new();
    conv.set_use_store(|_, _| false);
    conv.save_chats_in(&path, &db);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !db.never_prompted().unwrap().is_empty() {
        assert!(std::time::Instant::now() < until, "it never learns it");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let row = db.history_row("s").unwrap().unwrap();
    assert_eq!(row.first_prompt.as_deref(), Some("find me"));
    assert_eq!((row.user_prompts, row.tool_calls), (1, 1));
}
