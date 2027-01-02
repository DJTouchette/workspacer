use std::io::Write;

use serde_json::json;

use super::*;

const OUTSIDE: &str =
    "patch rejected: writing outside of the project; rejected by user approval settings";

/// A driver's refusals with a rollout to write to.
struct Session {
    refusals: Refusals,
    file: std::fs::File,
    _dir: tempfile::TempDir,
}

impl Session {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-t.jsonl");
        let mut session = Self {
            refusals: Refusals::default(),
            file: std::fs::File::create(&path).unwrap(),
            _dir: dir,
        };
        session.follow(json!({"id":101,"result":{"thread":{"id":"t","path":path}}}));
        session.start();
        session
    }

    fn at(&mut self, access: CodexAccess, frame: Value) -> Told {
        self.refusals.follow(&frame, Some("t"), access)
    }

    fn follow(&mut self, frame: Value) -> Told {
        self.at(CodexAccess::Workspace, frame)
    }

    fn start(&mut self) {
        self.follow(json!({"method":"turn/started","params":{"threadId":"t"}}));
    }

    /// The response is over and the agent has read its answers.
    fn usage(&mut self) -> Vec<AgentUpdate> {
        self.follow(json!({"method":"thread/tokenUsage/updated","params":{"threadId":"t"}}))
            .before
    }

    fn end(&mut self) -> Vec<AgentUpdate> {
        self.follow(json!({"method":"turn/completed","params":{"threadId":"t"}}))
            .before
    }

    fn command(&mut self, id: &str, status: &str, output: &str) -> Vec<AgentUpdate> {
        let method = match status {
            "inProgress" => "item/started",
            _ => "item/completed",
        };
        self.follow(item(method, command(id, status, output))).after
    }

    fn row(&mut self, payload: Value) {
        let row = json!({"type":"response_item","payload":payload});
        writeln!(self.file, "{row}").unwrap();
    }

    /// A script and what it answered, in the parts the CLI writes.
    fn script(&mut self, call: &str, input: &str, output: &str) {
        self.row(json!({"type":"custom_tool_call","call_id":call,"name":"exec","input":input}));
        let mut parts = vec![json!({"type":"input_text",
            "text":"Script completed\nWall time 0.1 seconds\nOutput:\n"})];
        if !output.is_empty() {
            parts.push(json!({"type":"input_text","text":output}));
        }
        self.row(json!({"type":"custom_tool_call_output","call_id":call,"output":parts}));
    }

    fn edit(&mut self, call: &str) {
        self.row(
            json!({"type":"custom_tool_call","call_id":call,"name":"apply_patch",
            "input":"*** Begin Patch\n*** Add File: /etc/x\n+hi\n*** End Patch"}),
        );
        self.row(json!({"type":"custom_tool_call_output","call_id":call,"output":OUTSIDE}));
    }
}

fn item(method: &str, item: Value) -> Value {
    json!({"method":method,"params":{"threadId":"t","turnId":"u","item":item}})
}

fn command(id: &str, status: &str, output: &str) -> Value {
    json!({"type":"commandExecution","id":id,"command":"/bin/bash -lc 'touch /etc/x'",
        "status":status,"aggregatedOutput":output})
}

fn said(updates: &[AgentUpdate]) -> (Value, Option<String>) {
    let [AgentUpdate::Blocked { decision, holds }] = updates else {
        panic!("not one refusal: {updates:?}")
    };
    (serde_json::to_value(decision).unwrap(), holds.clone())
}

#[test]
fn a_command_the_sandbox_stopped_holds_the_turn_until_the_agent_gets_past_it() {
    let mut session = Session::new();
    assert!(session.command("exec-1", "failed", DENIED).is_empty());
    session.script(
        "c1",
        "",
        "touch: cannot touch '/etc/x': Read-only file system\n",
    );
    // Made in the same response, without knowing.
    session.follow(json!({"method":"none"}));
    let started = session.follow(item("item/started", command("exec-2", "inProgress", "")));
    let (decision, holds) = said(&started.before);
    assert_eq!(decision["outcome"], "blocked");
    assert_eq!(decision["tool_use_id"], "exec-1");
    assert_eq!(decision["summary"], "touch /etc/x");
    assert_eq!(
        holds.as_deref(),
        Some(
            "Codex refused shell: touch /etc/x (this session changes files in its own folder only)"
        )
    );
    assert!(session.command("exec-2", "completed", "").is_empty());
    assert!(session.usage().is_empty());
    session.command("exec-3", "inProgress", "");
    assert!(session.command("exec-3", "failed", "no").is_empty());
    session.command("exec-4", "inProgress", "");
    assert_eq!(
        session.command("exec-4", "completed", ""),
        [AgentUpdate::Unblocked]
    );
}

/// Codex says "denied by sandbox" of any failure whose output sounds like it.
#[test]
fn a_command_that_failed_by_itself_is_no_refusal() {
    let mut session = Session::new();
    session.command("exec-1", "failed", DENIED);
    session.script("c1", "", "the sandbox test failed\n");
    assert!(session.usage().is_empty());
    assert!(session.end().is_empty());
    // Of a direct call, by its own output and no other's.
    session.start();
    session.command("d1", "failed", DENIED);
    session.edit("e1");
    assert_eq!(said(&session.usage()).0["request_id"], "e1");
    session.row(
        json!({"type":"function_call","call_id":"d1","name":"exec_command",
        "arguments":"{\"cmd\":\"false\"}"}),
    );
    session.row(json!({"type":"function_call_output","call_id":"d1",
        "output":"Process exited with code 1\nOutput:\nPermission denied\n"}));
    assert!(session.end().is_empty());
}

#[test]
fn a_guess_nothing_confirms_is_told_as_one_and_holds_nothing() {
    let mut session = Session::new();
    session.command("exec-1", "failed", DENIED);
    session.script("c1", "", "");
    let (decision, holds) = said(&session.usage());
    assert_eq!(holds, None);
    assert!(decision["note"].as_str().unwrap().contains("probably"));
    session.command("exec-2", "failed", DENIED);
    assert_eq!(said(&session.end()).0["tool_use_id"], "exec-2");
}

/// One that ran for a while keeps what it printed.
#[test]
fn a_slow_command_is_told_by_its_own_output() {
    let mut session = Session::new();
    let slow = session.command("s1", "failed", "touch: '/etc/x': Read-only file system\n");
    assert!(said(&slow).1.is_some());
}

#[test]
fn only_a_sandboxed_level_tells_of_refusals() {
    for access in [CodexAccess::Ask, CodexAccess::Full] {
        let mut session = Session::new();
        let frame = item(
            "item/completed",
            command("s1", "failed", "Read-only file system"),
        );
        let told = session.at(access, frame);
        assert!(told.after.is_empty() && told.before.is_empty());
        // Switched to in the middle of a turn that was stuck.
        session.command("s2", "failed", "Read-only file system");
        let next = item("item/started", command("s3", "inProgress", ""));
        assert_eq!(session.at(access, next).after, [AgentUpdate::Unblocked]);
    }
}

#[test]
fn an_approval_request_settles_what_was_refused() {
    let mut session = Session::new();
    let frame = item(
        "item/completed",
        command("s1", "failed", "Read-only file system"),
    );
    let told = session.at(CodexAccess::ReadOnly, frame);
    let holds = said(&told.after).1.unwrap();
    assert!(holds.ends_with("(this session is read only)"), "{holds}");
    let asked = json!({"id":1,"method":"item/commandExecution/requestApproval",
        "params":{"threadId":"t"}});
    assert_eq!(
        session.at(CodexAccess::ReadOnly, asked).after,
        [AgentUpdate::Unblocked]
    );
}

#[test]
fn a_tool_that_needs_approval_is_refused_where_nobody_is_asked() {
    let mut session = Session::new();
    let call = json!({"type":"mcpToolCall","id":"m1","server":"workspacer","tool":"spawn_agent",
        "status":"failed","error":{"message":"MCP tool call requires approval, but approval policy is never"}});
    let (decision, holds) = said(&session.follow(item("item/completed", call.clone())).after);
    assert_eq!(decision["tool"], "workspacer.spawn_agent");
    assert!(holds.unwrap().contains("never asks"));
    // A subagent's own agent answers for it.
    let mut child = item("item/completed", call);
    child["params"]["threadId"] = json!("other");
    let (decision, holds) = said(&session.follow(child).after);
    assert_eq!(holds, None);
    assert!(decision["note"].as_str().unwrap().starts_with("A subagent"));
}

#[test]
fn a_refused_edit_or_escalation_is_read_from_the_rollout() {
    let mut session = Session::new();
    // At another level nothing is told, then or later.
    session.edit("earlier");
    let end = json!({"method":"turn/completed","params":{"threadId":"t"}});
    assert!(session.at(CodexAccess::Full, end).before.is_empty());
    // Written before the frame that starts the turn is read.
    session.edit("e1");
    session.start();
    // Half a row is left for the next read.
    session.row(
        json!({"type":"function_call","call_id":"x1","name":"exec_command",
        "arguments":"{\"cmd\":\"git push\",\"sandbox_permissions\":\"require_escalated\"}"}),
    );
    let answer = json!({"type":"response_item","payload":{"type":"function_call_output",
        "call_id":"x1","output":ESCALATION_REFUSED}})
    .to_string();
    let (first, rest) = answer.split_at(answer.len() - 9);
    write!(session.file, "{first}").unwrap();
    let (decision, holds) = said(&session.usage());
    assert_eq!(decision["request_id"], "e1");
    assert!(decision.get("tool_use_id").is_none_or(Value::is_null));
    assert_eq!(decision["summary"], "/etc/x");
    assert!(holds.unwrap().starts_with("Codex refused edit: /etc/x"));
    writeln!(session.file, "{rest}").unwrap();
    assert_eq!(said(&session.end()).0["summary"], "git push");
    assert!(session.usage().is_empty());
}

#[test]
fn a_script_tells_its_refusals_in_its_output() {
    let mut session = Session::new();
    let patch =
        "await tools.apply_patch('*** Begin Patch\\n*** Add File: /etc/x\\n+hi\\n*** End Patch')";
    for (call, output) in [
        ("c1", format!("Script error:\n{OUTSIDE}")),
        ("c2", format!("err {OUTSIDE}")),
    ] {
        session.script(call, patch, &output);
        let (decision, holds) = said(&session.usage());
        assert_eq!(decision["summary"], "/etc/x");
        assert!(holds.unwrap().starts_with("Codex refused edit: /etc/x"));
    }
    session.script(
        "c3",
        "await tools.exec_command({cmd:'git push'})",
        &format!("Script error:\n{ESCALATION_REFUSED}"),
    );
    assert_eq!(said(&session.usage()).0["tool"], "shell");
    // A file that quotes one is not one.
    session.script("c4", "", &format!("const REFUSED = \"{OUTSIDE}\";"));
    assert!(session.usage().is_empty());
}

#[test]
fn the_shell_around_a_command_is_left_out() {
    for (command, written) in [
        ("/bin/bash -lc 'echo x > /etc/y'", "echo x > /etc/y"),
        ("touch /etc/x", "touch /etc/x"),
        ("/bin/sh -lc 'echo '\\''x'", "echo 'x"),
        ("grep -c 'a b'", "grep -c 'a b'"),
    ] {
        assert_eq!(command_as_written(&json!(command)).unwrap(), written);
    }
}

/// Node and Go spell it small, and the network's refusal is not a file's.
#[test]
fn how_a_language_words_it_decides_nothing_else() {
    let mut session = Session::new();
    let node = "Error: EROFS: read-only file system, open '/etc/x'";
    assert!(said(&session.command("s1", "failed", node)).1.is_some());
    session.start();
    session.command("exec-1", "failed", DENIED);
    session.script("c1", "", node);
    assert!(said(&session.usage()).1.is_some());
    if cfg!(target_os = "linux") {
        session.start();
        session.command("exec-2", "failed", DENIED);
        session.script("c2", "", "listen EPERM: operation not permitted 0.0.0.0");
        assert!(session.usage().is_empty());
    }
}

#[test]
fn a_script_that_does_not_say_what_a_command_printed_leaves_the_guess() {
    let mut session = Session::new();
    session.command("exec-1", "failed", DENIED);
    session.script("c1", "", "exit 1");
    assert_eq!(said(&session.usage()).1, None);
}

#[test]
fn a_refusal_a_script_prints_as_json_counts() {
    let mut session = Session::new();
    session.script("c1", "", &json!([OUTSIDE, {"ok": true}]).to_string());
    assert!(said(&session.usage()).1.is_some());
}

#[test]
fn a_script_that_goes_on_is_waited_for() {
    let mut session = Session::new();
    session.command("exec-1", "failed", DENIED);
    session.row(json!({"type":"custom_tool_call","call_id":"c1","name":"exec","input":""}));
    session.row(json!({"type":"custom_tool_call_output","call_id":"c1",
        "output":"Script running with cell ID 1\nWall time 1 seconds\nOutput:\n"}));
    assert!(session.usage().is_empty());
    session.row(
        json!({"type":"function_call","call_id":"w1","name":"wait","arguments":"{\"cell_id\":\"1\"}"}),
    );
    session.row(json!({"type":"function_call_output","call_id":"w1",
        "output":"Script completed\nOutput:\ntouch: '/etc/x': Read-only file system\n"}));
    let (decision, holds) = said(&session.usage());
    assert_eq!(decision["tool_use_id"], "exec-1");
    assert!(holds.is_some());
}

#[test]
fn a_script_that_goes_on_may_have_said_it_already() {
    let mut session = Session::new();
    session.command("exec-1", "failed", DENIED);
    session.row(json!({"type":"custom_tool_call","call_id":"c1","name":"exec","input":""}));
    session.row(
        json!({"type":"custom_tool_call_output","call_id":"c1","output":
        "Script running with cell ID 1\nOutput:\ntouch: '/etc/x': Read-only file system\n"}),
    );
    assert!(said(&session.usage()).1.is_some());
    session.row(json!({"type":"function_call","call_id":"w1","name":"wait","arguments":"{}"}));
    session.row(json!({"type":"function_call_output","call_id":"w1",
        "output":"Script completed\nOutput:\nsandbox built\n"}));
    assert!(session.end().is_empty());
}

/// The file of a resumed thread is learned after the thread itself.
#[test]
fn what_a_resumed_rollout_holds_already_is_not_told_again() {
    let mut old = Session::new();
    old.edit("old");
    let path = old.refusals.rollout.path.clone().unwrap();
    let mut refusals = Refusals::default();
    let mut follow = |frame: Value| {
        refusals
            .follow(&frame, Some("t"), CodexAccess::Workspace)
            .before
    };
    follow(json!({"id":1,"result":{}}));
    follow(json!({"id":2,"result":{"thread":{"id":"t","path":path}}}));
    let usage = json!({"method":"thread/tokenUsage/updated","params":{"threadId":"t"}});
    assert!(follow(usage.clone()).is_empty());
    old.edit("new");
    assert_eq!(said(&follow(usage)).0["request_id"], "new");
}
