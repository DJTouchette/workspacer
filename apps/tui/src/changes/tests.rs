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

fn session(changes: &Changes) -> Vec<String> {
    changes.session.iter().map(said).collect()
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

/// A file item in the middle of a message: no line, no split, and what was
/// rendered is rendered again.
#[test]
fn a_file_is_no_line_of_the_chat() {
    let piece = |text: &str| json!({ "kind": "assistant_text", "text": text, "message_id": "m1" });
    let mut fold = fold(&[user(1), piece("Hel")]);
    let commits = fold.commits();
    let file = by_folder("/w/a.rs", "modified", 1);
    assert!(fold.apply_delta(3, false, std::slice::from_ref(&file)));
    assert_eq!(fold.commits(), commits + 1);
    assert!(fold.apply_delta(4, false, &[file]), "told twice");
    assert_eq!(fold.commits(), commits + 1);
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
    assert_eq!(changes.session.len(), 6);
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
    assert_eq!(
        session(&changes),
        [
            "Renamed /w/c.rs -> /w/moved.rs",
            "Deleted /w/b.rs",
            "Added /w/new.rs",
        ]
    );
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
        session(&changes),
        [
            "Modified /w/aa.rs",
            "Renamed /w/old.txt -> /w/ren.txt +1 -1",
            "Deleted /w/del.txt +0 -1",
            "Added /w/add.txt +2 -0",
            "Modified /w/all.rs",
            "Added /w/new.rs +1 -0",
            "Modified /w/over.rs",
            "Modified /w/a.rs +3 -3",
        ]
    );
    assert_eq!(total(&changes.session), None);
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
    assert_eq!((changes.session.len(), changes.more()), (3, 3));
    assert!(fold.changes(Some(&Answer::default())).turns.is_empty());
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
        (changes.earlier, changes.more()),
        (1, 6),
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
        call("t4", "Read", json!({ "file_path": "/w/read.rs" })),
        call("t5", "apply_patch", patch),
        edit("t6", "/w/failed.rs", "x", "y"),
        result("t6", true),
    ];
    let changes = fold(&items).changes(None);
    assert_eq!(
        turns(&changes),
        [
            "Modified src/p.rs +2 -1, Unknown /w/new.rs +3 -0",
            "Modified /w/a.rs +5 -3",
        ]
    );
    assert_eq!(total(&changes.session), Some((10, 4)));
}

#[test]
fn a_path_is_shown_short_and_plain() {
    let short_of = |path: &str| short(path);
    assert_eq!(short_of("/repo/src/a.rs"), "src/a.rs");
    assert_eq!(short_of("/a.rs"), "a.rs");
    assert_eq!(short_of(r"C:\repo\src\a.rs"), "src/a.rs");
    assert_eq!(short_of("/w/a\u{1b}]0;x\u{7}\u{202e}\n.rs"), "w/a ]0;x .rs");
}
