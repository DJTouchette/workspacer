use serde_json::json;

use super::*;
use crate::types::{ConvFold, Part};

fn fold(items: &[Value]) -> ConvFold {
    let mut fold = ConvFold::new(true);
    assert!(fold.apply_delta(items.len() as u64, false, items));
    fold
}

fn at(minute: u32) -> String {
    format!("2026-01-02T03:{minute:02}:00Z")
}

fn user(minute: u32) -> Value {
    json!({ "kind": "user_message", "text": format!("do {minute}"), "timestamp": at(minute) })
}

fn call(id: &str, name: &str, input: Value) -> Value {
    json!({ "kind": "tool_use", "id": id, "name": name, "input": input })
}

fn edit(id: &str, path: &str, old: &str, new: &str) -> Value {
    let input = json!({ "file_path": path, "old_string": old, "new_string": new });
    call(id, "Edit", input)
}

fn result(id: &str, is_error: bool) -> Value {
    json!({ "kind": "tool_result", "tool_use_id": id, "content": "", "is_error": is_error })
}

fn said_result(id: &str, content: &str) -> Value {
    with(result(id, false), "content", content.into())
}

fn by_tool(id: &str, path: &str, change: &str) -> Value {
    json!({
        "kind": "file", "id": path, "path": path, "change": change, "via": "tool",
        "link": { "open": "file", "target": path }, "by": { "who": "agent", "tool_use_id": id },
    })
}

fn by_folder(path: &str, change: &str, minute: u32) -> Value {
    json!({
        "kind": "file", "id": path, "path": path, "change": change, "via": "folder",
        "link": { "open": "file", "target": path }, "by": { "who": "agent" },
        "timestamp": at(minute),
    })
}

fn with(mut item: Value, key: &str, value: Value) -> Value {
    item[key] = value;
    item
}

fn said(file: &ChangedFile) -> String {
    let old = file.old_path.iter().map(|old| format!("{old} -> "));
    let marks = [(file.folder, " ~"), (file.shared, "*")];
    let marks = marks.iter().filter(|(is, _)| *is).map(|(_, mark)| *mark);
    let lines = file.lines.iter().map(|(a, r)| format!(" +{a} -{r}"));
    let old: String = old.collect();
    let after: String = marks.map(str::to_owned).chain(lines).collect();
    format!("{:?} {old}{}{after}", file.change, file.path)
}

/// Each turn in one line, newest first.
fn turns(changes: &Changes) -> Vec<String> {
    let turns = changes.turns.iter().map(|turn| {
        let files: Vec<_> = turn.files.iter().map(said).collect();
        let more = [String::new(), format!(", {} more", turn.more)];
        let held = if turn.is_held { "" } else { "earlier: " };
        format!(
            "{held}{}{}",
            files.join(", "),
            more[usize::from(turn.more > 0)]
        )
    });
    turns.collect()
}

/// `contracts/schemas/chat-item-cases.json`, and a word of a later version.
#[test]
fn the_cases_are_read() {
    let cases = include_str!("../../../../contracts/schemas/chat-item-cases.json");
    let cases: Value = serde_json::from_str(cases).unwrap();
    let cases = cases["cases"].as_array().unwrap().iter();
    let files: Vec<_> = cases.filter(|case| case["stored"] == "file").collect();
    assert_eq!(files.len(), 2);
    let read = |item: &Value| turns(&fold(std::slice::from_ref(item)).changes(None));
    let all = "Renamed /w/src/b.rs -> /w/src/a.rs ~*, 7 more";
    assert_eq!(read(&files[0]["item"]), [all]);
    assert_eq!(read(&files[1]["item"]), ["Modified /w/src/a.rs"]);
    let later = with(files[1]["item"].clone(), "change", "melted".into());
    assert_eq!(read(&later), ["Unknown /w/src/a.rs"]);
    for broken in [
        json!({ "kind": "file" }),
        json!({ "kind": "file", "path": 7 }),
    ] {
        assert!(read(&broken).is_empty());
    }
}

/// A file item in the middle of a message: no line, no split, and nothing to
/// render again.
#[test]
fn a_file_is_no_line_of_the_chat() {
    let piece = |text: &str| json!({ "kind": "assistant_text", "text": text, "message_id": "m1" });
    let mut fold = fold(&[user(1), piece("Hel")]);
    let commits = fold.commits();
    let file = by_folder("/w/a.rs", "modified", 1);
    assert!(fold.apply_delta(3, false, std::slice::from_ref(&file)));
    assert_eq!(fold.commits(), commits);
    assert!(fold.apply_delta(4, false, &[file]), "told twice");
    assert_eq!(fold.commits(), commits);
    assert!(fold.apply_delta(5, false, &[piece("lo")]));
    assert_eq!(fold.pending_text(), Some("Hello"));
    assert!(fold.held_items().is_empty());
    assert!(fold.apply_delta(6, false, &[user(2)]));
    let parts: Vec<_> = fold.turns().iter().flat_map(|turn| &turn.parts).collect();
    let text = |text: &str| Part::Text(text.into());
    assert_eq!(parts, [&text("do 1"), &text("Hello"), &text("do 2")]);
}

#[test]
fn a_folder_item_goes_to_the_turn_of_its_time() {
    let items = [
        user(1),
        edit("t1", "/w/a.rs", "x", "y"),
        result("t1", false),
        by_tool("t1", "/w/a.rs", "modified"),
        user(5),
        user(7),
        by_folder("/w/late.json", "added", 3),
        edit("t2", "/w/b.rs", "x", "y"),
        result("t2", false),
        by_tool("t2", "/w/b.rs", "modified"),
        by_folder("/w/now.json", "added", 8),
        // Before all that is held here.
        by_folder("/w/before.json", "added", 0),
        // Without a time it is where it came.
        with(
            by_folder("/w/timeless.json", "added", 0),
            "timestamp",
            Value::Null,
        ),
    ];
    let changes = fold(&items).changes(None);
    assert_eq!(
        turns(&changes),
        [
            "Added /w/timeless.json ~, Added /w/now.json ~, Modified /w/b.rs +1 -1",
            "Added /w/late.json ~, Modified /w/a.rs +1 -1",
            "Added /w/before.json ~",
        ]
    );
    assert_eq!(changes.count, 6);
}

#[test]
fn times_are_compared_whatever_their_fraction() {
    let time = |text: &str| utc(&text.into());
    assert!(time("2026-01-02T03:04:05.120Z") > time("2026-01-02T03:04:05Z"));
    assert!(time("2026-01-02T03:04:05.12Z") < time("2026-01-02T03:04:05.123Z"));
    assert_eq!(
        time("2026-01-02T03:04:05.000Z"),
        time("2026-01-02T03:04:05+00:00")
    );
    assert_eq!(time("2026-01-02T03:04:05+02:00"), None);
}

#[test]
fn a_file_is_there_once_as_the_last_change_left_it() {
    let items = [
        user(1),
        by_tool("t1", "/w/new.rs", "added"),
        by_tool("t2", "/w/b.rs", "modified"),
        by_tool("t3", "/w/new.rs", "modified"),
        user(2),
        by_tool("t4", "/w/b.rs", "deleted"),
        with(
            by_tool("t5", "/w/moved.rs", "renamed"),
            "old_path",
            "/w/c.rs".into(),
        ),
        by_tool("t6", "/w/moved.rs", "modified"),
    ];
    let changes = fold(&items).changes(None);
    assert_eq!(
        turns(&changes),
        [
            "Renamed /w/c.rs -> /w/moved.rs, Deleted /w/b.rs",
            "Added /w/new.rs, Modified /w/b.rs",
        ]
    );
    assert_eq!(changes.count, 3);
}

/// Two edits of one call and two calls add up. A failed one, a file that was
/// written over and a change of the folder's have no number.
#[test]
fn lines_are_those_of_the_calls_that_say_them() {
    let changes = json!([
        { "path": "/w/add.txt", "kind": { "type": "add" }, "diff": "one\ntwo\n" },
        { "path": "/w/del.txt", "kind": { "type": "delete" }, "diff": "one\n" },
        { "path": "/w/old.txt", "kind": { "type": "update", "move_path": "/w/ren.txt" },
          "diff": "@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n\n\nMoved to: /w/ren.txt" },
    ]);
    let items = [
        user(1),
        edit("t1", "./a.rs", "x", "y\nz"),
        by_tool("t1", "/w/a.rs", "modified"),
        by_tool("t1", "/w/a.rs", "modified"),
        edit("t2", "/w/a.rs", "1\n2", "3"),
        by_tool("t2", "/w/a.rs", "modified"),
        edit("t3", "/w/a.rs", "no", "such\ntext"),
        result("t3", true),
        call(
            "t4",
            "Write",
            json!({ "file_path": "/w/over.rs", "content": "a\n" }),
        ),
        by_tool("t4", "/w/over.rs", "modified"),
        call(
            "t5",
            "Write",
            json!({ "file_path": "/w/new.rs", "content": "a\n" }),
        ),
        by_tool("t5", "/w/new.rs", "added"),
        call(
            "t6",
            "Edit",
            json!({
                "file_path": "/w/all.rs", "old_string": "a", "new_string": "b",
                "replace_all": true,
            }),
        ),
        by_tool("t6", "/w/all.rs", "modified"),
        call(
            "t9",
            "MultiEdit",
            json!({ "file_path": "/w/multi.rs", "edits": [
                { "old_string": "a", "new_string": "b" },
                { "old_string": "c", "new_string": "d", "replace_all": true },
            ] }),
        ),
        by_tool("t9", "/w/multi.rs", "modified"),
        call("t7", "apply_patch", json!({ "changes": changes })),
        by_tool("t7", "/w/add.txt", "added"),
        by_tool("t7", "/w/del.txt", "deleted"),
        with(
            by_tool("t7", "/w/ren.txt", "renamed"),
            "old_path",
            "/w/old.txt".into(),
        ),
        // Not the file that the call named.
        edit("t8", "a.rs", "x", "y"),
        by_tool("t8", "/w/aa.rs", "modified"),
    ];
    let changes = fold(&items).changes(None);
    assert_eq!(
        changes.turns[0].files.iter().map(said).collect::<Vec<_>>(),
        [
            "Modified /w/aa.rs",
            "Renamed /w/old.txt -> /w/ren.txt +1 -1",
            "Deleted /w/del.txt +0 -1",
            "Added /w/add.txt +2 -0",
            "Modified /w/multi.rs",
            "Modified /w/all.rs",
            "Added /w/new.rs +1 -0",
            "Modified /w/over.rs",
            "Modified /w/a.rs +3 -3",
        ]
    );
    assert_eq!(total(&changes.turns[0].files), None);
}

#[test]
fn a_reset_forgets_the_files() {
    let mut fold = fold(&[user(1), by_tool("t1", "/w/a.rs", "added")]);
    assert!(fold.apply_delta(9, true, &[user(1)]));
    assert!(fold.changes(None).turns.is_empty());
}

fn answer(files: Value, more: u64) -> Answer {
    Answer::of(&json!({
        "session_id": "s1", "seq": 9, "first_seq": 1, "files": files, "more": more,
        "commands": { "checked": null, "reason": "not known for a chat that does not run" },
    }))
    .unwrap()
}

/// A chat from before the items: the engine's answer instead, which knows
/// every provider and no failed call.
#[test]
fn an_older_chat_has_what_the_engine_answers() {
    let items = [
        user(1),
        edit("t1", "a.rs", "x", "y"),
        result("t1", false),
        edit("t2", "a.rs", "x", "y\nz"),
        result("t2", false),
        user(2),
        call(
            "t3",
            "create",
            json!({ "path": "/w/c.rs", "file_text": "x" }),
        ),
        result("t3", false),
        edit("t4", "/w/no.rs", "x", "y"),
    ];
    let fold = fold(&items);
    let files = json!([
        { "path": "/w/old.rs", "change": "deleted", "via": "tool", "item": 1, "tool_use_id": "t0" },
        { "path": "/w/a.rs", "change": "modified", "via": "tool", "item": 6, "turn": 2,
          "tool_use_id": "t2" },
        { "path": "/w/c.rs", "change": "added", "via": "tool", "item": 9, "turn": 7,
          "tool_use_id": "t3" },
        { "path": "" }, 7,
    ]);
    let answer = answer(files, 3);
    assert_eq!(answer.unchecked, None, "nobody knows");
    let changes = fold.changes(Some(&answer));
    assert_eq!(
        turns(&changes),
        [
            "Added /w/c.rs",
            "Modified /w/a.rs +3 -2",
            "earlier: Deleted /w/old.rs",
        ]
    );
    assert_eq!((changes.count, changes.earlier), (6, 3));
    assert!(fold.changes(Some(&Answer::default())).turns.is_empty());
}

/// The answer has each file once, with its last change. The turns before keep
/// theirs: an older chat's, and the old part of one that goes on with items.
#[test]
fn an_earlier_turn_keeps_its_files() {
    let old = [
        user(1),
        call(
            "t1",
            "Write",
            json!({ "file_path": "b.rs", "content": "1\n2\n" }),
        ),
        said_result("t1", "File created successfully"),
        edit("t2", "src/a.rs", "1", "1\n2\n3"),
        result("t2", false),
        edit("t3", "src/a.rs", "x", "such"),
        result("t3", true),
        // Nothing came of it, and the engine has no such file.
        edit("t4", "src/a.rs", "x", "y"),
        edit("t5", "/w/same.rs", "x", "x"),
        result("t5", false),
        user(2),
        edit("t6", "/w/src/a.rs", "1", "2"),
        result("t6", false),
    ];
    let last = |path: &str, call: &str| json!({ "path": path, "change": "modified", "via": "tool", "tool_use_id": call });
    let first = "Modified /w/src/a.rs +3 -1, Added /w/b.rs +2 -0";
    let chat = fold(&old);
    let answered = answer(json!([last("/w/src/a.rs", "t6"), last("/w/b.rs", "t7")]), 0);
    let changes = chat.changes(Some(&answered));
    assert_eq!(
        turns(&changes),
        [
            "Modified /w/src/a.rs +1 -1",
            first,
            "earlier: Modified /w/b.rs",
        ]
    );
    assert_eq!(changes.count, 2);

    let new = [
        user(3),
        edit("t7", "/w/b.rs", "1", "2"),
        result("t7", false),
        by_tool("t7", "/w/b.rs", "modified"),
        edit("t8", "/w/src/a.rs", "1", "2"),
        result("t8", false),
        by_tool("t8", "/w/src/a.rs", "modified"),
        // The engine knows better than the call what this was.
        edit("t9", "/w/src/a.rs", "1", "1"),
        result("t9", false),
    ];
    let all: Vec<_> = old.into_iter().chain(new).collect();
    let changes = fold(&all).changes(None);
    assert_eq!(
        turns(&changes),
        [
            "Modified /w/src/a.rs +1 -1, Modified /w/b.rs +1 -1",
            "Modified /w/src/a.rs +1 -1",
            first,
        ]
    );
    assert_eq!(changes.count, 2);
}

/// Two files of one name: each has its own lines.
/// The engine's answer has a file once, at its last change: the turns before
/// it have what their calls say, in each provider's own words.
#[test]
fn an_earlier_turn_keeps_its_files_whoever_says_them() {
    let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-x\n+y\n*** End Patch";
    for (path, name, input) in [
        (
            "/w/src/a.rs",
            "edit",
            json!({ "filePath": "/w/src/a.rs", "oldString": "x", "newString": "y" }),
        ),
        ("/w/src/a.rs", "apply_patch", json!(patch)),
        ("/w/src/a.rs", "apply_patch", json!({ "input": patch })),
        (
            "C:\\w\\src\\a.rs",
            "Edit",
            json!({ "file_path": "src/a.rs", "old_string": "x", "new_string": "y" }),
        ),
    ] {
        let conv = fold(&[
            user(0),
            call("t1", name, input.clone()),
            result("t1", false),
            user(5),
            call("t2", name, input.clone()),
            result("t2", false),
        ]);
        let last =
            json!([{ "path": path, "change": "modified", "via": "tool", "tool_use_id": "t2" }]);
        let changes = conv.changes(Some(&answer(last, 0)));
        assert_eq!(turns(&changes).len(), 2, "{input}: {:?}", turns(&changes));
    }
    assert!(!can_be("/w/other.rs", "her.rs") && !can_be("/w/a.rs", "/w/w/w/a.rs"));
}

#[test]
fn the_path_that_says_most_is_the_one() {
    let patch = |path: &str, new: &str| {
        let diff = format!("@@\n-old\n{new}");
        json!({ "path": path, "kind": "update", "diff": diff })
    };
    let both = json!([patch("mod.rs", "+1\n"), patch("src/mod.rs", "+1\n+2\n")]);
    let chat = [
        user(1),
        call("t1", "apply_patch", json!({ "changes": both })),
        result("t1", false),
    ];
    let items = [
        by_tool("t1", "/w/src/mod.rs", "modified"),
        by_tool("t1", "/w/mod.rs", "modified"),
    ];
    let all: Vec<_> = chat.iter().cloned().chain(items.iter().cloned()).collect();
    let lines = "Modified /w/mod.rs +1 -1, Modified /w/src/mod.rs +2 -1";
    assert_eq!(turns(&fold(&all).changes(None)), [lines]);

    // The other way around: what the engine calls the file that a call said.
    let all: Vec<_> = chat.iter().cloned().chain([user(2)]).chain(items).collect();
    let mut all = all;
    for (at, id) in [(4, "t2"), (5, "t3")] {
        all[at]["by"]["tool_use_id"] = id.into();
    }
    let changes = turns(&fold(&all).changes(None));
    assert_eq!(
        changes[1],
        "Modified /w/src/mod.rs +2 -1, Modified /w/mod.rs +1 -1"
    );
}

/// Reading a long chat costs each item once, not each of its edits again.
#[test]
fn a_long_chat_is_read_in_one_go() {
    let items = (0..20_000).flat_map(|nth| {
        let (id, path) = (format!("t{nth}"), format!("/w/{nth}/mod.rs"));
        [
            edit(&id, &path, "x", "y"),
            result(&id, true),
            by_tool(&id, &path, "modified"),
        ]
    });
    let items: Vec<_> = items.collect();
    let mut log = Log::default();
    let started = std::time::Instant::now();
    for of_call in items.chunks(3) {
        let id = of_call[0]["id"].as_str();
        log.call(id, &of_call[0]["input"]);
        log.result(id.unwrap(), true, "");
        log.file(&of_call[2]);
    }
    assert_eq!(log.files.len(), 20_000);
    // 400 million comparisons take far longer, also on a slow machine.
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(2), "{took:?}");
}

/// Where the chat has items they win: the answer is older, and only adds what
/// came before what is held.
#[test]
fn the_answer_adds_what_the_items_do_not_say() {
    let moved = with(
        by_tool("t2", "/w/new.rs", "renamed"),
        "old_path",
        "/w/a.rs".into(),
    );
    let fold = fold(&[
        user(4),
        moved,
        with(by_folder("/w/gen.rs", "added", 4), "more", 5.into()),
    ]);
    let files = json!([
        { "path": "/w/old.rs", "change": "added", "via": "folder", "shared": true },
        { "path": "/w/a.rs", "change": "modified", "via": "tool" },
        { "path": "/w/gen.rs", "change": "modified", "via": "folder" },
    ]);
    let changes = fold.changes(Some(&answer(files, 6)));
    assert_eq!(
        turns(&changes),
        [
            "Added /w/gen.rs ~, Renamed /w/a.rs -> /w/new.rs, 5 more",
            "earlier: Added /w/old.rs ~*",
        ]
    );
    assert_eq!(
        (changes.earlier, changes.count),
        (1, 9),
        "5 are in both numbers"
    );
}

#[test]
fn what_is_no_answer_is_none() {
    for reply in [json!({}), json!(null), json!({ "files": "none" })] {
        assert!(Answer::of(&reply).is_none(), "{reply}");
    }
}

/// No items and no answer, as with an older engine: what the calls say.
#[test]
fn without_the_engine_the_calls_say_it() {
    let patch = json!({
        "path": "src/p.rs",
        "diff": "--- a/src/p.rs\n+++ b/src/p.rs\n@@\n context\n-let x = 1;\n+let x = 2;\n+let y = 3;\n"
    });
    let items = [
        user(1),
        edit("t1", "/w/a.rs", "one\ntwo", "ONE\nTWO\nTHREE"),
        edit("t2", "/w/a.rs", "y", "Y\nZ"),
        user(2),
        user(3),
        call(
            "t3",
            "Write",
            json!({ "file_path": "/w/new.rs", "content": "a\nb\nc" }),
        ),
        said_result("t3", "File created successfully at: /w/new.rs"),
        call(
            "t7",
            "Write",
            json!({ "file_path": "/w/over.rs", "content": "a" }),
        ),
        call("t4", "Read", json!({ "file_path": "/w/read.rs" })),
        call("t5", "apply_patch", patch),
        edit("t6", "/w/failed.rs", "x", "y"),
        result("t6", true),
    ];
    let changes = fold(&items).changes(None);
    assert_eq!(
        turns(&changes),
        [
            "Modified src/p.rs +2 -1, Unknown /w/over.rs, Added /w/new.rs +3 -0",
            "Modified /w/a.rs +5 -3",
        ]
    );
    assert_eq!(total(&changes.turns[1].files), Some((5, 3)));
}

#[test]
fn a_path_is_shown_short_and_plain() {
    let short_of = |path: &str| short(path);
    assert_eq!(short_of("/repo/src/a.rs"), "src/a.rs");
    assert_eq!(short_of("/a.rs"), "a.rs");
    assert_eq!(short_of(r"C:\repo\src\a.rs"), "src/a.rs");
    assert_eq!(short_of("/w/a\u{1b}]0;x\u{7}\u{202e}\n.rs"), "w/a ]0;x .rs");
}
