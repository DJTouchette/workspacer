//! One turn without tools over text that other people and agents wrote: the
//! reader behind `lookout.askFork`, and the isolation of the titles,
//! summaries and briefs in [`super::completion`].
//!
//! A flag that is meant to take the tools away is not proof that they are
//! gone: a CLI also brings MCP servers, plugins and whatever its next version
//! adds. So no answer is taken unless it is shown that the CLI had none:
//!
//! - Claude says so itself, and the engine reads it (`daemon/oneshot.rs`).
//! - Pi runs an extension of ours, which lists its active tools as the agent
//!   starts and ends it there if it has any ([`PI_CHECK`]).
//! - Copilot says which tools it disabled, in them too.
//! - OpenCode is asked beforehand which tools the reading agent has.
//! - Codex says nothing, so the same command line first runs against an
//!   address of ours, each time, which reads the tools in the request.
//!
//! And an answer with a tool call in it is dropped. Antigravity and custom
//! (ACP) agents have no such proof, so they do not read.
use super::{
    completion::{self, Outcome, process_error},
    text::{self, Failure},
    tools,
};
use crate::services::platform::owned_process;
use claudemon::daemon::embedded::EmbeddedClient;
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    path::Path,
    time::{Duration, Instant},
};
use tokio::process::Command;

/// Providers that can read, in no order.
pub const READERS: &[&str] = &["claude", "codex", "copilot", "opencode", "pi"];
/// Event lines repeat the prompt a few times and the answer as it grows.
const MAX_EVENTS: usize = 16 * 1024 * 1024;
const MAX_LISTING: usize = 1024 * 1024;
const LISTING_TIMEOUT: Duration = Duration::from_secs(20);

/// The OpenCode agent that reads, and its instructions there and in Codex.
pub(super) const AGENT: &str = "workspacer-reader";
const INSTRUCTIONS: &str = "You have no tools. Answer from the text you are given.";

/// Codex's features that give the model a tool. Not the only guard: what is
/// missing here is found by [`codex_offers_nothing`].
const CODEX_TOOLS: &[&str] = &[
    "apps",
    "browser_use",
    "code_mode",
    "collaboration_modes",
    "computer_use",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "memories",
    "model_catalog_in_context",
    "model_catalog_lookup",
    "multi_agent",
    "multi_agent_v2",
    "plugins",
    "remote_plugin",
    "request_permissions_tool",
    "shell_tool",
    "skill_mcp_dependency_install",
    "sleep_tool",
    "standalone_web_search",
    "tool_suggest",
    "unified_exec",
    "view_image",
    "workspace_dependencies",
];
/// It asks a person, and `codex exec` has none to ask.
const CODEX_HARMLESS: &str = "request_user_input";

/// What makes Codex give a model tools, and the value that stops it. The
/// models' entries in its catalog turn on some that no feature turns off.
fn without_tools(mut catalog: Value) -> Option<Value> {
    let none = [
        // Not "code mode", where the tools are functions of one that runs code.
        ("tool_mode", json!("direct")),
        ("apply_patch_tool_type", Value::Null),
        ("experimental_supported_tools", json!([])),
        ("supports_search_tool", json!(false)),
        ("multi_agent_version", Value::Null),
        ("node_repl_disabled", json!(true)),
    ];
    for model in catalog["models"].as_array_mut()? {
        let model = model.as_object_mut()?;
        for (key, value) in &none {
            if let Some(held) = model.get_mut(*key) {
                *held = value.clone();
            }
        }
    }
    Some(catalog)
}

/// A request to a model has no tool but that one. It lists them at the top or,
/// for newer models, in an item of its input; one that lists none anywhere is
/// of a shape we do not know.
fn offers_nothing(request: &Value) -> bool {
    let input = request["input"].as_array().into_iter().flatten();
    let mut lists = std::iter::once(&request["tools"])
        .chain(input.map(|item| &item["tools"]))
        .filter(|tools| !tools.is_null())
        .peekable();
    lists.peek().is_some() && lists.all(is_harmless)
}

/// Only that one is among `tools`, on its own or in a group.
fn is_harmless(tools: &Value) -> bool {
    tools.as_array().is_some_and(|tools| {
        tools.iter().all(|tool| match tool["type"].as_str() {
            Some("namespace") => is_harmless(&tool["tools"]),
            _ => tool["name"] == CODEX_HARMLESS,
        })
    })
}

async fn listing(argv: &[String], home: &Path, args: &[&str]) -> Outcome<String> {
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]).args(args).current_dir(home);
    completion::run(&mut command, "", MAX_EVENTS, LISTING_TIMEOUT).await
}

/// The flags that leave `codex exec` without tools, as far as they could be
/// found out, and the catalog they name, which goes with this.
pub(super) struct CodexFlags {
    pub args: Vec<String>,
    /// Nothing is missing. Only the check shows that it is enough.
    complete: bool,
    _catalog: Option<tempfile::NamedTempFile>,
}

/// The features that bring a tool (only those this version knows, an unknown
/// name is an error), the user's MCP servers, by name, and its own catalog of
/// models [`without_tools`].
pub(super) async fn codex_flags(argv: &[String], home: &Path) -> CodexFlags {
    let mut args: Vec<String> = ["web_search=\"disabled\"", "approval_policy=\"never\""]
        .iter()
        .flat_map(|set| ["-c".to_owned(), (*set).to_owned()])
        .collect();
    let mut complete = true;
    let (features, models) = tokio::join!(
        listing(argv, home, &["features", "list"]),
        listing(argv, home, &["debug", "models"]),
    );
    let features = features.unwrap_or_else(|_| {
        complete = false;
        String::new()
    });
    let known: HashSet<&str> = features
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    let off: Vec<&str> = CODEX_TOOLS
        .iter()
        .filter(|feature| known.contains(*feature))
        .flat_map(|feature| ["--disable", *feature])
        .collect();
    // Without the plugins' servers, which go with the feature: to turn off one
    // that is in no config is an error.
    let mut list = off.clone();
    list.extend(["mcp", "list", "--json"]);
    let servers = listing(argv, home, &list).await.ok();
    args.extend(off.into_iter().map(str::to_owned));
    let servers = servers.and_then(|servers| serde_json::from_str::<Vec<Value>>(&servers).ok());
    complete &= servers.is_some();
    for server in servers.unwrap_or_default() {
        // The name is part of a dotted path there.
        match server["name"].as_str().filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        }) {
            Some(name) => {
                args.extend(["-c".to_owned(), format!("mcp_servers.{name}.enabled=false")]);
            }
            None => complete = false,
        }
    }
    // A version that has no such command may offer nothing all the same.
    let catalog = models
        .ok()
        .and_then(|models| without_tools(serde_json::from_str(&models).ok()?))
        .and_then(|catalog| file_of(&catalog.to_string(), ".json").ok());
    if let Some(file) = &catalog {
        // JSON's strings are TOML's too.
        args.extend([
            "-c".to_owned(),
            format!("model_catalog_json={}", json!(file.path())),
        ]);
    }
    CodexFlags {
        args,
        complete,
        _catalog: catalog,
    }
}

/// A file for one run, only ours to read.
fn file_of(text: &str, suffix: &str) -> std::io::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut file = tempfile::Builder::new().suffix(suffix).tempfile()?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    Ok(file)
}

/// `OPENCODE_CONFIG_CONTENT` with an agent that may do nothing, over what the
/// variable holds already. None if that cannot be read: it may say which
/// provider to ask.
pub(super) fn opencode_config(held: Option<&str>) -> Option<String> {
    let mut config: Map<String, Value> = match held.filter(|text| !text.trim().is_empty()) {
        Some(text) => serde_json::from_str(text).ok()?,
        None => Map::new(),
    };
    let agents = config.entry("agent").or_insert_with(|| json!({}));
    if !agents.is_object() {
        *agents = json!({});
    }
    agents[AGENT] = json!({
        "mode": "primary",
        "prompt": INSTRUCTIONS,
        "permission": {"*": "deny"},
    });
    Some(Value::Object(config).to_string())
}

/// The run of an agent that may do nothing. OpenCode keeps every session: this
/// title finds ours again.
pub(super) fn opencode_run(title: &str) -> [&str; 8] {
    [
        "run", "--pure", "--format", "json", "--title", title, "--agent", AGENT,
    ]
}

/// OpenCode as the agent that may do nothing.
pub(super) fn opencode_command(argv: &[String], home: &Path) -> Outcome<Command> {
    let held = std::env::var("OPENCODE_CONFIG_CONTENT").ok();
    let config = opencode_config(held.as_deref()).ok_or(Failure::Unsupported)?;
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(home)
        .env("OPENCODE_CONFIG_CONTENT", config);
    Ok(command)
}

/// What `opencode debug agent` says of the reading agent: every tool off, and
/// the last of its rules for any tool a refusal (MCP tools are not listed).
fn opencode_has_none(said: &str) -> bool {
    let Ok(agent) = serde_json::from_str::<Value>(said) else {
        return false;
    };
    let tools_off = agent["tools"]
        .as_object()
        .is_some_and(|tools| !tools.is_empty() && tools.values().all(|on| on == false));
    let last_rule = agent["permission"].as_array().and_then(|rules| {
        rules
            .iter()
            .rfind(|rule| rule["permission"] == "*" && rule["pattern"] == "*")
    });
    agent["name"] == AGENT && tools_off && last_rule.is_some_and(|rule| rule["action"] == "deny")
}

/// Run `args` with a model provider of ours and read the tools in the request
/// it sends; it gets an error back, so no model is asked.
async fn codex_offers_nothing(args: &[String], home: &Path) -> Outcome<()> {
    use axum::{Router, body::Bytes, extract::DefaultBodyLimit, http::StatusCode};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|_| Failure::Error)?;
    let address = listener.local_addr().map_err(|_| Failure::Error)?;
    let (tx, mut offered) = tokio::sync::mpsc::channel::<Value>(1);
    let app = Router::new()
        .fallback(move |body: Bytes| {
            let tx = tx.clone();
            async move {
                if let Ok(request) = serde_json::from_slice::<Value>(&body)
                    && request["input"].is_array()
                {
                    let _ = tx.try_send(request);
                }
                StatusCode::BAD_REQUEST
            }
        })
        .layer(DefaultBodyLimit::max(MAX_LISTING * 8));
    let mut command = Command::new(&args[0]);
    command.current_dir(home).args(&args[1..]).args([
        "-c",
        &format!(
            "model_providers.workspacer_check={{name=\"check\",base_url=\"http://{address}/v1\",\
             wire_api=\"responses\",request_max_retries=0,stream_max_retries=0}}"
        ),
        "-c",
        "model_provider=\"workspacer_check\"",
        "-",
    ]);
    for name in ["NO_PROXY", "no_proxy"] {
        let held = std::env::var(name).unwrap_or_default();
        command.env(name, format!("127.0.0.1,{held}"));
    }
    let request = tokio::select! {
        request = offered.recv() => request.ok_or(Failure::Error)?,
        _ = async { axum::serve(listener, app).await } => return Err(Failure::Error),
        ended = owned_process::capture_input(
            &mut command, b"Reply with OK", MAX_LISTING, MAX_LISTING, LISTING_TIMEOUT,
        ) => {
            // Its request may have been read in the same moment.
            match offered.try_recv() {
                Ok(request) => request,
                Err(_) => return Err(ended.map_or_else(process_error, |_| Failure::Unsupported)),
            }
        }
    };
    offers_nothing(&request)
        .then_some(())
        .ok_or(Failure::Unsupported)
}

/// What a reading said, as `lookout.askFork` tells it.
#[derive(Debug, Default)]
struct Said {
    text: String,
    model: Option<String>,
    usage: [u64; 4],
    cost: Option<f64>,
    /// The CLI showed that it had no tools.
    without_tools: bool,
    /// Called one all the same, or was given a file.
    called: bool,
    error: Option<String>,
}

/// A list of Copilot's has its shell, and what reads and writes files: an older
/// version took "no tools" for "all tools" and may have disabled others.
fn all_of_copilots(tools: &str) -> bool {
    let tools: HashSet<&str> = tools.split(',').map(str::trim).collect();
    let has = |name| tools.contains(name);
    (has("bash") || has("powershell")) && has("view") && (has("edit") || has("apply_patch"))
}

fn events(raw: &str) -> impl Iterator<Item = Value> + '_ {
    raw.lines()
        .filter(|line| line.trim_start().starts_with('{'))
        .filter_map(|line| serde_json::from_str(line).ok())
}

fn said(provider: &str, raw: &str) -> Said {
    let mut said = Said::default();
    let words = |value: &Value| value.as_str().map(str::to_owned);
    for event in events(raw) {
        let kind = event["type"].as_str().unwrap_or("");
        match provider {
            "codex" => match kind {
                "item.started" | "item.updated" | "item.completed" => {
                    let item = &event["item"];
                    match item["type"].as_str().unwrap_or("") {
                        "agent_message" => said.text = words(&item["text"]).unwrap_or_default(),
                        "reasoning" | "error" | "todo_list" => {}
                        _ => said.called = true,
                    }
                }
                "turn.completed" => {
                    let count = |key: &str| event["usage"][key].as_u64().unwrap_or(0);
                    // Codex counts the cached tokens among the input.
                    let cached = count("cached_input_tokens");
                    let written = count("cache_write_input_tokens");
                    said.usage = [
                        count("input_tokens").saturating_sub(cached + written),
                        cached,
                        written,
                        count("output_tokens"),
                    ];
                    // Whatever it was, such as a lost connection, it got over it.
                    said.error = None;
                }
                "turn.failed" => said.error = words(&event["error"]["message"]),
                "error" => said.error = words(&event["message"]),
                _ => {}
            },
            "pi" if kind == PI_TOOLS => {
                said.without_tools = event["tools"] == json!([]);
            }
            "pi" if kind == "message_end" => {
                let message = &event["message"];
                match message["role"].as_str() {
                    Some("assistant") => {
                        said.text.clear();
                        for part in message["content"].as_array().into_iter().flatten() {
                            match part["type"].as_str() {
                                Some("text") => said.text += part["text"].as_str().unwrap_or(""),
                                Some("toolCall") => said.called = true,
                                _ => {}
                            }
                        }
                        said.model = words(&message["model"]);
                        for (at, key) in ["input", "cacheRead", "cacheWrite", "output"]
                            .iter()
                            .enumerate()
                        {
                            said.usage[at] += message["usage"][key].as_u64().unwrap_or(0);
                        }
                        said.cost = message["usage"]["cost"]["total"].as_f64();
                        said.error = words(&message["errorMessage"]);
                    }
                    Some("toolResult") => said.called = true,
                    _ => {}
                }
            }
            "opencode" => match kind {
                "text" => said.text += event["part"]["text"].as_str().unwrap_or(""),
                "tool_use" => said.called = true,
                "step_finish" => {
                    let tokens = &event["part"]["tokens"];
                    for (at, count) in [
                        &tokens["input"],
                        &tokens["cache"]["read"],
                        &tokens["cache"]["write"],
                        &tokens["output"],
                    ]
                    .iter()
                    .enumerate()
                    {
                        said.usage[at] += count.as_u64().unwrap_or(0);
                    }
                    *said.cost.get_or_insert(0.0) += event["part"]["cost"].as_f64().unwrap_or(0.0);
                }
                "error" => {
                    said.error = words(&event["error"]["data"]["message"])
                        .or_else(|| words(&event["error"]["name"]));
                }
                _ => {}
            },
            "copilot" => {
                let data = &event["data"];
                match kind {
                    "session.info" => {
                        said.without_tools |= data["message"]
                            .as_str()
                            .and_then(|m| m.strip_prefix("Disabled tools:"))
                            .is_some_and(all_of_copilots);
                    }
                    "user.message" => {
                        said.called |= data["attachments"]
                            .as_array()
                            .is_some_and(|files| !files.is_empty());
                    }
                    "assistant.message" => {
                        said.text = words(&data["content"]).unwrap_or_default();
                        said.model = words(&data["model"]);
                        said.usage[3] += data["outputTokens"].as_u64().unwrap_or(0);
                        said.called |= data["toolRequests"]
                            .as_array()
                            .is_some_and(|calls| !calls.is_empty());
                    }
                    "session.error" => said.error = words(&data["message"]),
                    _ => said.called |= kind.starts_with("tool."),
                }
            }
            _ => {}
        }
    }
    said
}

/// The answer in a run's event lines, or why it is not one.
fn answer(provider: &str, raw: &str, stderr: &str, ok: bool) -> Outcome<Value> {
    let said = said(provider, raw);
    if let Some(error) = &said.error {
        return Err(text::classify(error));
    }
    if !ok {
        return Err(text::classify(stderr));
    }
    // The checks made before the run stand for OpenCode and Codex.
    let shown = said.without_tools || ["codex", "opencode"].contains(&provider);
    if said.called || !shown {
        return Err(Failure::Unsupported);
    }
    if said.text.trim().is_empty() {
        return Err(Failure::Empty);
    }
    let [input, read, written, output] = said.usage;
    Ok(json!({
        "text": received(said.text.trim()),
        "model": said.model,
        "usage": {
            "inputTokens": input,
            "cacheReadTokens": read,
            "cacheWriteTokens": written,
            "outputTokens": output,
        },
        "cost_usd": said.cost.filter(|cost| *cost > 0.0),
    }))
}

/// Have `provider` answer from the conversation in `prompt`, without tools:
/// `{text, model?, usage, cost_usd?}`.
pub async fn read(
    provider: &str,
    model: Option<&str>,
    config: &Value,
    home: &Path,
    engine: Option<&EmbeddedClient>,
    prompt: &str,
) -> Outcome<Value> {
    if !READERS.contains(&provider) {
        return Err(Failure::Unsupported);
    }
    if provider == "claude" {
        return completion::claude_reader(model.unwrap_or("haiku"), config, engine, prompt).await;
    }
    let binary = completion::binary(provider, config).ok_or(Failure::Missing)?;
    let argv = tools::launcher(provider, &binary).map_err(|_| Failure::Unsupported)?;
    let started = Instant::now();
    // What a run needs goes when it is over.
    let (mut codex, mut check_file) = (None, None);
    let session = Session::of(provider, &argv, home);
    let mut command = match provider {
        "codex" => {
            let flags = codex.insert(codex_flags(&argv, home).await);
            if !flags.complete {
                return Err(Failure::Unsupported);
            }
            let mut args = argv.clone();
            args.extend(CODEX_EXEC.map(str::to_owned));
            args.push("--ignore-rules".into());
            args.extend_from_slice(&flags.args);
            if let Some(model) = model {
                args.extend(["--model".to_owned(), model.to_owned()]);
            }
            codex_offers_nothing(&args, home).await?;
            let mut command = Command::new(&args[0]);
            command.args(&args[1..]).arg("-").current_dir(home);
            command
        }
        "opencode" => {
            let mut check = opencode_command(&argv, home)?;
            check.args(["debug", "agent", AGENT]);
            let agent = completion::run(&mut check, "", MAX_LISTING, LISTING_TIMEOUT).await?;
            if !opencode_has_none(&agent) {
                return Err(Failure::Unsupported);
            }
            let mut command = opencode_command(&argv, home)?;
            command.args(opencode_run(&session.title));
            command
        }
        "pi" => {
            let check = check_file.insert(file_of(PI_CHECK, ".mjs").map_err(|_| Failure::Error)?);
            let mut command = Command::new(&argv[0]);
            command
                .args(&argv[1..])
                .args(PI_FLAGS)
                .arg("--extension")
                .arg(check.path())
                .current_dir(home);
            command
        }
        _ => {
            let mut command = Command::new(&argv[0]);
            command
                .args(&argv[1..])
                .args(["--output-format", "json"])
                .args(COPILOT_FLAGS)
                .args(["--session-id", &session.id])
                .current_dir(home);
            command
        }
    };
    if let Some(model) = model.filter(|_| provider != "codex") {
        command.args(["--model", model]);
    }
    let left = completion::READER_TIMEOUT
        .checked_sub(started.elapsed())
        .ok_or(Failure::Timeout)?;
    let output = owned_process::capture_input(
        &mut command,
        sent(provider, prompt).as_bytes(),
        MAX_EVENTS,
        MAX_LISTING,
        left,
    )
    .await;
    let output = output.map_err(process_error)?;
    let raw = String::from_utf8_lossy(&output.stdout);
    answer(
        provider,
        &raw,
        &String::from_utf8_lossy(&output.stderr),
        output.status.success(),
    )
}

pub(super) const CODEX_EXEC: [&str; 8] = [
    "exec",
    "--skip-git-repo-check",
    "--ephemeral",
    "--sandbox",
    "read-only",
    "--color",
    "never",
    "--json",
];
/// Extensions stay: one may bring the model, and none brings a tool past
/// `--no-tools`.
const PI_FLAGS: &[&str] = &[
    "--print",
    "--mode",
    "json",
    "--no-tools",
    "--no-mcp",
    "--no-skills",
    "--no-prompt-templates",
    "--no-context-files",
    "--no-approve",
    "--no-session",
];
const PI_TOOLS: &str = "workspacer_tools";
/// Before the first request to a model. Pi's own list, in its system message,
/// is missing where the user has a prompt of their own.
const PI_CHECK: &str = r#"import { writeSync } from "node:fs";
export default (pi) => pi.on("agent_start", () => {
  const tools = pi.getActiveTools();
  writeSync(1, JSON.stringify({ type: "workspacer_tools", tools }) + "\n");
  if (tools.length) process.exit(3);
});
"#;
pub(super) const COPILOT_FLAGS: &[&str] = &[
    "--no-auto-update",
    "--no-remote",
    "--no-remote-export",
    "--no-ask-user",
    "--no-color",
    "--no-custom-instructions",
    "--disable-builtin-mcps",
    "--available-tools=",
];

/// The session of a run, with someone's conversation in it. OpenCode and
/// Copilot keep every session; this one is deleted when this is dropped, however
/// the run ended, and nobody waits for it.
pub(super) struct Session {
    provider: &'static str,
    argv: Vec<String>,
    home: std::path::PathBuf,
    /// OpenCode's: it finds the session again.
    pub title: String,
    /// Copilot's.
    pub id: String,
}

impl Session {
    pub(super) fn of(provider: &str, argv: &[String], home: &Path) -> Self {
        let id = uuid::Uuid::new_v4().to_string();
        Self {
            provider: match provider {
                "opencode" => "opencode",
                "copilot" => "copilot",
                _ => "",
            },
            argv: argv.to_vec(),
            home: home.to_owned(),
            title: format!("Workspacer {id}"),
            id,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (argv, home) = (
            std::mem::take(&mut self.argv),
            std::mem::take(&mut self.home),
        );
        let (title, id) = (
            std::mem::take(&mut self.title),
            std::mem::take(&mut self.id),
        );
        match self.provider {
            "opencode" => {
                runtime.spawn(async move { opencode_forget(&argv, &home, &title).await });
            }
            "copilot" => {
                runtime.spawn(async move { copilot_forget(&home, &id).await });
            }
            _ => {}
        }
    }
}

/// What a CLI is sent. Copilot attaches the file of every `@path` in it, one in
/// someone's conversation too, and Claude Code knows such paths: an unseen
/// character after the `@` ends that.
pub(super) fn sent<'a>(provider: &str, prompt: &'a str) -> std::borrow::Cow<'a, str> {
    match provider {
        "claude" | "copilot" => prompt.replace('@', "@\u{200b}").into(),
        _ => prompt.into(),
    }
}

/// An answer without the characters of [`sent`].
pub(super) fn received(text: &str) -> String {
    text.replace("@\u{200b}", "@")
}

/// Take the session `title` out of OpenCode's list again.
async fn opencode_forget(argv: &[String], home: &Path, title: &str) {
    let list = ["session", "list", "--format", "json", "--max-count", "50"];
    let Ok(sessions) = listing(argv, home, &list).await else {
        return;
    };
    let sessions: Vec<Value> = serde_json::from_str(&sessions).unwrap_or_default();
    for session in sessions.iter().filter(|session| session["title"] == title) {
        if let Some(id) = session["id"].as_str().filter(|id| id.starts_with("ses_")) {
            let _ = listing(argv, home, &["session", "delete", id]).await;
        }
    }
}

/// Copilot keeps every session too and has no command to delete one: the
/// folder of ours, `id`, and its rows in the index.
async fn copilot_forget(home: &Path, id: &str) {
    let root = std::env::var_os("COPILOT_HOME")
        .filter(|root| !root.is_empty())
        .map_or_else(|| home.join(".copilot"), Into::into);
    let id = id.to_owned();
    let _ = tokio::task::spawn_blocking(move || copilot_forget_in(&root, &id)).await;
}

fn copilot_forget_in(root: &Path, id: &str) {
    // An id of ours, so never a path to anything else.
    if uuid::Uuid::parse_str(id).is_err() {
        return;
    }
    let _ = std::fs::remove_dir_all(root.join("session-state").join(id));
    use rusqlite::{Connection, OpenFlags};
    let Ok(index) = Connection::open_with_flags(
        root.join("session-store.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    ) else {
        return;
    };
    let _ = index.busy_timeout(Duration::from_secs(2));
    // Not only out of the lists: out of the file.
    let _ = index.pragma_update(None, "secure_delete", "ON");
    // Another version may not have them all. `sessions` last: they refer to it.
    for (table, key) in [
        ("turns", "session_id"),
        ("checkpoints", "session_id"),
        ("session_files", "session_id"),
        ("session_refs", "session_id"),
        ("forge_trajectory_events", "session_id"),
        ("assistant_usage_events", "session_id"),
        ("search_index", "session_id"),
        ("sessions", "id"),
    ] {
        let _ = index.execute(&format!("DELETE FROM {table} WHERE {key} = ?1"), [id]);
    }
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
