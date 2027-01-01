//! A terminal session's chat comes from its transcript alone.

use super::super::file::FileReader;
use super::super::import::tests::{said, Transcript};
use super::super::saving::tests::{engine, file, LONG};
use super::*;

/// An engine with the terminal session `s`, whose agent it just started or
/// picked up.
pub(super) fn terminal(chats: &Path) -> (SessionStore, ConversationStore) {
    let store = SessionStore::new();
    store.register_managed("s", "/work", "claude");
    store.set_transport("s", Transport::Pty);
    (store, engine(chats))
}

async fn tail(engine: &(SessionStore, ConversationStore), transcript: &Transcript) -> Vec<String> {
    let path = transcript.path.to_str().unwrap();
    crate::session::transcript::allow_root(transcript.path.parent().unwrap().to_path_buf());
    tail_one(&engine.0, &engine.1, "s", path).await.unwrap();
    assert!(engine.1.flush_chats(LONG));
    said(&engine.1, "s")
}

#[tokio::test]
async fn a_terminals_chat_is_the_same_whenever_its_engine_is_killed() {
    let mut transcript = Transcript::conversation();
    transcript.compacts();
    transcript.says("u3", "three");
    transcript.replies("a3", "third");
    let rows = std::fs::read_to_string(&transcript.path).unwrap();
    let whole = tail(&terminal(&file()), &transcript).await;
    assert_eq!(whole.len(), 9);
    std::fs::write(&transcript.path, "").unwrap();
    let chats = file();
    let mut lines = rows.split_inclusive('\n').peekable();
    let mut n = 0;
    while lines.peek().is_some() {
        let engine = terminal(&chats);
        tail(&engine, &transcript).await;
        for line in lines.by_ref().take(1 + n % 3) {
            // A row is not always written at once.
            let (head, rest) = line.split_at(line.len() / 2);
            transcript.write(head);
            tail(&engine, &transcript).await;
            transcript.write(rest);
            tail(&engine, &transcript).await;
        }
        // This one was written while no engine ran.
        lines
            .by_ref()
            .take(n % 2)
            .for_each(|line| transcript.write(line));
        n += 1;
    }
    let engine = terminal(&chats);
    assert_eq!(tail(&engine, &transcript).await, whole);
}

#[tokio::test]
async fn a_chat_whose_engine_was_killed_while_it_read_is_not_taken_for_whole() {
    let mut transcript = Transcript::new();
    for n in 0..1000 {
        transcript.says(&format!("u{n}"), &format!("ask {n}"));
        transcript.replies(&format!("a{n}"), &format!("answer {n}"));
    }
    let chats = file();
    let read = tail(&terminal(&chats), &transcript).await;
    assert!(!read.is_empty() && read.len() < 2000, "{}", read.len());
    let conv = engine(&chats);
    assert!(!conv.is_up_to("s", &transcript.path).unwrap());
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s").len(), 2000);
}

/// The tailer has it open, and comes to it a moment later.
#[tokio::test]
async fn who_reads_a_terminals_chat_gets_what_was_just_written() {
    let dir = super::super::tests::Scratch::new();
    let db = crate::store::Db::open(dir.0.join("state.db")).unwrap();
    let engine = terminal(&file());
    let (store, conv) = engine.clone();
    let mut transcript = Transcript::conversation();
    crate::session::transcript::allow_root(transcript.path.parent().unwrap().to_path_buf());
    let path = transcript.path.to_str().unwrap().to_owned();
    let read = || async {
        let brought =
            crate::daemon::chat_import::bring_up_whole(&conv, &db, "s", store.get("s")).await;
        brought.unwrap();
        said(&conv, "s").len()
    };
    let tails_later = |opens: bool| {
        let ((store, conv), path) = (engine.clone(), path.clone());
        let reading = opens.then(|| {
            let reading = conv.reads_along("s", Path::new(&path));
            conv.open_chat("s", "claude", Some("/work"), conv.load_chat("s"));
            reading
        });
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(reading);
            tail_one(&store, &conv, "s", &path).await.unwrap();
        })
    };
    let tailed = tails_later(true);
    assert_eq!(read().await, 6);
    tailed.await.unwrap();
    transcript.says("u3", "three");
    let tailed = tails_later(false);
    assert_eq!(read().await, 7);
    tailed.await.unwrap();
    // One at work says more anyway: nobody waits for that.
    store.set_managed_mode(
        "s",
        SessionMode::Responding,
        crate::session::state::PendingWrite::Resolve(crate::session::state::PendingOwner::Primary),
    );
    transcript.replies("a3", "third");
    assert_eq!(read().await, 7);
}

#[tokio::test]
async fn a_rewind_in_the_terminal_takes_the_messages_out_of_the_chat() {
    let chats = file();
    let engine = terminal(&chats);
    let mut transcript = Transcript::new();
    transcript.says("u1", "one");
    transcript.replies("a1", "first");
    let there = transcript.tip.clone();
    transcript.says("u2", "two");
    transcript.replies("a2", "second");
    assert_eq!(
        tail(&engine, &transcript).await,
        ["> one", "first", "> two", "second"]
    );
    transcript.tip = there;
    transcript.says("u3", "two, better");
    let rewound = ["> one", "first", "> two, better"];
    assert_eq!(tail(&engine, &transcript).await, rewound);
    // The rows stay in the file; the next engine leaves them there.
    let next = terminal(&chats);
    assert_eq!(tail(&next, &transcript).await, rewound);
}

/// A `/branch` copies the messages with their ids.
#[tokio::test]
async fn a_rewind_in_a_branch_keeps_what_the_first_conversation_has() {
    let chats = file();
    let engine = terminal(&chats);
    let mut one = Transcript::new();
    one.says("u1", "one");
    one.replies("a1", "first");
    let there = one.tip.clone();
    one.says("u2", "two");
    one.replies("a2", "second");
    tail(&engine, &one).await;
    let mut branch = one.copied("branch.jsonl");
    for file in [&one, &branch] {
        let path = file.path.to_str().unwrap();
        engine.0.edit_state("s", |state| {
            state.goes_on_in(path);
        });
    }
    tail(&engine, &branch).await;
    branch.tip = there.clone();
    branch.says("u3", "three");
    branch.replies("a3", "third");
    tail(&engine, &branch).await;
    one.says("u4", "four");
    one.replies("a4", "fourth");
    let all = ["> one", "first", "> two", "second"];
    let all = [&all[..], &["> three", "third", "> four", "fourth"]].concat();
    assert_eq!(tail(&engine, &one).await, all);
    // Then there too.
    one.tip = there;
    one.says("u5", "five");
    let left = ["> one", "first", "> three", "third", "> five"];
    assert_eq!(tail(&engine, &one).await, left);
}

/// Two background agents came back, and each time the API refused.
#[tokio::test]
async fn a_second_error_in_a_turn_is_in_the_chat_wherever_the_engine_stopped() {
    let error = "⚠️ Error: API Error: 400 no\n";
    for stops in 0..16 {
        let chats = file();
        let mut engine = terminal(&chats);
        let mut file = Transcript::new();
        file.says("u1", "one");
        file.replies("a1", "first");
        file.says("u2", "two");
        file.replies("a2", "second");
        tail(&engine, &file).await;
        for nth in 0..2 {
            file.says(
                &format!("n{nth}"),
                "<task-notification>\n<status>completed</status>\n</task-notification>",
            );
            if stops & 1 << (2 * nth) != 0 {
                tail(&engine, &file).await;
                engine = terminal(&chats);
            }
            file.fails(&format!("e{nth}"), "API Error: 400 no");
            tail(&engine, &file).await;
            if stops & 2 << (2 * nth) != 0 {
                engine = terminal(&chats);
            }
        }
        // A `/branch` copies them.
        for file in [&file, &file.copied("branch.jsonl")] {
            let chat = tail(&engine, file).await.concat();
            let whole = format!("> onefirst> twosecond{error}{error}");
            assert_eq!(chat, whole, "{stops}");
        }
    }
}

#[tokio::test]
async fn a_rewind_takes_nothing_of_another_conversation_out_of_the_chat() {
    let chats = file();
    let engine = terminal(&chats);
    let mut one = Transcript::new();
    one.says("u1", "one");
    one.replies("a1", "first");
    let there = one.tip.clone();
    one.says("u2", "two");
    one.replies("a2", "second");
    tail(&engine, &one).await;
    let mut other = Transcript::new();
    other.says(
        "clear",
        "<command-name>/clear</command-name><command-args></command-args>",
    );
    other.says("v1", "three");
    other.replies("b1", "third");
    tail(&engine, &other).await;
    one.says("u4", "four");
    one.replies("a4", "fourth");
    assert_eq!(tail(&engine, &one).await.len(), 9);
    one.tip = there;
    one.says("u5", "two, better");
    let mut chat = tail(&engine, &one).await;
    assert!(chat.remove(2).contains("SlashCommand"), "{chat:?}");
    let rewound = ["> one", "first", "> three", "third", "> two, better"];
    assert_eq!(chat, rewound);
    let next = terminal(&chats);
    chat = tail(&next, &one).await;
    chat.remove(2);
    assert_eq!(chat, rewound);
}

#[tokio::test]
async fn words_queued_in_a_terminal_can_be_typed_again_after_an_engine_restart() {
    let chats = file();
    let mut transcript = Transcript::conversation();
    transcript.queued("q", "continue");
    let queued = tail(&terminal(&chats), &transcript).await;
    assert_eq!(queued.last().unwrap(), "> continue");
    let engine = terminal(&chats);
    tail(&engine, &transcript).await;
    transcript.says("u3", "continue");
    let chat = tail(&engine, &transcript).await;
    assert_eq!(chat[queued.len()..], ["> continue"]);
}

#[tokio::test]
async fn a_cleared_terminal_goes_on_in_its_new_transcript() {
    let chats = file();
    let engine = terminal(&chats);
    let mut before = Transcript::conversation();
    let first = tail(&engine, &before).await;
    let mut cleared = Transcript::new();
    cleared.says(
        "clear",
        "<command-name>/clear</command-name><command-args></command-args>",
    );
    assert_eq!(tail(&engine, &cleared).await, first);
    // Killed before anything else was said in it.
    let engine = terminal(&chats);
    assert_eq!(tail(&engine, &cleared).await, first);
    cleared.says("v1", "a new start");
    let chat = tail(&engine, &cleared).await;
    assert_eq!(chat[..first.len()], first);
    let new = &chat[first.len()..];
    assert_eq!(new.len(), 2, "{new:?}");
    assert!(new[0].contains("SlashCommand"), "{new:?}");
    assert_eq!(new[1], "> a new start");
    // Resumed from the one before.
    before.says("u3", "three");
    let engine = terminal(&chats);
    let chat = tail(&engine, &before).await;
    assert_eq!(chat[chat.len() - 2..], ["> a new start", "> three"]);
}

/// A reader finds the transcript of a terminal that just started before the
/// tailer does, and brings the chat up to it while the tailer opens it.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_read_while_the_tailer_opens_it_has_everything_once() {
    let transcript = Transcript::conversation();
    crate::session::transcript::allow_root(transcript.path.parent().unwrap().to_path_buf());
    let path = transcript.path.to_str().unwrap();
    let whole = tail(&terminal(&file()), &transcript).await;
    for n in 0..150 {
        let engine = terminal(&file());
        let conv = engine.1.clone();
        let file = transcript.path.clone();
        let reader = tokio::task::spawn_blocking(move || {
            let reader = || -> Box<dyn FileReader> {
                Box::new(ClaudeFile::new(false, ApiErrorMarking::Tailer))
            };
            conv.import_chat("s", "claude", &file, reader, &History::default())
                .unwrap();
        });
        tokio::time::sleep(std::time::Duration::from_micros(n * 20)).await;
        tail_one(&engine.0, &engine.1, "s", path).await.unwrap();
        reader.await.unwrap();
        assert_eq!(said(&engine.1, "s"), whole);
        // The importer has not ended the chat of a session that runs.
        assert!(engine.1.is_driven("s"));
    }
}

/// An engine that kept no list left it in another session's transcript, which
/// that one goes on in.
#[tokio::test]
async fn a_terminals_chat_loses_anothers_words_once_it_is_known_to_be_in_its_own() {
    let mut own = Transcript::new();
    own.says("u1", "one");
    own.replies("a1", "first");
    let mut others = Transcript::new();
    others.says("u2", "theirs");
    others.replies("a2", "told them");
    let path = |transcript: &Transcript| transcript.path.to_str().unwrap().to_owned();
    let named = others.path.with_file_name("two.jsonl");
    std::fs::rename(&others.path, &named).unwrap();
    others.path = named;
    for transcript in [&own, &others] {
        crate::session::transcript::allow_root(transcript.path.parent().unwrap().to_path_buf());
    }
    let engine = terminal(&file());
    engine.0.edit_state("s", |state| {
        state.transcript_path = Some(path(&others));
        state.earlier_transcripts = vec![path(&own)];
        state.may_be_anothers = true;
    });
    engine.0.is_in_anothers("s");
    while tail(&engine, &others).await.len() < 4 {}
    own.says("u3", "two");
    others.says("u4", "theirs too");
    for _ in 0..4 {
        assert_eq!(tail(&engine, &others).await.len(), 4);
    }
    engine
        .0
        .edit_state("s", |state| state.goes_on_in(&path(&own)));
    for _ in 0..4 {
        tail(&engine, &own).await;
    }
    assert_eq!(said(&engine.1, "s"), ["> one", "first", "> two"]);
}

#[tokio::test]
async fn a_terminals_chat_has_all_of_its_transcript_once_it_is_known_to_be_in_it() {
    let mut now = Transcript::new();
    now.says("u2", "two");
    let path = now.path.to_str().unwrap().to_owned();
    crate::session::transcript::allow_root(now.path.parent().unwrap().to_path_buf());
    let engine = terminal(&file());
    engine.0.edit_state("s", |state| {
        state.transcript_path = Some(path.clone());
        state.may_be_anothers = true;
    });
    while tail(&engine, &now).await.is_empty() {}
    now.replies("a2", "second");
    now.says("u3", "three");
    for _ in 0..4 {
        assert_eq!(tail(&engine, &now).await, ["> two"]);
    }
    engine.0.edit_state("s", |state| state.goes_on_in(&path));
    for _ in 0..4 {
        tail(&engine, &now).await;
    }
    assert_eq!(said(&engine.1, "s"), ["> two", "second", "> three"]);
}
