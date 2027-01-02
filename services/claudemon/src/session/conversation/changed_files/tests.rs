//! `testdata/file-edits.json` holds calls that the real programs made, cut down
//! to what is read of them: `call` and `answer` as they came live, `rows` as
//! Codex 0.142 saved them, or as the chat has them where no more was kept. Only
//! those of Antigravity are our own: nobody could record one.

use serde_json::json;

use super::*;
use crate::providers::{self, AgentUpdate};
use crate::session::conversation::codex_file::codex_row_items;
use FileChange as F;

const DONE: (&str, bool) = ("Success", false);

fn file(path: &str, change: F) -> Changed {
    Changed::new(path, change)
}

fn renamed(from: &str, to: &str) -> Changed {
    Changed {
        old_path: Some(from.into()),
        ..file(to, F::Renamed)
    }
}

fn call(id: &str, name: &str, input: Value) -> ConversationItem {
    ConversationItem::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        timestamp: None,
    }
}

fn answer(id: &str, content: &str, is_error: bool) -> ConversationItem {
    ConversationItem::ToolResult {
        tool_use_id: id.into(),
        content: content.into(),
        is_error,
        timestamp: None,
    }
}

fn edit(id: &str, path: &str) -> ConversationItem {
    call(id, "Edit", json!({ "file_path": path, "old_string": "a" }))
}

fn user(at: Option<&str>) -> ConversationItem {
    ConversationItem::UserMessage {
        text: "go on".into(),
        uuid: None,
        receipt_uuid: None,
        message_id: None,
        timestamp: at.map(str::to_owned),
    }
}

/// What a recorded case is in the chat.
fn items(case: &Value) -> Vec<ConversationItem> {
    let (call_, answer_) = (&case["call"], &case["answer"]);
    let updates: Vec<AgentUpdate> = match case["provider"].as_str().unwrap() {
        "claude" => {
            let mut totals = Default::default();
            [("assistant", call_), ("user", answer_)]
                .iter()
                .flat_map(|(kind, block)| {
                    let event = json!({"type": kind, "message": {"content": [block]}});
                    providers::claude_stream::translate(&event, &mut totals)
                })
                .collect()
        }
        "codex" if case["rows"].is_array() => {
            let rows = case["rows"].as_array().unwrap().iter();
            return rows
                .map(|row| json!({"type": "response_item", "payload": row}).to_string())
                .flat_map(|row| codex_row_items(&row))
                .collect();
        }
        "codex" => [
            ("item/started", &json!("inProgress")),
            ("item/completed", answer_),
        ]
        .iter()
        .flat_map(|(method, status)| {
            let item = json!({"type": "fileChange", "id": "c", "changes": call_, "status": status});
            providers::codex::translate(method, &json!({ "item": item }))
        })
        .collect(),
        "copilot" => [
            ("tool.execution_start", call_),
            ("tool.execution_complete", answer_),
        ]
        .iter()
        .flat_map(|(kind, data)| {
            providers::copilot::translate(&json!({"type": kind, "data": data}))
        })
        .collect(),
        "pi" => [
            ("tool_execution_start", call_),
            ("tool_execution_end", answer_),
        ]
        .iter()
        .flat_map(|(kind, event)| {
            let mut event = (*event).clone();
            event["type"] = json!(kind);
            providers::pi::translate(&event)
        })
        .collect(),
        _ => {
            let result = case["result"].as_str().unwrap();
            return vec![
                call("c", case["name"].as_str().unwrap(), case["input"].clone()),
                answer("c", result, case["is_error"] == true),
            ];
        }
    };
    let items = updates.iter().filter_map(providers::conversation_item);
    items.collect()
}

#[test]
fn every_provider_says_which_files_a_call_changed() {
    let cases = include_str!("../testdata/file-edits.json");
    let cases: Vec<Value> = serde_json::from_str(cases).unwrap();
    for case in &cases {
        let name = format!("{} {}", case["provider"], case["case"]);
        let items = items(case);
        let [call @ ConversationItem::ToolUse { .. }, result] = &items[..] else {
            panic!("{name}: {items:?}");
        };
        let files = of_call(call, result, Some("/w"));
        let mut wanted = case["files"].clone();
        for file in wanted.as_array_mut().unwrap() {
            let path = absolute(file["path"].as_str().unwrap(), None);
            file["path"] = json!(path);
        }
        assert_eq!(serde_json::to_value(&files).unwrap(), wanted, "{name}");
        // As an old chat gives them, and as a new one does.
        let gathered = gather(&items, None, Some("/w"));
        assert_eq!(changes(&gathered), files, "{name}");
        let mut with_files = items.clone();
        with_files.extend(of_result(Some("/w"), call, result));
        let again = gather(&with_files, None, Some("/w"));
        assert_eq!(changes(&again), files, "{name}");
    }
}

#[test]
fn a_patch_counts_only_if_it_was_applied() {
    let patch = "*** Begin Patch\n*** Add File: a\n+Success\n*** End Patch";
    let of = |result: &str| {
        let input = json!({ "diff": patch, "path": "a" });
        changed_files("apply_patch", &input, (result, false), None).len()
    };
    assert_eq!(of("Success. Updated the following files:\nA a"), 1);
    for failed in [
        "",
        "aborted by user after 0.1s",
        // It goes on with what it looked for in the file.
        "apply_patch verification failed: Failed to find expected lines in a:\nSuccess\nAdded b",
        "patch rejected by user",
    ] {
        assert_eq!(of(failed), 0, "{failed}");
    }
}

#[test]
fn a_shell_command_is_read_only_if_it_is_a_patch() {
    let patch = "*** Begin Patch\n*** Update File: a\n*** Move to: b\n*** End Patch";
    let of = |command: Value| {
        let input = json!({ "command": command });
        changed_files("shell", &input, DONE, Some("/w"))
    };
    let moved = [renamed("/w/a", "/w/b")];
    assert_eq!(
        of(json!(format!("apply_patch <<'EOF'\n{patch}\nEOF"))),
        moved
    );
    assert_eq!(of(json!(format!("applypatch << EOF\n{patch}\nEOF"))), moved);
    assert_eq!(of(json!(format!("apply_patch '{patch}'"))), moved);
    let parts = json!(["bash", "-lc", format!("apply_patch <<E\n{patch}\nE")]);
    assert_eq!(of(parts), moved);
    for folder in ["sub", "'sub'", "/w/sub", "./x/../sub"] {
        let files = of(json!(format!("cd {folder} && apply_patch <<E\n{patch}\nE")));
        assert_eq!(files, [renamed("/w/sub/a", "/w/sub/b")], "{folder}");
    }
    assert!(of(json!(format!("cat > apply_patch.md <<E\n{patch}\nE"))).is_empty());
    assert!(of(json!("echo Success")).is_empty());
    assert!(of(json!(null)).is_empty());
}

#[test]
fn a_patch_cut_short_still_names_its_files() {
    let input = json!({
        "diff": "*** Begin Patch\n*** Add File: a\n+1\n[9 characters are left out here]\n+2",
        "path": "a",
        "paths": ["a", "sub/b", "c"],
    });
    let files = changed_files("apply_patch", &input, DONE, Some("/w"));
    let unknown = |path| file(path, F::Unknown);
    assert_eq!(
        files,
        [file("/w/a", F::Added), unknown("/w/sub/b"), unknown("/w/c")]
    );
    // Long ago only the path was sent.
    let files = changed_files("apply_patch", &json!({"path": "a"}), DONE, None);
    assert_eq!(files, [unknown("a")]);
}

#[test]
fn other_tools_and_odd_inputs_name_nothing() {
    for (name, input) in [
        ("Read", json!({"file_path": "a"})),
        (
            "str_replace_editor",
            json!({"command": "view", "path": "a"}),
        ),
        ("str_replace_editor", json!({"path": "a"})),
        // Of somebody's own tool server.
        (
            "propose",
            json!({"changes": [{"path": "a", "kind": "add"}]}),
        ),
        ("write_note", json!({"path": "a"})),
        ("Edit", json!({"file_path": "  "})),
        ("Edit", json!({"file_path": 1})),
        ("Edit", json!("a")),
        ("Edit", json!(null)),
        ("apply_patch", json!(null)),
        ("apply_patch", json!({"changes": [], "path": null})),
        (
            "apply_patch",
            json!({"changes": [{"kind": "add"}, 1, null]}),
        ),
        ("apply_patch", json!("*** Move to: b\n*** Add File: \n")),
    ] {
        let files = changed_files(name, &input, DONE, Some("/w"));
        assert!(files.is_empty(), "{name} {input}: {files:?}");
    }
    // A kind by its name alone, as Codex once wrote it, or a new one.
    let changes = json!({"changes": [{"path": "a", "kind": "add"}, {"path": "b", "kind": "x"}]});
    let files = changed_files("apply_patch", &changes, DONE, None);
    assert_eq!(files, [file("a", F::Added), file("b", F::Unknown)]);
}

#[test]
fn paths_are_whole_and_written_in_one_way() {
    for (path, cwd, wanted) in [
        ("a.rs", Some("/w"), "/w/a.rs"),
        ("./x/../a.rs", Some("/w/"), "/w/a.rs"),
        ("../../../a.rs", Some("/w"), "/a.rs"),
        ("/v//x/./a.rs", Some("/w"), "/v/x/a.rs"),
        ("a\\b", Some("/w"), "/w/a\\b"),
        ("file:///v/a.rs", Some("/w"), "/v/a.rs"),
        ("file:///C:/v/a.rs", None, "C:\\v\\a.rs"),
        // Without a folder there is no more to say.
        ("x/../a.rs", None, "x/../a.rs"),
        ("a.rs", Some(""), "a.rs"),
        ("sub/a.rs", Some("C:\\w"), "C:\\w\\sub\\a.rs"),
        ("..\\..\\a.rs", Some("C:\\w"), "C:\\a.rs"),
        ("d:/v/a.rs", Some("C:\\w"), "d:\\v\\a.rs"),
        ("C:\\v\\a.rs", Some("/w"), "C:\\v\\a.rs"),
        (
            "..\\..\\a.rs",
            Some("\\\\pc\\share\\w"),
            "\\\\pc\\share\\a.rs",
        ),
        ("\\\\pc\\share\\a.rs", Some("C:\\w"), "\\\\pc\\share\\a.rs"),
    ] {
        let whole = absolute(path, cwd);
        assert_eq!(whole, wanted, "{path} in {cwd:?}");
        assert_eq!(absolute(&whole, cwd), whole, "{path} again");
    }
    let home = absolute("~/a.rs", Some("/w"));
    assert!(is_absolute(&home) && !home.contains('~'), "{home}");
}

fn folded(files: impl IntoIterator<Item = Changed>) -> Vec<Changed> {
    let mut all = Files::default();
    files.into_iter().for_each(|file| all.add(file, ()));
    all.into_entries().map(|(file, ())| file).collect()
}

#[test]
fn many_changes_of_a_file_are_one() {
    use F::{Added, Deleted, Modified, Unknown};
    for (first, then, is) in [
        (Added, Modified, Added),
        (Added, Unknown, Added),
        (Added, Deleted, Deleted),
        (Modified, Added, Modified),
        (Modified, Unknown, Modified),
        (Unknown, Modified, Modified),
        (Unknown, Added, Unknown),
        (Deleted, Added, Modified),
        (Deleted, Unknown, Modified),
    ] {
        let files = folded([file("a", first), file("b", Added), file("a", then)]);
        let wanted = [file("b", Added), file("a", is)];
        assert_eq!(files, wanted, "{first:?} {then:?}");
    }
    let (ab, bc, ba) = (renamed("a", "b"), renamed("b", "c"), renamed("b", "a"));
    let gone = Changed {
        old_path: Some("a".into()),
        ..file("b", Deleted)
    };
    for (steps, wanted) in [
        (vec![ab.clone(), bc.clone()], vec![renamed("a", "c")]),
        (vec![ab.clone(), ba], vec![file("a", Modified)]),
        (vec![ab.clone(), file("b", Modified)], vec![ab.clone()]),
        (vec![ab.clone(), file("b", Deleted)], vec![gone]),
        (vec![file("a", Modified), ab.clone()], vec![ab.clone()]),
        (vec![file("a", Added), ab.clone()], vec![file("b", Added)]),
        // Over one that was there.
        (
            vec![file("b", Deleted), file("a", Added), ab.clone()],
            vec![file("b", Modified)],
        ),
        (
            vec![ab.clone(), file("a", Added)],
            vec![ab.clone(), file("a", Added)],
        ),
    ] {
        assert_eq!(folded(steps.clone()), wanted, "{steps:?}");
    }
}

/// Whatever is done to a few files: each is told once, the last one last, and
/// as gone only if it is.
#[test]
fn what_is_told_agrees_with_what_is_there() {
    let mut seed = 7_u32;
    let mut random = |below: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) as usize % below
    };
    for _ in 0..2_000 {
        let names = ["a", "b", "c", "d"];
        let mut there: HashSet<&str> = HashSet::from(["a", "b"]);
        let mut steps = Vec::new();
        for _ in 0..random(9) {
            let (name, to) = (names[random(4)], names[random(4)]);
            let step = match (there.contains(name), random(4)) {
                (false, _) => file(name, [F::Added, F::Unknown][random(2)]),
                (true, 0) => file(name, F::Deleted),
                (true, 1) if name != to => renamed(name, to),
                (true, _) => file(name, [F::Modified, F::Unknown, F::Added][random(3)]),
            };
            if step.change == F::Renamed {
                there.remove(name);
            }
            match step.change {
                F::Deleted => there.remove(name),
                _ => there.insert(if step.change == F::Renamed { to } else { name }),
            };
            steps.push(step);
        }
        let files = folded(steps.clone());
        let paths: HashSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths.len(), files.len(), "{steps:?}");
        for file in &files {
            let is_there = there.contains(file.path.as_str());
            assert_eq!(is_there, file.change != F::Deleted, "{steps:?} {files:?}");
            assert_ne!(file.old_path.as_ref(), Some(&file.path), "{steps:?}");
        }
        let last = |files: &[Changed]| files.last().map(|file| file.path.clone());
        assert_eq!(last(&files), last(&steps));
    }
}

#[test]
fn a_call_of_very_many_files_says_how_many_more_there_were() {
    let changes: Vec<Value> = (0..MOST + 7)
        .map(|n| json!({"path": format!("f{n}"), "kind": "add"}))
        .collect();
    let call = call("c", "apply_patch", json!({ "changes": changes }));
    let result = answer("c", "Success", false);
    let files = of_result(Some("/w"), &call, &result);
    assert_eq!(files.len(), MOST);
    let more = |item: &ConversationItem| match item {
        ConversationItem::File { more, .. } => *more,
        _ => panic!("no file"),
    };
    assert!(files[..MOST - 1].iter().all(|file| more(file).is_none()));
    assert_eq!(more(&files[MOST - 1]), Some(7));
    let exact = capped(vec![file("a", F::Added); MOST], |file| {
        folder_items(vec![file], false, None).remove(0)
    });
    assert!(exact.iter().all(|file| more(file).is_none()));

    let mut chat = vec![call, result];
    let old = gather(&chat, None, Some("/w"));
    assert_eq!((old.files.len(), old.more), (MOST + 7, 0));
    chat.extend(files);
    let new = gather(&chat, None, Some("/w"));
    assert_eq!((new.files.len(), new.more), (MOST, 7));
}

fn changes(files: &ChangedFiles) -> Vec<Changed> {
    files.files.iter().map(|entry| entry.file.clone()).collect()
}

/// What `items` say, the first of which has the id 1, whatever the pages are
/// that they are read in.
fn gather(items: &[ConversationItem], since: Option<u64>, cwd: Option<&str>) -> ChangedFiles {
    gather_most(items, since, cwd, usize::MAX)
}

fn gather_most(
    items: &[ConversationItem],
    since: Option<u64>,
    cwd: Option<&str>,
    most: usize,
) -> ChangedFiles {
    let ids: Vec<u64> = (1..=items.len() as u64).collect();
    let in_pages = |size: usize| {
        let mut gather = Gather::new(cwd.map(str::to_owned), since);
        for (items, ids) in items.rchunks(size).zip(ids.rchunks(size)) {
            gather.add(items, ids);
        }
        gather.files(most)
    };
    let whole = in_pages(usize::MAX);
    for size in 1..items.len().min(6) {
        assert_eq!(in_pages(size), whole, "in pages of {size}");
    }
    whole
}

fn with_files(items: &[ConversationItem]) -> Vec<ConversationItem> {
    let mut all: Vec<ConversationItem> = Vec::new();
    for item in items {
        all.push(item.clone());
        if let ConversationItem::ToolResult { tool_use_id, .. } = item {
            let is_call = |at: &&ConversationItem| matches!(at, ConversationItem::ToolUse { id, .. } if id == tool_use_id);
            let call = all.iter().rev().find(is_call).unwrap().clone();
            all.extend(of_result(None, &call, item));
        }
    }
    all
}

#[test]
fn an_old_chat_and_a_new_one_say_the_same() {
    let chat = [
        user(None),
        edit("1", "/w/a"),
        // Its id comes again in another turn.
        answer("1", "ok", false),
        edit("2", "/w/b"),
        edit("3", "/w/c"),
        answer("3", "ok", false),
        answer("2", "no", true),
        user(None),
        edit("1", "/w/d"),
        answer("1", "ok", false),
        // One that still runs.
        edit("1", "/w/e"),
    ];
    let wanted = ["/w/a", "/w/c", "/w/d"].map(|path| file(path, F::Modified));
    let old = gather(&chat, None, None);
    let new = gather(&with_files(&chat), None, None);
    for (files, turns) in [(&old, [1, 1, 8]), (&new, [1, 1, 10])] {
        assert_eq!(changes(files), wanted);
        let said: Vec<_> = files.files.iter().map(|entry| entry.turn).collect();
        assert_eq!(said, turns.map(Some));
        let calls = files.files.iter().map(|entry| entry.tool_use_id.as_deref());
        assert_eq!(calls.collect::<Vec<_>>(), ["1", "3", "1"].map(Some));
    }
}

#[test]
fn a_result_counts_from_where_it_is() {
    let chat = [
        user(None),
        edit("1", "/w/a"),
        edit("2", "/w/b"),
        answer("2", "ok", false),
        answer("1", "ok", false),
    ];
    // Its call came before, and the other result.
    let files = gather(&chat, Some(4), None);
    assert_eq!(changes(&files), [file("/w/a", F::Modified)]);
    assert_eq!((files.files[0].item, files.files[0].turn), (5, Some(1)));
    assert!(gather(&chat, Some(5), None).files.is_empty());
    // By the order in which they were done.
    let all = gather(&chat, None, None);
    let wanted = ["/w/b", "/w/a"].map(|path| file(path, F::Modified));
    assert_eq!(changes(&all), wanted);

    // A new chat, read from between the result and its file.
    let new = with_files(&chat);
    let files = gather(&new, Some(6), None);
    assert_eq!(changes(&files), [file("/w/a", F::Modified)]);
    assert_eq!(files.files[0].item, 7);

    // Not done until the call and the message before it were seen.
    let mut gather = Gather::new(None, Some(4));
    gather.add(&chat[2..], &[3, 4, 5]);
    assert!(!gather.is_done());
    gather.add(&chat[1..2], &[2]);
    assert!(!gather.is_done());
    gather.add(&chat[..1], &[1]);
    assert!(gather.is_done());
}

#[test]
fn a_call_that_was_answered_twice_is_counted_once() {
    let mut chat = with_files(&[edit("1", "/w/a"), answer("1", "ok", false)]);
    chat.push(answer("1", "ok", false));
    let files = gather(&chat, None, None);
    assert_eq!(files.files.len(), 1);
    assert_eq!(files.files[0].item, 3);
}

fn of_folder(path: &str, change: F, shared: bool, at: &str) -> ConversationItem {
    folder_items(vec![file(path, change)], shared, Some(at.into())).remove(0)
}

#[test]
fn the_folder_is_of_the_turn_it_was_looked_at_for() {
    let chat = [
        user(Some("2027-01-02T10:00:00Z")),
        edit("1", "/w/a"),
        answer("1", "ok", false),
        user(Some("2027-01-02T10:05:00Z")),
        // Late: the next turn has begun.
        of_folder("/w/b", F::Added, true, "2027-01-02T10:04:00+00:00"),
        of_folder("/w/c", F::Added, false, "2027-01-02T10:06:00Z"),
    ];
    let files = gather(&chat, None, None).files;
    let said: Vec<_> = files
        .iter()
        .map(|entry| {
            (
                entry.file.path.as_str(),
                entry.via,
                entry.shared,
                entry.turn,
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            ("/w/a", Via::Tool, false, Some(1)),
            ("/w/b", Via::Folder, true, Some(1)),
            ("/w/c", Via::Folder, false, Some(4)),
        ]
    );
}

#[test]
fn a_tool_says_more_than_the_folder() {
    let at = "2027-01-02T10:00:00Z";
    let named = [edit("1", "/w/a"), answer("1", "ok", false)];
    let only = |more: &[ConversationItem]| {
        let files = gather(&[&named, more].concat(), None, None).files;
        assert_eq!(files.len(), 1);
        let entry = &files[0];
        let of = entry.tool_use_id.clone();
        (entry.file.change, entry.via, entry.shared, entry.item, of)
    };
    let one = || Some("1".to_owned());
    let changed = of_folder("/w/a", F::Modified, true, at);
    let is = (F::Modified, Via::Tool, false, 3, one());
    assert_eq!(only(std::slice::from_ref(&changed)), is);
    let gone = of_folder("/w/a", F::Deleted, true, at);
    let is = (F::Deleted, Via::Folder, true, 3, None);
    assert_eq!(only(std::slice::from_ref(&gone)), is);
    // A command brought it back.
    let back = of_folder("/w/a", F::Added, false, at);
    let is = (F::Modified, Via::Folder, false, 4, None);
    assert_eq!(only(&[gone, back]), is);
    // The tool after the folder.
    let is = (F::Modified, Via::Tool, false, 5, one());
    assert_eq!(only(&[changed, named[0].clone(), named[1].clone()]), is);
    // In another turn it was not the tool, and may have been somebody else.
    let files = [
        vec![user(None)],
        named.to_vec(),
        vec![user(None), of_folder("/w/a", F::Modified, true, at)],
    ];
    let files = gather(&files.concat(), None, None).files;
    let entry = &files[0];
    assert_eq!(
        (files.len(), entry.via, entry.shared),
        (1, Via::Folder, true)
    );
    assert_eq!((entry.turn, entry.tool_use_id.clone()), (Some(4), None));
    assert!(entry.edited);
}

#[test]
fn a_file_a_tool_edited_stays_edited_under_another_name() {
    let moved = folder_items(vec![renamed("/w/a", "/w/b")], false, None);
    let chat = [vec![edit("1", "/w/a"), answer("1", "ok", false)], moved].concat();
    let files = gather(&chat, None, None).files;
    assert_eq!((files.len(), files[0].file.path.as_str()), (1, "/w/b"));
    assert!(files[0].edited);
}

#[test]
fn a_late_folder_item_does_not_undo_what_the_next_turn_did() {
    let chat = [
        user(Some("2027-01-02T10:00:00Z")),
        user(Some("2027-01-02T10:05:00Z")),
        edit("1", "/w/a"),
        answer("1", "ok", false),
        of_folder("/w/a", F::Deleted, true, "2027-01-02T10:04:00Z"),
    ];
    let files = gather(&chat, None, None).files;
    let entry = &files[0];
    assert_eq!((files.len(), entry.file.change), (1, F::Modified));
    assert_eq!((entry.via, entry.turn), (Via::Tool, Some(2)));
}

#[test]
fn a_tool_of_a_code_host_changes_no_file_here() {
    for (name, input) in [
        (
            "delete_file",
            json!({"owner": "o", "repo": "r", "path": "src/a.rs", "message": "m"}),
        ),
        (
            "create_file",
            json!({"project_id": "1", "path": "src/a.rs"}),
        ),
        (
            "edit_file",
            json!({"owner": "o", "repo": "r", "path": "src/a.rs"}),
        ),
    ] {
        assert_eq!(changed_files(name, &input, ("done", false), Some("/w")), []);
    }
}

#[test]
fn of_many_files_the_newest_are_given() {
    let mut chat = vec![user(None)];
    for n in 0..5 {
        let id = n.to_string();
        chat.push(edit(&id, &format!("/w/{n}")));
        chat.push(answer(&id, "ok", false));
    }
    let files = gather_most(&chat, None, None, 2);
    let wanted = ["/w/3", "/w/4"].map(|path| file(path, F::Modified));
    assert_eq!((changes(&files), files.more), (wanted.to_vec(), 3));
    assert_eq!(gather_most(&chat, None, None, 5).more, 0);
}

/// Of two chats that follow each other, ids of calls mean nothing in the other.
#[test]
fn a_chat_before_it_is_another_one() {
    let after = [user(None), answer("1", "ok", false)];
    let before = [edit("1", "a"), answer("1", "ok", false), edit("1", "b")];
    let mut gather = Gather::new(Some("/v".into()), None);
    gather.add(&after, &[4, 5]);
    gather.before_it(Some("/w".into()));
    gather.add(&before, &[1, 2, 3]);
    let files = gather.files(usize::MAX);
    assert_eq!(changes(&files), [file("/w/a", F::Modified)]);
}

/// Old output is taken out of saved chats in time; the call still counts.
#[test]
fn a_patch_counts_when_its_output_was_removed_to_save_space() {
    let input =
        json!({ "diff": "*** Begin Patch\n*** Update File: a.rs\n@@\n-a\n+b\n*** End Patch" });
    let removed =
        "[This output was removed to save space: Workspacer keeps tool output for a limited time]";
    let files = changed_files("apply_patch", &input, (removed, false), Some("/w"));
    assert_eq!(files, [Changed::new("/w/a.rs", FileChange::Modified)]);
    assert!(changed_files("apply_patch", &input, (removed, true), Some("/w")).is_empty());
}
