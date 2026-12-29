//! Ask a running session one question without interrupting it: a read-only,
//! one-shot fork of its conversation (`lookout.askFork`, Juno's `ask_fork`).
//!
//! The fork is a second CLI started with the session's OWN launch
//! configuration (the driver hands over its live one, [`live_config`]) plus
//! `--resume <session> --fork-session --no-session-persistence`. Everything
//! the provider's prompt cache keys on (model, effort, tools, system prompt,
//! history) is therefore the same as the session's own next request, so the
//! fork reads the session's cache instead of paying for its context again
//! (observed on CLI 2.1.357, mid-turn: 161,471 tokens read, 482 written).
//!
//! That is also why it is held read-only by REFUSING calls rather than by
//! removing tools: a different tool list is a different prompt, and misses
//! the cache. Two independent locks:
//!
//! 1. a `PreToolUse` hook registered over the control protocol, which runs
//!    before any permission rule and still runs under `disableAllHooks`
//!    (observed on CLI 2.1.357); everything but [`READ_ONLY_TOOLS`] is
//!    denied, and the question is not sent until the CLI accepted the hook;
//! 2. `--permission-mode dontAsk`, never the session's own mode (a bypass is
//!    dropped), so what no rule allows is refused by the CLI itself.
//!
//! If a refused tool nevertheless reports success, the fork is killed and
//! the ask fails.
//!
//! The fork is not a session: it writes no transcript, its hooks are dropped
//! ([`SessionStore::mark_heartbeat`]) and the session it copies is not told.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use anyhow::{bail, Context};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use super::*;
use crate::session::SessionStore;

/// The tools a fork may use. Everything else is refused, MCP tools and
/// unknown ones included.
pub const READ_ONLY_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];
/// Model requests one ask may take: each re-reads the whole context.
const MAX_TURNS: u32 = 8;
/// Start, answer and exit, at most.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(180);
/// The longest question taken (bytes).
pub const MAX_QUESTION: usize = 16 * 1024;
const HOOK: &str = "workspacer-read-only";
const INITIALIZE: &str = "ask-initialize";
const REFUSED: &str =
    "This is a read-only copy of the session: it may only Read, Grep and Glob. Answer from what you know.";

/// Tokens as the provider billed them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskUsage {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
}

/// One request's prompt, as the provider billed it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prompt {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl AskUsage {
    pub(crate) fn of(usage: &Value) -> Self {
        let get = |key: &str| usage[key].as_u64().unwrap_or(0);
        Self {
            input_tokens: get("input_tokens"),
            cache_read_tokens: get("cache_read_input_tokens"),
            cache_write_tokens: get("cache_creation_input_tokens"),
            output_tokens: get("output_tokens"),
        }
    }
}

/// What a fork answered, and what asking cost.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub answer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The first request's prompt: whether the session's cache was reused.
    pub first_request: Prompt,
    /// Every request of the ask.
    pub usage: AskUsage,
    pub requests: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Tools it used, and tools it was refused.
    pub tools_used: BTreeSet<String>,
    pub tools_refused: BTreeSet<String>,
    pub duration_ms: u64,
}

/// `cfg` with the model and effort switched to since the launch: what the
/// session's next request really runs with.
pub(super) fn live_config(cfg: &SpawnConfig, protocol: &CliProtocol) -> SpawnConfig {
    let mut live = cfg.clone();
    if let Some(model) = &protocol.live_model {
        live.model = Some(model.clone());
    }
    if let Some(effort) = &protocol.live_effort {
        live.effort = Some(effort.clone());
    }
    live
}

/// The launch of the fork `id` of the session `source` describes.
pub(super) fn fork_config(source: SpawnConfig, id: &str) -> SpawnConfig {
    let mut extra: Vec<String> = [
        "--no-session-persistence",
        "--max-turns",
        &MAX_TURNS.to_string(),
    ]
    .map(str::to_owned)
    .to_vec();
    // Nobody types into the fork: a suggestion would only cost.
    extra.extend(without_access(&without_suggestions(&source.extra_args)));
    let mut env = source.env;
    env.insert(FILE_CHECKPOINTING_ENV.into(), "false".into());
    SpawnConfig {
        resume: Some(source.session_id),
        session_id: id.to_owned(),
        fork_session: true,
        resume_at: None,
        permission_mode: Some("dontAsk".into()),
        yolo: false,
        extra_args: extra,
        env,
        ..source
    }
}

/// `args` without the flags that would widen access or change the mode.
fn without_access(args: &[String]) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dangerously-skip-permissions" | "--allow-dangerously-skip-permissions" => {}
            "--permission-mode" => {
                let _ = args.next_if(|next| !next.starts_with("--"));
            }
            _ if arg.starts_with("--permission-mode=") => {}
            _ => kept.push(arg.clone()),
        }
    }
    kept
}

/// The question as the fork reads it. Of a turn still running, the CLI closes
/// the copy: calls without results are reported as interrupted, and a "No
/// response requested." reply is added. Unless told, the fork takes the work
/// for cut short (both observed live).
fn framed(question: &str) -> String {
    format!(
        "[Workspacer: a question about this session]\n\
         You are a read-only copy of this session, made a moment ago to answer one question from the user's assistant. \
         The original session is not affected, never sees this, and carries on by itself.\n\
         - If the last turn above is unfinished, the original is still working on it. A tool call above with no result, or one reported as interrupted, was NOT interrupted there: it is still running, or has finished since. You cannot see how it went; say so. A closing \"No response requested.\" was added by the copying too: the turn did not end there.\n\
         - Answer from the conversation above, briefly and directly. Keep apart what was decided or observed, what you are inferring now, and what you do not know.\n\
         - Files may have changed since you last read them, by the original too. You may use Read, Grep and Glob, only when the answer needs a file as it is now. Every other tool is refused; do not try them.\n\
         - Do not continue the work, and do not promise to.\n\n\
         Question:\n{question}"
    )
}

fn allowed(tool: &str) -> bool {
    READ_ONLY_TOOLS.contains(&tool)
}

/// The answer to a control request the CLI sends a fork: the hook and any
/// permission prompt refuse all but the read-only tools.
fn control_answer(value: &Value) -> Value {
    let id = &value["request_id"];
    let request = &value["request"];
    match request["subtype"].as_str().unwrap_or("") {
        "hook_callback" => {
            let tool = request["input"]["tool_name"].as_str().unwrap_or("");
            if allowed(tool) {
                control_success(id, json!({}))
            } else {
                control_success(
                    id,
                    json!({ "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "deny",
                        "permissionDecisionReason": REFUSED,
                    }}),
                )
            }
        }
        "can_use_tool" => control_success(id, json!({ "behavior": "deny", "message": REFUSED })),
        other => control_error(id, &format!("unsupported request: {other}")),
    }
}

/// What the fork's stdout said so far.
#[derive(Default)]
struct Heard {
    /// Usage per model request: the CLI repeats it on each content block.
    requests: Vec<(String, AskUsage)>,
    /// Tool calls in flight, by id.
    calls: HashMap<String, String>,
    used: BTreeSet<String>,
    refused: BTreeSet<String>,
    model: Option<String>,
}

impl Heard {
    fn assistant(&mut self, message: &Value) {
        let id = message["id"].as_str().unwrap_or("").to_owned();
        let usage = AskUsage::of(&message["usage"]);
        match self.requests.iter_mut().find(|(seen, _)| *seen == id) {
            Some((_, seen)) => *seen = usage,
            None => self.requests.push((id, usage)),
        }
        if let Some(model) = message["model"].as_str() {
            self.model = Some(model.to_owned());
        }
        for block in message["content"].as_array().into_iter().flatten() {
            if block["type"] == "tool_use" {
                let tool = block["name"].as_str().unwrap_or("").to_owned();
                if allowed(&tool) {
                    self.used.insert(tool.clone());
                } else {
                    self.refused.insert(tool.clone());
                }
                if let Some(id) = block["id"].as_str() {
                    self.calls.insert(id.to_owned(), tool);
                }
            }
        }
    }

    /// The tool that ran although it is refused, if one did.
    fn ran_anyway(&mut self, message: &Value) -> Option<String> {
        message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "tool_result" && block["is_error"] != true)
            .filter_map(|block| self.calls.remove(block["tool_use_id"].as_str()?))
            .find(|tool| !allowed(tool))
    }
}

/// What a CLI resuming the conversation in `transcript` starts its
/// `total_cost_usd` from: the last total saved there (written as a CLI exits),
/// else nothing. `None` when the transcript cannot be read.
fn saved_cost(transcript: &std::path::Path) -> Option<f64> {
    use std::io::BufRead;
    let mut saved = 0.0;
    for line in std::io::BufReader::new(std::fs::File::open(transcript).ok()?).split(b'\n') {
        let line = line.ok()?;
        if !line.starts_with(b"{\"type\":\"cost-state\"") {
            continue;
        }
        if let Ok(row) = serde_json::from_slice::<Value>(&line) {
            saved = row["totalCostUSD"].as_f64()?;
        }
    }
    Some(saved)
}

/// Fork the session `source` describes (see [`live_config`]), ask the fork
/// `question` and return its answer. Nothing of the fork is left behind.
/// `transcript` is the session's own, to tell the fork's cost from what the
/// session had already spent; without it the cost is left out.
pub async fn ask(
    store: &SessionStore,
    source: SpawnConfig,
    transcript: Option<std::path::PathBuf>,
    question: &str,
    limit: Duration,
) -> anyhow::Result<Answer> {
    /// Stops dropping the fork's hooks once it is gone, however it goes.
    struct Unlisted<'a>(&'a SessionStore, String);
    impl Drop for Unlisted<'_> {
        fn drop(&mut self) {
            self.0.unmark_heartbeat(&self.1);
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    store.mark_heartbeat(&id);
    let _unlisted = Unlisted(store, id.clone());
    let started = std::time::Instant::now();
    let cfg = fork_config(source, &id);
    let spent = match transcript {
        Some(path) => tokio::task::spawn_blocking(move || saved_cost(&path)).await?,
        None => None,
    };
    let mut group = spawn_cli_as(&cfg, None).await?;
    let outcome = tokio::time::timeout(limit, converse(&mut group, question)).await;
    group.shutdown(Duration::from_secs(2)).await;
    let mut answer =
        outcome.map_err(|_| anyhow::anyhow!("no answer within {} seconds", limit.as_secs()))??;
    answer.cost_usd = answer
        .cost_usd
        .zip(spent)
        .map(|(total, spent)| total - spent)
        .filter(|cost| *cost >= 0.0);
    answer.duration_ms = started.elapsed().as_millis() as u64;
    Ok(answer)
}

async fn converse(
    group: &mut crate::agent_shim::AgentProcess,
    question: &str,
) -> anyhow::Result<Answer> {
    let io = group.take_io().context("the fork has no pipes")?;
    let mut stdin = io.stdin;
    let mut lines = BufReader::new(io.stdout).lines();
    // Drained as it comes, so a chatty CLI never blocks on it; its end says
    // why a CLI that gave no answer gave none.
    let stderr = io.stderr.map(|mut stderr| {
        tokio::spawn(async move {
            let (mut tail, mut buffer) = (Vec::new(), [0u8; 4096]);
            while let Ok(read @ 1..) = stderr.read(&mut buffer).await {
                tail.extend_from_slice(&buffer[..read]);
                let excess = tail.len().saturating_sub(600);
                tail.drain(..excess);
            }
            String::from_utf8_lossy(&tail).trim().to_owned()
        })
    });
    let mut say = async |value: Value| -> anyhow::Result<()> {
        stdin.write_all(format!("{value}\n").as_bytes()).await?;
        Ok(stdin.flush().await?)
    };
    say(json!({
        "type": "control_request",
        "request_id": INITIALIZE,
        "request": {
            "subtype": "initialize",
            "hooks": { "PreToolUse": [{ "hookCallbackIds": [HOOK] }] },
        },
    }))
    .await
    .context("the fork did not start")?;
    let mut heard = Heard::default();
    while let Some(line) = lines.next_line().await? {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match value["type"].as_str().unwrap_or("") {
            "control_response" if value["response"]["request_id"] == INITIALIZE => {
                // Only now is it held read-only.
                if value["response"]["subtype"] != "success" {
                    bail!("this Claude Code version cannot hold a fork read-only");
                }
                say(json!({
                    "type": "user",
                    "message": { "role": "user", "content": framed(question) },
                }))
                .await?;
            }
            "control_request" => say(control_answer(&value)).await?,
            "assistant" => heard.assistant(&value["message"]),
            "user" => {
                if let Some(tool) = heard.ran_anyway(&value["message"]) {
                    bail!("the fork ran {tool} although it is read-only; it was stopped");
                }
            }
            "result" => {
                let text = value["result"].as_str().unwrap_or("").trim();
                if value["is_error"] == true || value["subtype"] != "success" || text.is_empty() {
                    let why = if text.is_empty() {
                        value["subtype"].as_str().unwrap_or("unknown")
                    } else {
                        text
                    };
                    bail!("the fork gave no answer ({why})");
                }
                return Ok(Answer {
                    answer: text.to_owned(),
                    first_request: heard
                        .requests
                        .first()
                        .map(|(_, usage)| Prompt {
                            input_tokens: usage.input_tokens,
                            cache_read_tokens: usage.cache_read_tokens,
                            cache_write_tokens: usage.cache_write_tokens,
                        })
                        .unwrap_or_default(),
                    usage: AskUsage::of(&value["usage"]),
                    requests: heard.requests.len(),
                    cost_usd: value["total_cost_usd"].as_f64(),
                    model: heard.model,
                    tools_used: heard.used,
                    tools_refused: heard.refused,
                    duration_ms: 0,
                });
            }
            _ => {}
        }
    }
    let said = match stderr {
        Some(stderr) => tokio::time::timeout(Duration::from_secs(1), stderr)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default(),
        None => String::new(),
    };
    bail!("the fork exited without an answer: {said}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(extra: &[&str]) -> SpawnConfig {
        SpawnConfig {
            session_id: "source".into(),
            cwd: "/w".into(),
            bin: "claude".into(),
            model: Some("opus".into()),
            effort: Some("high".into()),
            permission_mode: Some("bypassPermissions".into()),
            resume: Some("older".into()),
            fork_session: false,
            resume_at: Some("entry".into()),
            extra_args: extra.iter().map(|a| a.to_string()).collect(),
            env: HashMap::from([("CLAUDE_CONFIG_DIR".to_string(), "/acc".to_string())]),
            yolo: true,
            facade: crate::providers::Facade {
                mcp_url: Some("http://127.0.0.1:1/mcp?t=x".into()),
                instructions: Some("You are the fleet manager.".into()),
            },
            outside: None,
        }
    }

    /// The fork's argv is the session's but for the resume, the access and
    /// the two one-shot flags: model, effort, MCP and system prompt (what
    /// the prompt cache keys on) are the same.
    #[test]
    fn a_fork_launches_as_its_session_but_never_with_its_access() {
        let extra = [
            "--dangerously-skip-permissions",
            "--permission-mode",
            "bypassPermissions",
            "--permission-mode=plan",
            "--append-system-prompt",
            "House rules.",
            "--allowedTools",
            "Bash",
        ];
        let cfg = fork_config(source(&extra), "fork");
        assert_eq!(cfg.env["CLAUDE_CONFIG_DIR"], "/acc");
        assert_eq!(cfg.env[FILE_CHECKPOINTING_ENV], "false");
        let argv = build_argv(&cfg);
        let line = argv.join(" ");
        for kept in [
            "--resume source --fork-session --session-id fork --model opus --effort high --permission-mode dontAsk",
            "http://127.0.0.1:1/mcp?t=x",
            "--no-session-persistence --max-turns 8 --allowedTools Bash",
            "--append-system-prompt House rules.\n\nYou are the fleet manager.",
        ] {
            assert!(line.contains(kept), "{kept}: {line}");
        }
        for gone in [
            "skip-permissions",
            "bypassPermissions",
            "plan",
            "--resume-session-at",
            "older",
        ] {
            assert!(!line.contains(gone), "{gone}: {line}");
        }
        let own = build_argv(&source(&extra));
        let prompt = |argv: &[String]| {
            let at = argv.iter().position(|a| a == "--append-system-prompt");
            argv[at.unwrap() + 1].clone()
        };
        assert_eq!(prompt(&own), prompt(&argv));
    }

    #[test]
    fn a_live_switch_outranks_the_launch() {
        let mut protocol = CliProtocol::default();
        let same = live_config(&source(&[]), &protocol);
        assert_eq!(same.model.as_deref(), Some("opus"));
        protocol.live_model = Some("sonnet".into());
        protocol.live_effort = Some("low".into());
        let live = live_config(&source(&[]), &protocol);
        assert_eq!(live.model.as_deref(), Some("sonnet"));
        assert_eq!(live.effort.as_deref(), Some("low"));
    }

    #[test]
    fn only_the_reading_tools_pass_either_lock() {
        let hook = |tool: &str| {
            control_answer(&json!({ "request_id": "r", "request": {
                "subtype": "hook_callback", "input": { "tool_name": tool } } }))
        };
        for tool in READ_ONLY_TOOLS {
            assert_eq!(hook(tool)["response"]["response"], json!({}), "{tool}");
        }
        for tool in [
            "Bash",
            "Write",
            "Edit",
            "NotebookEdit",
            "Task",
            "mcp__workspacer__send_message",
            "read",
            "",
        ] {
            assert_eq!(
                hook(tool)["response"]["response"]["hookSpecificOutput"]["permissionDecision"],
                "deny",
                "{tool}"
            );
        }
        let asked = control_answer(&json!({ "request_id": "r", "request": {
            "subtype": "can_use_tool", "tool_name": "Read" } }));
        assert_eq!(asked["response"]["response"]["behavior"], "deny");
        let other = control_answer(&json!({ "request_id": "r", "request": {
            "subtype": "elicitation" } }));
        assert_eq!(other["response"]["subtype"], "error");
    }

    /// A stand-in CLI: `body` runs for every stdin line, in `$line`.
    #[cfg(unix)]
    fn stub(dir: &std::path::Path, body: &str) -> SpawnConfig {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("claude");
        std::fs::write(
            &bin,
            format!("#!/bin/sh\nwhile IFS= read -r line; do\nprintf '%s\\n' \"$line\" >> stdin.log\n{body}\ndone\n"),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        SpawnConfig {
            cwd: dir.to_string_lossy().into(),
            bin: bin.to_string_lossy().into(),
            ..source(&[])
        }
    }

    #[cfg(unix)]
    const ACCEPTS: &str = r#"case "$line" in *'"subtype":"initialize"'*)
  printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ask-initialize","response":{}}}';; esac"#;

    /// The whole exchange over real pipes: the question waits for the lock,
    /// a write is refused, and the first request's cache use is reported.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_ask_answers_and_leaves_no_session() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = stub(
            dir.path(),
            &format!(
                r#"{ACCEPTS}
case "$line" in
*'"type":"user"'*)
  printf '%s\n' '{{"type":"assistant","message":{{"id":"m1","model":"opus-x","usage":{{"input_tokens":2,"cache_read_input_tokens":1000,"cache_creation_input_tokens":5,"output_tokens":1}},"content":[{{"type":"tool_use","id":"t1","name":"Write","input":{{}}}}]}}}}'
  printf '%s\n' '{{"type":"control_request","request_id":"h1","request":{{"subtype":"hook_callback","callback_id":"workspacer-read-only","input":{{"tool_name":"Write"}}}}}}';;
*'"permissionDecision":"deny"'*)
  printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t1","is_error":true}}]}}}}'
  printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"Because of X.","total_cost_usd":1.78,"usage":{{"input_tokens":4,"cache_read_input_tokens":2005,"cache_creation_input_tokens":9,"output_tokens":7}}}}';;
esac"#
            ),
        );
        // The session had spent $1.50 (then $1.75) before: not the fork's.
        let transcript = dir.path().join("source.jsonl");
        std::fs::write(
            &transcript,
            "{\"type\":\"cost-state\",\"totalCostUSD\":1.5}\n{\"type\":\"user\"}\n{\"type\":\"cost-state\",\"totalCostUSD\":1.75}\n",
        )
        .unwrap();
        let store = SessionStore::new();
        let answer = ask(
            &store,
            cfg,
            Some(transcript),
            "why X?",
            Duration::from_secs(20),
        )
        .await
        .unwrap();
        assert_eq!(answer.answer, "Because of X.");
        assert_eq!(answer.first_request.cache_read_tokens, 1000);
        assert_eq!(answer.usage.cache_read_tokens, 2005);
        assert_eq!(answer.requests, 1);
        assert!((answer.cost_usd.unwrap() - 0.03).abs() < 1e-9);
        assert!(answer.tools_refused.contains("Write") && answer.tools_used.is_empty());
        let said = std::fs::read_to_string(dir.path().join("stdin.log")).unwrap();
        let said: Vec<&str> = said.lines().collect();
        assert!(said[0].contains("PreToolUse"), "the lock goes first");
        assert!(said[1].contains("why X?") && said[1].contains("NOT interrupted"));
        assert!(store.list().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_fork_that_cannot_be_held_read_only_is_never_asked() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = stub(
            dir.path(),
            r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"ask-initialize","error":"no"}}'"#,
        );
        let error = ask(
            &SessionStore::new(),
            cfg,
            None,
            "why?",
            Duration::from_secs(20),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("read-only"), "{error}");
        let said = std::fs::read_to_string(dir.path().join("stdin.log")).unwrap();
        assert!(!said.contains("why?"), "{said}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_tool_that_ran_anyway_fails_the_ask() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = stub(
            dir.path(),
            &format!(
                r#"{ACCEPTS}
case "$line" in *'"type":"user"'*)
  printf '%s\n' '{{"type":"assistant","message":{{"id":"m1","usage":{{}},"content":[{{"type":"tool_use","id":"t1","name":"Bash","input":{{}}}}]}}}}'
  printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t1"}}]}}}}';; esac"#
            ),
        );
        let error = ask(
            &SessionStore::new(),
            cfg,
            None,
            "q",
            Duration::from_secs(20),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("ran Bash"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_ask_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = stub(dir.path(), ACCEPTS);
        let error = ask(
            &SessionStore::new(),
            cfg,
            None,
            "q",
            Duration::from_millis(400),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("no answer within"), "{error}");
    }
}
