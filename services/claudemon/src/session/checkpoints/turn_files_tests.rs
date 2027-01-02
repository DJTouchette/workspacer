//! What commands changed during a turn, in the chat: each file once, named as
//! the session names it, and nothing that a tool named or a pull brought.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use super::tests::*;
use super::*;
use crate::session::conversation::changed_files::{Changed, Entry, Gather};
use crate::session::conversation::{By, ConversationItem, Link, Linked, Opens, Via};
use crate::session::Provider;

const ID: &str = "sess-files";

fn item(value: Value) -> ConversationItem {
    serde_json::from_value(value).unwrap()
}

fn now() -> String {
    let now = time::OffsetDateTime::now_utc();
    now.format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

fn user(text: &str) -> ConversationItem {
    item(json!({"kind": "user_message", "text": text, "timestamp": now()}))
}

fn says(text: &str) -> ConversationItem {
    item(json!({"kind": "assistant_text", "text": text, "timestamp": now()}))
}

/// An agent in `cwd` whose chat begins with a message.
fn agent(cwd: &Path) -> (SessionStore, ConversationStore) {
    let (store, conv) = session(cwd, ID);
    conv.push(ID, vec![user("go on")]);
    (store, conv)
}

/// A tool call that did what it says to `path`.
fn calls(conv: &ConversationStore, tool: &str, path: &str) {
    called(conv, tool, json!({ "file_path": path }), false);
}

fn called(conv: &ConversationStore, tool: &str, input: Value, is_error: bool) {
    let id = format!("call-{}", uuid::Uuid::new_v4());
    let call = json!({"kind": "tool_use", "id": id, "name": tool, "input": input});
    let result = json!({"kind": "tool_result", "tool_use_id": id, "content": "done",
        "is_error": is_error, "timestamp": now()});
    conv.push(ID, vec![item(call), item(result)]);
}

fn removes(conv: &ConversationStore, path: &Path) {
    let changes = json!([{"path": path, "kind": {"type": "delete"}, "diff": ""}]);
    called(conv, "apply_patch", json!({ "changes": changes }), false);
}

/// Wait until the last turn is over and the chat was told of it.
async fn until_told(store: &SessionStore) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let slot = store.checkpoints().slot(ID);
        let is_told = {
            let state = slot.state.lock().unwrap();
            state.phase == Phase::Idle && state.telling == 0 && state.last_working == Some(false)
        };
        if is_told {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "not told");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A turn that does `work`, and its end.
async fn turn_of(store: &SessionStore, work: impl FnOnce()) {
    mode(store, ID, SessionMode::Responding);
    until_working(store, ID).await;
    work();
    mode(store, ID, SessionMode::Input);
    // The end was seen.
    while store.checkpoints().slot(ID).phase() == Phase::Active {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until_told(store).await;
}

fn folder_items_of(conv: &ConversationStore) -> Vec<(Changed, bool, Option<u64>)> {
    let items = conv.snapshot(ID).map(|(_, items)| items);
    let files = items.into_iter().flatten().filter_map(|item| match item {
        ConversationItem::File {
            path,
            old_path,
            change,
            shared,
            more,
            linked:
                Linked {
                    id,
                    link:
                        Link {
                            open: Opens::File,
                            target,
                        },
                    via: Via::Folder,
                    by: By {
                        tool_use_id: None, ..
                    },
                    timestamp: Some(_),
                },
        } => {
            assert_eq!((&id, &target), (&path, &path));
            let file = Changed {
                path,
                old_path,
                change,
            };
            Some((file, shared, more))
        }
        _ => None,
    });
    files.collect()
}

/// The folder's files in the chat, as `change path`, by name.
fn told(conv: &ConversationStore, below: &Path) -> Vec<String> {
    let short = |path: &str| {
        let rest = Path::new(path).strip_prefix(below);
        rest.map_or(path.to_owned(), |rest| {
            rest.to_string_lossy().replace('\\', "/")
        })
    };
    let files = folder_items_of(conv).into_iter().map(|(file, ..)| {
        let old = file.old_path.map(|old| format!("{} > ", short(&old)));
        let change = json!(file.change);
        format!(
            "{} {}{}",
            change.as_str().unwrap(),
            old.unwrap_or_default(),
            short(&file.path)
        )
    });
    let mut files: Vec<_> = files.collect();
    files.sort();
    files
}

/// What a reader of the whole chat is told.
fn answer(conv: &ConversationStore) -> Vec<Entry> {
    let window = conv.snapshot_window(ID, None, None, None).unwrap();
    let mut gather = Gather::new(None, None);
    gather.add(&window.items, &window.item_ids);
    gather.files(1_000).files
}

fn remove(fx: &Fixture, rel: &str) {
    std::fs::remove_file(fx.top.join(rel)).unwrap();
}

#[tokio::test]
async fn what_a_command_did_is_told_once_for_each_turn() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    turn_of(&store, || {
        fx.write("a.txt", "one\nTWO\nthree\n");
        fx.write("new/file.txt", "new\n");
        fx.write("debug.log", "ignored\n");
        remove(&fx, "b.txt");
        std::fs::rename(fx.top.join("d.txt"), fx.top.join("e.txt")).unwrap();
    })
    .await;
    let first = [
        "added new/file.txt",
        "deleted b.txt",
        "modified a.txt",
        "renamed d.txt > e.txt",
    ];
    assert_eq!(told(&conv, &fx.top), first);
    let all = folder_items_of(&conv);
    assert!(all
        .iter()
        .all(|(_, shared, more)| !shared && more.is_none()));
    assert_eq!(
        store.checkpoints().files_checked(ID, None),
        (Some(true), None)
    );

    // Nothing changed.
    turn_of(&store, || {}).await;
    assert_eq!(told(&conv, &fx.top), first);
    // The same file again is another turn's.
    turn_of(&store, || fx.write("a.txt", "again\n")).await;
    assert_eq!(told(&conv, &fx.top).len(), 5);
}

#[tokio::test]
async fn a_file_that_a_tool_named_in_the_turn_is_not_told_again() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    let a = fx.top.join("a.txt");
    let a = a.to_str().unwrap();
    turn_of(&store, || {
        fx.write("a.txt", "a tool's\n");
        calls(&conv, "Edit", a);
        fx.write("fresh.txt", "a tool's\n");
        calls(&conv, "Write", fx.top.join("fresh.txt").to_str().unwrap());
    })
    .await;
    assert_eq!(told(&conv, &fx.top), [""; 0]);

    // By a command in the next turn.
    tokio::time::sleep(Duration::from_millis(5)).await;
    turn_of(&store, || fx.write("a.txt", "a command's\n")).await;
    assert_eq!(told(&conv, &fx.top), ["modified a.txt"]);
}

#[tokio::test]
async fn a_call_that_failed_half_way_leaves_it_to_the_folder() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    turn_of(&store, || {
        fx.write("a.txt", "the first hunk\n");
        let changes = json!([
            {"path": "a.txt", "kind": {"type": "update"}, "diff": ""},
            {"path": "b.txt", "kind": {"type": "update"}, "diff": ""},
        ]);
        called(&conv, "apply_patch", json!({ "changes": changes }), true);
    })
    .await;
    assert_eq!(told(&conv, &fx.top), ["modified a.txt"]);
}

#[tokio::test]
async fn what_git_takes_for_a_rename_is_split_where_a_tool_named_a_half() {
    let long = "line\n".repeat(40);
    for (by_tool, left) in [
        ("new.txt", "deleted long.txt"),
        ("long.txt", "added new.txt"),
    ] {
        let fx = Fixture::new();
        fx.write("long.txt", &long);
        let (store, conv) = agent(&fx.top);
        turn_of(&store, || {
            remove(&fx, "long.txt");
            fx.write("new.txt", &long);
            let path = fx.top.join(by_tool);
            match by_tool {
                "new.txt" => calls(&conv, "Write", path.to_str().unwrap()),
                _ => removes(&conv, &path),
            }
        })
        .await;
        assert_eq!(told(&conv, &fx.top), [left], "{by_tool} by a tool");
    }
}

/// Claude writes a file under another name beside it first (2.1.358), and a
/// snapshot may be taken just then.
#[tokio::test]
async fn files_that_claude_writes_on_the_way_are_not_told() {
    const NEXT: &str = ".tmp.15532.14c8c687a041";
    let long = "line\n".repeat(40);
    let next = |name: &str| format!("{name}{NEXT}");

    // It was there as the turn began, and became the file.
    for (by_tool, left) in [(true, &[][..]), (false, &["added new.txt"])] {
        let fx = Fixture::new();
        fx.write(&next("new.txt"), &long);
        let (store, conv) = agent(&fx.top);
        turn_of(&store, || {
            std::fs::rename(fx.top.join(next("new.txt")), fx.top.join("new.txt")).unwrap();
            if by_tool {
                calls(&conv, "Write", fx.top.join("new.txt").to_str().unwrap());
            }
        })
        .await;
        assert_eq!(told(&conv, &fx.top), left, "{by_tool}");
    }

    let fx = Fixture::new();
    fx.write(&next("a.txt"), "another\n");
    fx.write("old.txt.tmp.15532.1767323430123", "an older version's\n");
    fx.write("mine.tmp.1", "no\n");
    let (store, conv) = agent(&fx.top);
    turn_of(&store, || {
        remove(&fx, &next("a.txt"));
        remove(&fx, "old.txt.tmp.15532.1767323430123");
        remove(&fx, "mine.tmp.1");
        fx.write(&next("b.txt"), "is being written\n");
    })
    .await;
    assert_eq!(told(&conv, &fx.top), ["deleted mine.tmp.1"]);

    // What it was to take the place of is gone.
    let fx = Fixture::new();
    fx.write("long.txt", &long);
    let (store, conv) = agent(&fx.top);
    turn_of(&store, || {
        remove(&fx, "long.txt");
        fx.write(&next("long.txt"), &long);
    })
    .await;
    assert_eq!(told(&conv, &fx.top), ["deleted long.txt"]);
}

#[tokio::test]
async fn a_command_after_a_tool_has_the_last_word_on_what_is_gone() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    turn_of(&store, || {
        for file in ["a.txt", "b.txt", "d.txt"] {
            calls(&conv, "Edit", fx.top.join(file).to_str().unwrap());
        }
        remove(&fx, "a.txt");
        fx.write("b.txt", "edited\n");
        // Deleted by a tool, and made again by a command.
        removes(&conv, &fx.top.join("d.txt"));
        fx.write("d.txt", "back\n");
    })
    .await;
    assert_eq!(told(&conv, &fx.top), ["deleted a.txt", "modified d.txt"]);
}

#[cfg(unix)]
#[tokio::test]
async fn files_have_the_names_that_the_session_has_for_them() {
    let odd = "ünï 日本/with space.txt";
    for (link_to, cwd) in [("repo", "link"), ("repo", "link/sub"), ("repo/sub", "link")] {
        let fx = Fixture::new();
        fx.write("sub/in.txt", "in\n");
        let link = fx.root.join("link");
        std::os::unix::fs::symlink(fx.root.join(link_to), &link).unwrap();
        let cwd = fx.root.join(cwd);
        let (store, conv) = agent(&cwd);
        let sub = match link_to {
            "repo" => link.join("sub"),
            _ => link.clone(),
        };
        // Above the folder there is no name through the link that leads into it.
        let top = match link_to {
            "repo" => link.clone(),
            _ => fx.top.clone(),
        };
        turn_of(&store, || {
            fx.write("sub/in.txt", "a tool's\n");
            calls(&conv, "Edit", sub.join("in.txt").to_str().unwrap());
            fx.write(&format!("sub/{odd}"), "odd\n");
            fx.write("a.txt", "above\n");
            fx.write("b.txt", "a tool's, by its real name\n");
            calls(&conv, "Edit", fx.top.join("b.txt").to_str().unwrap());
        })
        .await;
        let files = folder_items_of(&conv);
        let mut files: Vec<_> = files.into_iter().map(|(file, ..)| file.path).collect();
        files.sort();
        let mut expected = [top.join("a.txt"), sub.join(odd)];
        expected.sort();
        let expected = expected.map(|path| path.to_str().unwrap().to_owned());
        assert_eq!(files, expected, "{link_to} as {}", cwd.display());
    }
}

#[tokio::test]
async fn a_folder_others_worked_in_is_told_as_shared() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    store.register_managed("other", fx.top.to_str().unwrap(), Provider::Codex);
    mode(&store, "other", SessionMode::Responding);
    until_working(&store, "other").await;
    turn_of(&store, || fx.write("a.txt", "by whom?\n")).await;
    let files = folder_items_of(&conv);
    assert_eq!(files.len(), 1);
    assert!(files[0].1, "shared");
}

#[tokio::test]
async fn code_that_was_pulled_is_not_told() {
    let fx = Fixture::new();
    let (origin, mate) = (fx.root.join("origin.git"), fx.root.join("mate"));
    let (origin, mate_at) = (origin.to_str().unwrap(), mate.to_str().unwrap());
    git_in(&fx.root, &["clone", "-q", "--bare", "repo", origin]);
    fx.git(&["remote", "add", "origin", origin]);
    fx.git(&["fetch", "-q", "origin"]);
    fx.git(&["branch", "-q", "-u", "origin/main"]);
    git_in(&fx.root, &["clone", "-q", origin, mate_at]);
    let (store, conv) = agent(&fx.top);
    turn_of(&store, || {
        std::fs::write(mate.join("a.txt"), "upstream\n").unwrap();
        std::fs::write(mate.join("theirs.txt"), "upstream\n").unwrap();
        git_in(&mate, &["add", "-A"]);
        git_in(&mate, &["commit", "-q", "-m", "teammate"]);
        git_in(&mate, &["push", "-q", "origin", "main"]);
        fx.git(&["pull", "-q", "--ff-only"]);
        fx.write("mine.txt", "a command's\n");
    })
    .await;
    assert_eq!(told(&conv, &fx.top), ["added mine.txt"]);
}

#[tokio::test]
async fn many_files_are_a_hundred_items_and_a_number() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    turn_of(&store, || {
        for n in 0..130 {
            fx.write(&format!("many/{n:03}.txt"), &format!("{n}\n"));
        }
    })
    .await;
    let files = folder_items_of(&conv);
    assert_eq!(files.len(), 100);
    let more: Vec<_> = files.iter().filter_map(|(_, _, more)| *more).collect();
    assert_eq!((more, files[99].2), (vec![30], Some(30)));
}

/// The next message waits for the prompt: its turn is under way when the files
/// of the one before it are known.
#[tokio::test]
async fn files_told_in_the_next_turn_are_of_the_one_before_it() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    let (tx, _rx) = mpsc::unbounded_channel();
    store.register_managed_prompt(ID, tx);
    mode(&store, ID, SessionMode::Responding);
    until_working(&store, ID).await;
    fx.write("first.txt", "first\n");
    fx.write("a.txt", "first\n");
    conv.push(ID, vec![says("Done.")]);
    mode(&store, ID, SessionMode::Input);
    tokio::time::sleep(Duration::from_millis(20)).await;
    store.submit_message(ID, "queued".into());
    conv.push(ID, vec![user("queued")]);
    mode(&store, ID, SessionMode::Responding);
    conv.push(ID, vec![says("I ")]);
    for _ in 0..200 {
        conv.push(ID, vec![says("am ")]);
        let slot = store.checkpoints().slot(ID);
        tokio::time::sleep(Duration::from_millis(10)).await;
        let state = slot.state.lock().unwrap();
        if state.active.as_ref().is_some_and(|turn| turn.turn == 2) && state.telling == 0 {
            break;
        }
    }
    assert_eq!(told(&conv, &fx.top), [""; 0], "a message is being written");
    assert!(conv.has_files_waiting(ID));
    conv.push(ID, vec![says("here.")]);
    fx.write("second.txt", "second\n");
    fx.write("a.txt", "second\n");
    calls(&conv, "Edit", fx.top.join("a.txt").to_str().unwrap());
    mode(&store, ID, SessionMode::Input);
    while store.checkpoints().slot(ID).phase() == Phase::Active {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until_told(&store).await;
    conv.message_over(ID);
    assert!(!conv.has_files_waiting(ID));

    let window = conv.snapshot_window(ID, None, None, None).unwrap();
    let written = window.items.iter().filter_map(|item| match item {
        ConversationItem::AssistantText { text, .. } if text != "Done." => Some(text.as_str()),
        _ => None,
    });
    let written: Vec<_> = written.collect();
    assert_eq!(written.len(), 1, "{written:?}");
    assert!(written[0].starts_with("I am ") && written[0].ends_with("am here."));
    let asked = |text: &str| {
        let at = window.items.iter().position(
            |item| matches!(item, ConversationItem::UserMessage { text: said, .. } if said == text),
        );
        window.item_ids[at.unwrap()]
    };
    let mut files: Vec<_> = answer(&conv)
        .into_iter()
        .map(|file| {
            let name = Path::new(&file.file.path).file_name().unwrap();
            (name.to_string_lossy().into_owned(), file.turn.unwrap())
        })
        .collect();
    files.sort();
    let (first, second) = (asked("go on"), asked("queued"));
    let of = |name: &str, turn| (name.to_owned(), turn);
    let expected = [
        of("a.txt", second),
        of("first.txt", first),
        of("second.txt", second),
    ];
    assert_eq!(files, expected);
    assert_eq!(
        told(&conv, &fx.top),
        ["added first.txt", "added second.txt", "modified a.txt"]
    );
}

/// The next turn's start capture, which has to come before its agent's first
/// write, does not wait until the chat was told of this one.
#[tokio::test]
async fn turns_are_told_in_order_and_hold_nothing_up() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    let slot = store.checkpoints().slot(ID);
    let repo = Repo::discover(&fx.top, Instant::now() + READ_BUDGET)
        .await
        .unwrap();
    let ended = |file: &str| {
        let before = fx.git(&["write-tree"]);
        fx.write(file, "x\n");
        fx.git(&["add", "-A"]);
        Ended {
            turn: ActiveTurn {
                turn: 1,
                cwd: fx.top.to_str().unwrap().into(),
                repo: repo.clone(),
                start_ref: String::new(),
                start_tree: String::new(),
                start_untracked: Untracked::default(),
                start_head: None,
                started_at: now_ms(),
                ended_at: Some(now_ms()),
                conv_seq: None,
            },
            before,
            after: fx.git(&["write-tree"]),
            taken_at: now_ms() + 1,
            shared: false,
        }
    };
    let (one, two) = (ended("one.txt"), ended("two.txt"));
    slot.state.lock().unwrap().telling = 2;
    let gate = tokio::sync::oneshot::channel::<()>();
    let held = tokio::spawn(async move { drop(gate.1.await) });
    let first = Checkpoints::tell_soon(&conv, ID, &slot, one, Some(held));
    let second = Checkpoints::tell_soon(&conv, ID, &slot, two, Some(first));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (checked, why) = store.checkpoints().files_checked(ID, None);
    assert_eq!(checked, Some(false), "{why:?}");
    assert_eq!(told(&conv, &fx.top), [""; 0]);
    // A turn can start and end meanwhile: nothing it needs is held.
    drop(slot.lock.try_lock().unwrap());
    gate.0.send(()).unwrap();
    second.await.unwrap();
    let files = folder_items_of(&conv).into_iter();
    let files: Vec<_> = files
        .map(|(file, ..)| Path::new(&file.path).file_name().unwrap().to_owned())
        .collect();
    assert_eq!(files, ["one.txt", "two.txt"]);

    // One that cannot be compared is said, and the next is told all the same.
    let (mut lost, next) = (ended("three.txt"), ended("four.txt"));
    let at = lost.turn.ended_at;
    lost.before = "0".repeat(40);
    slot.state.lock().unwrap().telling = 2;
    let first = Checkpoints::tell_soon(&conv, ID, &slot, lost, None);
    let second = Checkpoints::tell_soon(&conv, ID, &slot, next, Some(first));
    second.await.unwrap();
    assert_eq!(folder_items_of(&conv).len(), 3);
    let (checked, why) = store.checkpoints().files_checked(ID, at);
    assert!(checked == Some(false) && why.is_some(), "{why:?}");
}

#[tokio::test]
async fn a_session_without_a_chat_gets_none() {
    let fx = Fixture::new();
    let (store, conv) = session(&fx.top, ID);
    turn_of(&store, || fx.write("a.txt", "1\n")).await;
    assert!(conv.position(ID).is_none());
    let why = || store.checkpoints().files_checked(ID, None);
    assert_eq!(why(), (Some(false), Some("the session has no chat".into())));
    // The turn itself is recorded.
    let list = store.checkpoints().list(&store, None, ID).await.unwrap();
    assert_eq!(complete_turns(&list).len(), 1);

    conv.push(ID, vec![user("go on")]);
    mode(&store, ID, SessionMode::Responding);
    until_working(&store, ID).await;
    fx.write("a.txt", "2\n");
    mode(&store, ID, SessionMode::Input);
    conv.forget(ID);
    tokio::time::sleep(Duration::from_millis(20)).await;
    until_told(&store).await;
    assert!(conv.position(ID).is_none(), "its chat is gone");

    // And a deleted session, whose worker ends.
    conv.push(ID, vec![user("go on")]);
    mode(&store, ID, SessionMode::Responding);
    until_working(&store, ID).await;
    fx.write("a.txt", "3\n");
    mode(&store, ID, SessionMode::Stopped);
    store.checkpoints().close(ID);
    conv.forget(ID);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(conv.position(ID).is_none());
    assert_eq!(store.checkpoints().files_checked(ID, None).0, None);
}

#[tokio::test]
async fn what_was_told_is_saved_and_read_back_once() {
    let fx = Fixture::new();
    let chats = crate::testtmp::db_path("turn-files-chats");
    let engine = || {
        let conv = ConversationStore::new();
        let db = crate::store::Db::open(chats.with_extension("state")).unwrap();
        conv.save_chats_in(&chats, &db);
        let store = SessionStore::new();
        store.checkpoints().set_timing(fast());
        spawn(store.clone(), conv.clone());
        let cwd = fx.top.to_str().unwrap();
        store.register_managed(ID, cwd, Provider::Codex);
        conv.open_chat(ID, "codex", Some(cwd), conv.load_chat(ID));
        (store, conv)
    };
    let (store, conv) = engine();
    conv.push(ID, vec![user("go on")]);
    turn_of(&store, || fx.write("a.txt", "1\n")).await;
    assert_eq!(told(&conv, &fx.top), ["modified a.txt"]);
    conv.close_chats(false, Duration::from_secs(20));
    drop((store, conv));

    let (store, conv) = engine();
    assert_eq!(told(&conv, &fx.top), ["modified a.txt"]);
    let begun = Some(now_ms() - 60_000);
    assert_eq!(store.checkpoints().files_checked(ID, begun).0, None);
    turn_of(&store, || fx.write("b.txt", "2\n")).await;
    assert_eq!(told(&conv, &fx.top), ["modified a.txt", "modified b.txt"]);
    // Of the turns of the engine before, nobody can say.
    assert_eq!(store.checkpoints().files_checked(ID, begun).0, None);
    let now = Some(now_ms());
    assert_eq!(store.checkpoints().files_checked(ID, now).0, Some(true));
}

/// Its chat is only in the store by then.
#[tokio::test]
async fn the_last_turn_of_a_session_that_is_closed_is_told_too() {
    let fx = Fixture::new();
    let chats = crate::testtmp::db_path("turn-files-closed");
    let (store, conv) = session(&fx.top, ID);
    let db = crate::store::Db::open(chats.with_extension("state")).unwrap();
    conv.save_chats_in(&chats, &db);
    let cwd = fx.top.to_str();
    conv.open_chat(ID, "codex", cwd, conv.load_chat(ID));
    conv.push(ID, vec![user("go on")]);
    mode(&store, ID, SessionMode::Responding);
    until_working(&store, ID).await;
    fx.write("a.txt", "a tool's\n");
    calls(&conv, "Edit", fx.top.join("a.txt").to_str().unwrap());
    fx.write("b.txt", "a command's\n");
    mode(&store, ID, SessionMode::Input);
    conv.forget(ID);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while conv.position(ID).is_some() {
        assert!(std::time::Instant::now() < deadline, "still in memory");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    while store.checkpoints().slot(ID).phase() == Phase::Active {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until_told(&store).await;
    assert_eq!(told(&conv, &fx.top), ["modified b.txt"]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_a_tool_wrote_through_a_link_is_not_told_again() {
    let fx = Fixture::new();
    std::os::unix::fs::symlink("a.txt", fx.top.join("link.txt")).unwrap();
    let (store, conv) = agent(&fx.top);
    turn_of(&store, || {
        fx.write("a.txt", "a tool's\n");
        calls(&conv, "Edit", fx.top.join("link.txt").to_str().unwrap());
    })
    .await;
    assert_eq!(told(&conv, &fx.top), [""; 0]);
}

#[tokio::test]
async fn whether_commands_were_looked_at_is_said_with_the_reason() {
    let fx = Fixture::new();
    let (store, conv) = agent(&fx.top);
    let checkpoints = store.checkpoints();
    let said = |from: Option<i64>| {
        let (checked, why) = checkpoints.files_checked(ID, from);
        (checked, why.unwrap_or_default())
    };
    assert_eq!(checkpoints.files_checked("nobody", None).0, None);
    let begun = now_ms();
    mode(&store, ID, SessionMode::Responding);
    until_working(&store, ID).await;
    assert_eq!(said(None), (Some(false), "the turn is not over".into()));
    mode(&store, ID, SessionMode::Input);
    while checkpoints.slot(ID).phase() == Phase::Active {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until_told(&store).await;
    assert_eq!(said(Some(begun)), (Some(true), String::new()));

    // A turn that could not be captured, and one that could after it.
    let merge = fx.top.join(".git/MERGE_HEAD");
    std::fs::write(&merge, "0000000000000000000000000000000000000000\n").unwrap();
    mode(&store, ID, SessionMode::Responding);
    until_list(&store, ID, |l| !l["skipped"].as_array().unwrap().is_empty()).await;
    let inside = now_ms() + 1;
    assert!(said(Some(inside)).1.contains("merge"), "{:?}", said(None));
    tokio::time::sleep(Duration::from_millis(20)).await;
    mode(&store, ID, SessionMode::Input);
    until_list(&store, ID, |l| l["working"] == false).await;
    until_told(&store).await;
    std::fs::remove_file(&merge).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let after = now_ms();
    turn_of(&store, || fx.write("a.txt", "1\n")).await;
    assert_eq!(said(Some(begun)).0, Some(false), "one of them was not");
    assert!(said(Some(inside)).1.contains("merge"), "from its middle on");
    assert_eq!(said(Some(after)), (Some(true), String::new()));

    // The comparison failed.
    let slot = checkpoints.slot(ID);
    slot.files_unknown(Some(now_ms()), "the time ran out".into());
    assert_eq!(said(Some(after)).1, "the time ran out");

    checkpoints.set_settings_source(Arc::new(|| CheckpointSettings {
        enabled: false,
        ..CheckpointSettings::default()
    }));
    assert_eq!(said(None), (Some(false), OFF.into()));
    drop(conv);
}

#[test]
fn the_latest_turn_that_is_not_known_counts() {
    let slot = Slot::default();
    slot.files_unknown(Some(20), "later".into());
    slot.files_unknown(Some(10), "earlier".into());
    let state = slot.state.lock().unwrap();
    assert_eq!(state.files_unknown, Some((20, "later".into())));
}
