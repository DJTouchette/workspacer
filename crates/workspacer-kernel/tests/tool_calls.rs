//! One real call of each provider and kind: what it is, its files with the
//! lines that are new and gone, and its command.

use serde_json::{json, Value};
use workspacer_kernel::tool_call::{acp_facts, hub_tool, own_name, tool_call, ToolKind};
use ToolKind::{Command, Delete, Edit, Hub, Other, Read, Write};

type File = (&'static str, usize, usize);

fn says(name: &str, input: &Value, kind: ToolKind, files: &[File], command: Option<&str>) {
    let call = tool_call(name, input);
    let read: Vec<_> = call
        .files
        .iter()
        .map(|f| (f.path, f.added(), f.removed()))
        .collect();
    assert_eq!(
        (call.kind, &*read, call.command.as_deref()),
        (kind, files, command),
        "{name} {input}"
    );
}

/// The tools of Claude Code, as its stream and transcripts have them
/// (services/claudemon/src/providers/claude_stream/tests.rs and captures).
#[test]
fn claude() {
    let (one, two) = ("fn a() {}", "fn a() {\n}\n");
    says(
        "Read",
        &json!({"file_path": "/w/a.rs", "limit": 20}),
        Read,
        &[("/w/a.rs", 0, 0)],
        None,
    );
    let edit =
        json!({"file_path": "/w/a.rs", "old_string": one, "new_string": two, "replace_all": false});
    says("Edit", &edit, Edit, &[("/w/a.rs", 2, 1)], None);
    let edits = json!({"file_path": "/w/a.rs", "edits": [
        {"old_string": one, "new_string": two}, {"old_string": "x", "new_string": ""}]});
    says("MultiEdit", &edits, Edit, &[("/w/a.rs", 2, 2)], None);
    says(
        "Write",
        &json!({"file_path": "/w/b.rs", "content": two}),
        Write,
        &[("/w/b.rs", 2, 0)],
        None,
    );
    let cell = json!({"notebook_path": "/w/n.ipynb", "cell_id": "c1", "new_source": "1 + 1"});
    says("NotebookEdit", &cell, Edit, &[("/w/n.ipynb", 1, 0)], None);
    let ls = json!({"command": "ls -la", "description": "List files"});
    says("Bash", &ls, Command, &[], Some("ls -la"));
    says(
        "Grep",
        &json!({"pattern": "TODO", "path": "src"}),
        Other,
        &[],
        None,
    );
    says(
        "mcp__workspacer__react",
        &json!({"emoji": "👍"}),
        Hub,
        &[],
        None,
    );
    says(
        "mcp__linear__create_issue",
        &json!({"title": "path"}),
        Other,
        &[],
        None,
    );
}

/// Codex's app-server as the engine puts it in the chat
/// (`codex/translate.rs` `file_change_input`). A change's `diff` is the whole
/// file where that is new or deleted: openai/codex,
/// codex-rs/app-server-protocol/src/protocol/item_builders.rs.
#[test]
fn codex() {
    let changes = json!([
        {"path": "/w/a.rs", "kind": {"type": "update", "move_path": null}, "diff": "@@ -1,2 +1,2 @@\n fn a\n-old\n+new\n+more\n"},
        {"path": "/w/b.rs", "kind": {"type": "add"}, "diff": "one\ntwo\n"},
        {"path": "/w/c.rs", "kind": {"type": "delete"}, "diff": "gone\n"},
        {"path": "/w/d.rs", "kind": {"type": "update", "move_path": "/w/e.rs"}, "diff": "@@ -1 +1 @@\n-d\n+e\n"}
    ]);
    let input = json!({"path": "/w/a.rs", "changes": changes, "diff": "all of them in one"});
    let files = [
        ("/w/a.rs", 2, 1),
        ("/w/b.rs", 2, 0),
        ("/w/c.rs", 0, 1),
        ("/w/d.rs", 1, 1),
        ("/w/e.rs", 0, 0),
    ];
    says("apply_patch", &input, Edit, &files, None);
    // From a rollout (`codex_file/tools.rs` `patch_input`; the patch itself is
    // of testdata/codex): all there is when a reader had its inputs cut.
    let patch = "*** Begin Patch\n*** Add File: f38.txt\n+hello 38\n*** End Patch";
    let cut = json!({"path": "f38.txt", "paths": ["f38.txt", "f39.txt"], "diff": patch});
    says(
        "apply_patch",
        &cut,
        Edit,
        &[("f38.txt", 1, 0), ("f39.txt", 0, 0)],
        None,
    );
    says(
        "apply_patch",
        &json!(patch),
        Edit,
        &[("f38.txt", 1, 0)],
        None,
    );
    says(
        "shell",
        &json!({"command": "echo hi-58"}),
        Command,
        &[],
        Some("echo hi-58"),
    );
    says(
        "exec_command",
        &json!({"cmd": "echo hi-58"}),
        Command,
        &[],
        Some("echo hi-58"),
    );
    let words = json!({"command": ["bash", "-lc", "ls"]});
    says("shell", &words, Command, &[], Some("bash -lc ls"));
    says(
        "view_image",
        &json!({"path": "/w/shot.png"}),
        Read,
        &[("/w/shot.png", 0, 0)],
        None,
    );
    // It leaves the server out, so the hub's tools are bare names.
    says("react", &json!({"emoji": "👍"}), Other, &[], None);
}

/// Copilot's `create`, `view` and `bash` from
/// services/claudemon/src/providers/testdata/copilot-wire-capture.jsonl and
/// copilot-subagent-capture.jsonl; `edit`, `str_replace_editor` and
/// `apply_patch` from the schemas in @github/copilot 1.0.60 on npm (app.js).
#[test]
fn copilot() {
    let probe = "/tmp/copilot-probe-3966119/probe.txt";
    says(
        "create",
        &json!({"path": probe, "file_text": "BANANA"}),
        Write,
        &[(probe, 1, 0)],
        None,
    );
    let b = "/tmp/wksprobe/copilot2/src/b.ts";
    says("view", &json!({"path": b}), Read, &[(b, 0, 0)], None);
    let wc = json!({"command": "wc -c probe.txt", "description": "Count bytes in probe.txt"});
    says("bash", &wc, Command, &[], Some("wc -c probe.txt"));
    says(
        "powershell",
        &json!({"command": "dir"}),
        Command,
        &[],
        Some("dir"),
    );
    let edit = json!({"path": "/w/a.ts", "old_str": "a", "new_str": "b\nc"});
    says("edit", &edit, Edit, &[("/w/a.ts", 2, 1)], None);
    says(
        "edit",
        &json!({"path": "/w/a.ts", "old_str": "a"}),
        Edit,
        &[("/w/a.ts", 0, 1)],
        None,
    );
    let one_tool = |command: &str| json!({"command": command, "path": "/w/a.ts", "file_text": "x"});
    says(
        "str_replace_editor",
        &one_tool("create"),
        Write,
        &[("/w/a.ts", 1, 0)],
        None,
    );
    says(
        "str_replace_editor",
        &one_tool("view"),
        Read,
        &[("/w/a.ts", 0, 0)],
        None,
    );
    let patch = "*** Begin Patch\n*** Update File: a.ts\n*** Move to: b.ts\n@@ class A\n same\n-one\n+two\n*** Delete File: c.ts\n*** End Patch\n";
    says(
        "apply_patch",
        &json!(patch),
        Edit,
        &[("b.ts", 0, 0), ("a.ts", 1, 1), ("c.ts", 0, 0)],
        None,
    );
    says("workspacer-react", &json!({}), Hub, &[], None);
    says(
        "task",
        &json!({"name": "explore-a.ts", "prompt": "Read src/a.ts"}),
        Other,
        &[],
        None,
    );
}

/// anomalyco/opencode v1.19.6, packages/opencode/src/tool/
/// {read,edit,write,apply_patch,shell}.ts.
#[test]
fn opencode() {
    says(
        "read",
        &json!({"filePath": "/w/a.ts", "offset": 1}),
        Read,
        &[("/w/a.ts", 0, 0)],
        None,
    );
    let edit =
        json!({"filePath": "/w/a.ts", "oldString": "a", "newString": "b\nc", "replaceAll": true});
    says("edit", &edit, Edit, &[("/w/a.ts", 2, 1)], None);
    says(
        "write",
        &json!({"content": "a\nb", "filePath": "/w/b.ts"}),
        Write,
        &[("/w/b.ts", 2, 0)],
        None,
    );
    let patch = "*** Begin Patch\n*** Update File: a.ts\n@@\n-one\n+two\n*** Add File: b.ts\n+b\n*** End Patch";
    says(
        "apply_patch",
        &json!({"patchText": patch}),
        Edit,
        &[("a.ts", 1, 1), ("b.ts", 1, 0)],
        None,
    );
    says(
        "bash",
        &json!({"command": "ls", "workdir": "/w"}),
        Command,
        &[],
        Some("ls"),
    );
    says("workspacer_react", &json!({}), Hub, &[], None);
}

/// badlogic/pi-mono, packages/coding-agent/src/core/tools/
/// {read,edit,write,bash}.ts.
#[test]
fn pi() {
    says(
        "read",
        &json!({"path": "a.ts", "limit": 9}),
        Read,
        &[("a.ts", 0, 0)],
        None,
    );
    let edits = json!([{"oldText": "a", "newText": "b"}, {"oldText": "c", "newText": "d\ne"}]);
    says(
        "edit",
        &json!({"path": "a.ts", "edits": edits}),
        Edit,
        &[("a.ts", 3, 2)],
        None,
    );
    says(
        "edit",
        &json!({"path": "a.ts", "edits": edits[0]}),
        Edit,
        &[("a.ts", 1, 1)],
        None,
    );
    says(
        "write",
        &json!({"path": "b.ts", "content": "b"}),
        Write,
        &[("b.ts", 1, 0)],
        None,
    );
    says(
        "bash",
        &json!({"command": "ls", "timeout": 5}),
        Command,
        &[],
        Some("ls"),
    );
}

/// Antigravity ACP server 1.5.13, seen live:
/// .rivet/learnings/2026-11-20-antigravity-cli-acp-wire-contract.md.
#[test]
fn antigravity() {
    says(
        "read_file",
        &json!({"Path": "a.rs", "StartLine": 1, "EndLine": 9}),
        Read,
        &[("a.rs", 0, 0)],
        None,
    );
    let edit = json!({"Path": "a.rs", "Target": "a", "Replacement": "b\nc"});
    says("edit_file", &edit, Edit, &[("a.rs", 2, 1)], None);
    says(
        "write_file",
        &json!({"Path": "b.md", "Content": "# b"}),
        Write,
        &[("b.md", 1, 0)],
        None,
    );
    let run = json!({"CommandLine": "cargo test", "toolSummary": "Run tests"});
    says("run_command", &run, Command, &[], Some("cargo test"));
    says("mcp_workspacer_react", &json!({}), Hub, &[], None);
}

/// An ACP agent says what a call is beside its input:
/// agentclientprotocol.com, docs/protocol/v1/tool-calls.mdx (kinds, diffs,
/// locations).
#[test]
fn acp() {
    let input = |update: Value| json!({"acp": acp_facts(&update)});
    let edit = json!({"title": "Editing config.json", "kind": "edit", "locations": [{"path": "/w/config.json", "line": 2}],
        "content": [{"type": "diff", "path": "/w/config.json", "oldText": "{\n  \"debug\": false\n}", "newText": "{\n  \"debug\": true\n}"}]});
    says(
        "Editing config.json",
        &input(edit.clone()),
        Edit,
        &[("/w/config.json", 3, 3)],
        None,
    );
    let new = json!({"kind": "edit", "content": [{"type": "diff", "path": "/w/n", "oldText": null, "newText": "n"}]});
    says("Writing n", &input(new), Edit, &[("/w/n", 1, 0)], None);
    let at = |kind: &str| input(json!({"kind": kind, "locations": [{"path": "/w/a"}]}));
    says("Removing a", &at("delete"), Delete, &[("/w/a", 0, 0)], None);
    says("Reading a", &at("read"), Read, &[("/w/a", 0, 0)], None);
    says("Looking for a", &at("search"), Other, &[], None);
    let mut run = input(json!({"kind": "execute"}));
    says("npm test", &run, Command, &[], None);
    run["command"] = json!("npm test");
    says("Running the tests", &run, Command, &[], Some("npm test"));
    // A tool we know that says the change elsewhere.
    let mut known = input(edit);
    known["path"] = json!("config.json");
    assert!(!tool_call("edit", &json!({"path": "config.json"})).is_told());
    says("edit", &known, Edit, &[("/w/config.json", 3, 3)], None);
    assert_eq!(
        acp_facts(&json!({"kind": "think", "content": [{"type": "content"}]})),
        None
    );
}

#[test]
fn a_patch_in_the_format_of_git_is_split_into_its_files() {
    let patch = "diff --git a/old.rs b/old.rs\n--- a/old.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n\
                 diff --git a/new.rs b/new.rs\n--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+added\n\
                 diff --git a/was.rs b/is.rs\n--- a/was.rs\n+++ b/is.rs\n@@ -1,2 +1 @@\n--- a comment\n-old\n+new";
    let input = json!({ "diff": patch });
    says(
        "patch",
        &input,
        Edit,
        &[("old.rs", 0, 1), ("new.rs", 1, 0), ("is.rs", 1, 2)],
        None,
    );
    let call = tool_call("patch", &input);
    assert!(call.files[1]
        .diff()
        .starts_with("diff --git a/new.rs b/new.rs\n--- /dev/null\n"));
    let edit = ("-- a comment\nold\n".to_owned(), "new\n".to_owned());
    assert_eq!(call.files[2].edits(), [edit]);
    // No file named in it: it is of the one the call names.
    says(
        "patch",
        &json!({"path": "a", "patch": "@@\n-a\n+b"}),
        Edit,
        &[("a", 1, 1)],
        None,
    );
}

#[test]
fn each_place_that_changes_in_a_patch_is_an_edit_of_its_own() {
    let edits =
        |patch: &str| tool_call("patch", &json!({"path": "a", "diff": patch})).files[0].edits();
    let pair = |old: &str, new: &str| (old.to_owned(), new.to_owned());
    assert_eq!(
        edits("@@\n-a\n+b\n same\n+c\n"),
        [pair("a\n", "b\n"), pair("", "c\n")]
    );
    // Removed behind what was added is another place, and nothing is lost at the end.
    assert_eq!(edits("+a\n-b\n"), [pair("", "a\n"), pair("b\n", "")]);
    assert_eq!(
        edits("@@\n-a\n same\n-b"),
        [pair("a\n", ""), pair("b\n", "")]
    );
}

#[test]
fn clients_are_told_what_a_call_does_and_nothing_of_the_others() {
    let told = |name: &str, input: Value| tool_call(name, &input).for_clients(name);
    let create = told("create", json!({"path": "a", "file_text": "x"}));
    let files = json!([{"path": "a", "added": 1, "removed": 0}]);
    assert_eq!(create, Some(json!({"kind": "write", "files": files})));
    let long = told("run_command", json!({"CommandLine": "é".repeat(5000)})).unwrap();
    assert_eq!(long["command"].as_str().unwrap().chars().count(), 300);
    let react = told("workspacer-react", json!({"emoji": "👍"}));
    assert_eq!(react, Some(json!({"kind": "hub", "tool": "react"})));
    assert_eq!(told("Grep", json!({"path": "src"})), None);
    assert_eq!(told("Edit", Value::Null), Some(json!({"kind": "edit"})));
}

#[test]
fn a_tools_own_name_has_no_server() {
    let names = [
        (
            "mcp__workspacer__spawn_agent",
            "spawn_agent",
            Some("spawn_agent"),
        ),
        ("mcp_workspacer_react", "react", Some("react")),
        (
            "workspacer-publish_board",
            "publish_board",
            Some("publish_board"),
        ),
        ("workspacer_react", "react", Some("react")),
        ("workspacer:react", "react", Some("react")),
        ("workspacer__react", "react", Some("react")),
        ("mcp__other__react", "react", None),
        ("functions.apply_patch", "apply_patch", None),
        ("react", "react", None),
        ("Read src/a.rs", "Read src/a.rs", None),
    ];
    for (name, own, hub) in names {
        assert_eq!((own_name(name), hub_tool(name)), (own, hub), "{name}");
    }
}
