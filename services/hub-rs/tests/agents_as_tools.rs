#![cfg(unix)]
//! `workspacer mcp` from end to end: the real binary over stdio, a real
//! background hub, and the fake Claude CLI (no model calls).
use super::background_agents::Machine;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

/// A caller: the client's end of one `workspacer mcp`.
struct Caller {
    child: Child,
    input: Option<ChildStdin>,
    lines: mpsc::Receiver<Value>,
    /// Messages read while looking for another.
    kept: Vec<Value>,
    last: u64,
}
impl Caller {
    fn new(machine: &Machine, more: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_workspacer-rust"));
        machine.environment(&mut command);
        let mut child = command
            .current_dir(machine.path("project"))
            .envs(more.iter().copied())
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let value = serde_json::from_str(&line)
                    .unwrap_or_else(|_| panic!("not the protocol's: {line}"));
                if send.send(value).is_err() {
                    return;
                }
            }
        });
        let mut caller = Self {
            input: child.stdin.take(),
            child,
            lines,
            kept: Vec::new(),
            last: 0,
        };
        let hello = caller.ask(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        );
        caller.answer(hello);
        caller.write(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        caller
    }
    fn write(&mut self, message: Value) {
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
    }
    fn ask(&mut self, method: &str, params: Value) -> u64 {
        self.last += 1;
        self.write(json!({"jsonrpc":"2.0","id":self.last,"method":method,"params":params}));
        self.last
    }
    fn begin(&mut self, tool: &str, arguments: Value) -> u64 {
        let token = self.last + 1;
        self.ask(
            "tools/call",
            json!({"name":tool,"arguments":arguments,"_meta":{"progressToken":token}}),
        )
    }
    #[track_caller]
    fn find(&mut self, is: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            if let Some(at) = self.kept.iter().position(&is) {
                return self.kept.remove(at);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let message = self.lines.recv_timeout(left).expect("an answer in time");
            self.kept.push(message);
        }
    }
    #[track_caller]
    fn answer(&mut self, id: u64) -> Value {
        self.find(|message| message["id"] == id)
    }
    /// The text of a tool's answer, and whether it failed.
    #[track_caller]
    fn end(&mut self, id: u64) -> (String, bool) {
        let result = self.answer(id)["result"].take();
        let text = result["content"][0]["text"].as_str();
        (text.expect("text").to_owned(), result["isError"] == true)
    }
    #[track_caller]
    fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let id = self.begin(tool, arguments);
        self.end(id)
    }
    #[track_caller]
    fn says(&mut self, tool: &str, arguments: Value, text: &str) -> String {
        let (said, failed) = self.call(tool, arguments);
        assert!(!failed && said.contains(text), "{failed} {said}");
        said
    }
    fn tools(&mut self) -> Vec<String> {
        let id = self.ask("tools/list", json!({}));
        let tools = self.answer(id)["result"]["tools"].take();
        let tools = tools.as_array().unwrap().iter();
        tools
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }
    /// The caller goes away, as when its window is closed.
    fn leave(mut self) {
        drop(self.input.take());
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "it outlives its caller");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
impl Drop for Caller {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
/// The id in "Started 3f2a91c0. …" and "[Agent 3f2a91c0 finished]".
fn id_in(said: &str) -> String {
    let words: Vec<&str> = said.split_whitespace().collect();
    let at = words
        .iter()
        .rposition(|word| matches!(*word, "Started" | "[Agent"));
    words[at.unwrap() + 1].trim_matches('.').to_owned()
}

#[test]
fn another_agent_is_a_tool() {
    let machine = Machine::new();
    machine.serve().is(0);
    let mut caller = Caller::new(&machine, &[]);
    assert_eq!(
        caller.tools(),
        ["start", "send", "wait", "list", "read", "stop"]
    );

    // A call stays open until the reply, and says that it goes on.
    let slow = caller.begin("start", json!({"prompt":"slow one","name":"Slow"}));
    let news = caller.find(|message| message["method"] == "notifications/progress");
    assert_eq!(news["params"]["progressToken"], slow);
    let (said, failed) = caller.end(slow);
    assert!(!failed && said.starts_with("echo: slow one\n"), "{said}");
    let id = id_in(&said);
    // An ordinary session, with the hub's own default permissions.
    let rows = machine.cli(&["ps", "--json"]).is(0).json();
    let row = &rows[0];
    assert_eq!(
        (&row["shortId"], &row["label"]),
        (&json!(id), &json!("Slow"))
    );
    assert_eq!(row["settings"]["permissionMode"], "default");
    caller.says("list", json!({}), &id);
    caller.says("send", json!({"id":id,"message":"again"}), "echo: again\n");
    caller.says("read", json!({"id":"slow"}), "echo: again\n");
    let whole = caller.says("read", json!({"id":id,"transcript":true}), "> slow one");
    assert!(whole.contains("echo: again"), "{whole}");

    // The answer is to the message sent, though another came right after it.
    let ours = caller.begin("send", json!({"id":id,"message":"slow two"}));
    std::thread::sleep(Duration::from_millis(500));
    machine.cli(&["send", &id, "news"]).is(0);
    let (said, _) = caller.end(ours);
    assert!(said.starts_with("echo: slow two\n"), "{said}");
    machine.cli(&["wait", &id]).is(0);
    // So it is when the waiting starts later.
    caller.says(
        "send",
        json!({"id":id,"message":"slow three","wait":false}),
        "Sent to",
    );
    let said = caller.says("wait", json!({"id":id}), "echo: slow three\n");
    assert!(!said.contains("news"), "{said}");

    // The end of one wait does not forget what was sent during it.
    let first = caller.begin("send", json!({"id":id,"message":"slow four"}));
    std::thread::sleep(Duration::from_millis(500));
    caller.says(
        "send",
        json!({"id":id,"message":"slow five","wait":false}),
        "Sent to",
    );
    let (said, _) = caller.end(first);
    assert!(said.starts_with("echo: slow four\n"), "{said}");
    // Three at once cannot be told apart, so let this one be answered.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !caller
        .call("read", json!({"id":id}))
        .0
        .contains("echo: slow five")
    {
        assert!(Instant::now() < deadline, "no answer");
        std::thread::sleep(Duration::from_millis(100));
    }
    machine.cli(&["wait", &id]).is(0);
    machine.cli(&["send", &id, "--wait", "news"]).is(0);
    let said = caller.says("wait", json!({"id":id}), "echo: slow five\n");
    assert!(!said.contains("news"), "{said}");

    // An approval is the user's: it is reported once, then waited out.
    let said = caller.says(
        "start",
        json!({"prompt":"approve it","name":"ship"}),
        "Bash: make release",
    );
    assert!(said.contains("Only the user"), "{said}");
    let (said, failed) = caller.call("send", json!({"id":"ship","message":"yes, go on"}));
    assert!(failed && said.starts_with("Not sent"), "{said}");
    caller.says("list", json!({}), "needs approval");
    let waiting = caller.begin("wait", json!({"id":"ship"}));
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(machine.state("ship"), "needs-approval");
    machine.cli(&["approve", "ship"]).is(0);
    let (said, failed) = caller.end(waiting);
    assert!(!failed && said.contains("\"allow\""), "{said}");
    let said = caller.says("start", json!({"prompt":"ask me","name":"poll"}), "2. Blue");
    assert!(said.contains("asks the user"), "{said}");

    // Failures say why.
    let (said, failed) = caller.call("start", json!({"prompt":"fail now"}));
    assert!(failed && said.contains("on holiday"), "{said}");
    for (tool, arguments, why) in [
        ("start", json!({"prompt":" "}), "empty"),
        (
            "start",
            json!({"prompt":"x","permission":"full"}),
            "unknown field",
        ),
        (
            "start",
            json!({"prompt":"x","cwd":"/no/such"}),
            "not a directory",
        ),
        ("read", json!({"id":"nobody"}), "no agent called"),
    ] {
        let (said, failed) = caller.call(tool, arguments);
        assert!(failed && said.contains(why), "{said}");
    }

    // The caller stops waiting, or goes: the agent runs on, and another
    // caller has its result by id.
    caller.says(
        "start",
        json!({"prompt":"hang","name":"busy","wait":false}),
        "Started",
    );
    let waiting = caller.begin("wait", json!({"id":"busy"}));
    caller.write(
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":waiting}}),
    );
    caller.begin("wait", json!({"id":"busy"}));
    caller.leave();
    assert_eq!(machine.state("busy"), "working");
    let mut other = Caller::new(&machine, &[]);
    other.says("read", json!({"id":id}), "echo: news");
    other.says("wait", json!({"id":id}), "echo: news");
    other.says("stop", json!({"id":"busy"}), "stopped");
    assert_eq!(machine.state("busy"), "ended");
    other.leave();

    // Inside a session its own tools do this: there are none here, whether
    // or not the session's credential is at hand.
    let mut inside = Caller::new(&machine, &[("WORKSPACER_SESSION_ID", "some-session")]);
    assert!(inside.tools().is_empty());
    let refused = inside.ask(
        "tools/call",
        json!({"name":"start","arguments":{"prompt":"x"}}),
    );
    assert!(inside.answer(refused)["error"].is_object());
}

/// Clients that write down what they are asked, in place of the real ones.
const CLAUDE: &str = r#"#!/bin/sh
echo "$*" >> "$HOME/claude.log"
case "$2" in
  add-json)
    [ -e "$HOME/there" ] && { echo 'MCP server it already exists in user config' >&2; exit 1; }
    [ -e "$HOME/full" ] && { echo 'no space' >&2; exit 1; }
    : > "$HOME/there" ;;
  remove) /bin/rm "$HOME/there" 2>/dev/null || { echo 'No MCP server named "it" in user scope' >&2; exit 1; } ;;
esac
"#;
const CODEX: &str = r#"#!/bin/sh
echo "$*" >> "$HOME/codex.log"
[ "$1" = app-server ] || { echo "No MCP server named 'it' found."; exit 0; }
while read -r line; do
  echo "$line" >> "$HOME/codex.log"
  case "$line" in
    *'"id":1'*) echo '{"id":1,"result":{}}' ;;
    *'"id":2'*) /bin/cat "$HOME/codex-says"; echo ;;
  esac
done
"#;

#[test]
fn it_is_added_to_the_users_clients_by_their_own_commands() {
    use std::os::unix::fs::PermissionsExt;
    let machine = Machine::new();
    let home = |name: &str| machine.path("home").join(name);
    let bin = |name: &str| machine.path("bin").join(name);
    let put = |name: &str, script: &str| {
        std::fs::write(bin(name), script).unwrap();
        std::fs::set_permissions(bin(name), std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    // Only what the test put there is on the PATH, never the real clients.
    let run = |args: &[&str], session: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_workspacer-rust"));
        machine.environment(&mut command);
        command.env("PATH", machine.path("bin")).args(args);
        command.envs(session.map(|id| ("WORKSPACER_SESSION_ID", id)));
        let ran = command.output().unwrap();
        let said = [ran.stdout, ran.stderr].map(|said| String::from_utf8(said).unwrap());
        (ran.status.code().unwrap(), said.concat())
    };
    let is = |args: &[&str], code: i32, lines: &[&str]| {
        let (ended, said) = run(args, None);
        assert_eq!(ended, code, "{said}");
        for line in lines {
            assert!(said.contains(line), "no {line:?} in {said}");
        }
    };
    std::fs::remove_file(bin("claude")).unwrap();
    is(&["mcp", "install"], 1, &["neither Claude Code nor Codex"]);

    put("claude", CLAUDE);
    let skipped = "Codex: not found on your PATH, skipped";
    is(&["mcp", "install"], 0, &["Claude Code: added", skipped]);
    // Again, now for both: it replaces its own entry.
    put("codex", CODEX);
    std::fs::write(home("codex-says"), r#"{"id":2,"result":{"status":"ok"}}"#).unwrap();
    let both = ["Claude Code: added", "Codex: added"];
    is(&["mcp", "install"], 0, &both);
    let claude = std::fs::read_to_string(home("claude.log")).unwrap();
    let asked: Vec<&str> = claude.lines().collect();
    // Refused as there already, removed, and added again.
    assert_eq!(asked.len(), 4);
    assert_eq!(asked[2], "mcp remove --scope user workspacer-agents");
    let entry = asked[3]
        .strip_prefix("mcp add-json --scope user workspacer-agents ")
        .unwrap_or_else(|| panic!("{claude}"));
    let entry: Value = serde_json::from_str(entry).unwrap();
    let program = std::path::Path::new(entry["command"].as_str().unwrap());
    assert!(program.is_absolute() && program.is_file(), "{entry}");
    assert_eq!(entry["args"], json!(["mcp"]));
    assert_eq!(entry["timeout"], 86_400_000);
    let codex = std::fs::read_to_string(home("codex.log")).unwrap();
    let write = codex
        .lines()
        .find(|line| line.contains("config/value/write"));
    let write: Value = serde_json::from_str(write.unwrap()).unwrap();
    assert_eq!(write["params"]["keyPath"], "mcp_servers.workspacer-agents");
    let entry = &write["params"]["value"];
    assert_eq!(entry["tool_timeout_sec"], 86_400);
    // Without it a session's Codex would look like one outside.
    let passed = entry["env_vars"].as_array().unwrap();
    assert!(passed.contains(&json!("WORKSPACER_SESSION_ID")), "{entry}");

    // One that fails is named, and does not stop the other.
    let refusal = r#"{"id":2,"error":{"message":"read-only file"}}"#;
    std::fs::write(home("codex-says"), refusal).unwrap();
    let one = ["Codex: read-only file", "Claude Code: added"];
    is(&["mcp", "install"], 1, &one);

    // Neither from a session, nor with a credential to store.
    let config = machine.path("config");
    let config = config.to_str().unwrap();
    for args in [
        &["mcp", "install"][..],
        &["--config-dir", config, "mcp", "remove"],
    ] {
        let (code, said) = run(args, Some("some-session"));
        assert!(code == 1 && said.contains("agent's session"), "{said}");
    }
    is(&["--token", "x", "mcp", "install"], 2, &["credential"]);

    let gone = ["Claude Code: removed", "Codex: not there"];
    is(&["mcp", "remove"], 0, &gone);
    is(&["mcp", "remove"], 0, &["Claude Code: not there"]);

    // One lost on the way is said to be.
    is(&["mcp", "install"], 1, &["Claude Code: added"]);
    std::fs::write(home("full"), "").unwrap();
    let lost = "the old entry is removed, and no new one added: no space";
    is(&["mcp", "install"], 1, &[lost]);
}
