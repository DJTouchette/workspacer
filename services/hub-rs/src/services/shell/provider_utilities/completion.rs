use super::{
    reader,
    text::{self, Failure},
    tools,
};
use crate::services::platform::owned_process;
use claudemon::daemon::embedded::{Command as EngineCommand, EmbeddedClient};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;
pub type Outcome<T> = Result<T, Failure>;
pub fn process_error(error: anyhow::Error) -> Failure {
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        Failure::Missing
    } else if error.to_string().contains("timed out") {
        Failure::Timeout
    } else {
        Failure::Error
    }
}
pub async fn run(
    command: &mut Command,
    input: &str,
    limit: usize,
    timeout: Duration,
) -> Outcome<String> {
    let output = owned_process::capture_input(command, input.as_bytes(), limit, limit, timeout)
        .await
        .map_err(process_error)?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        return Err(text::classify(&format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stderr),
            stdout
        )));
    }
    Ok(stdout)
}
/// The file a one-shot runs: the launcher every spawn resolves
/// (`claudemon::harness_bin`: override with `~/` expanded,
/// `WKS_<PROVIDER>_BIN`, `PATH`), when it exists.
pub fn binary(provider: &str, config: &Value) -> Option<PathBuf> {
    tools::on_path(&crate::services::launch::models::resolve_spawn_binary(
        provider, config,
    ))
}
/// How long a one-shot may run and how much of its answer is kept.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub timeout: Duration,
    /// UTF-16 units kept from the answer.
    pub chars: usize,
    /// Bytes captured from a CLI's stdout (JSON event lines included).
    pub output: usize,
    /// Claude only: no built-in or MCP tools, no hooks, no persisted session
    /// (the others are never left any here, and keep no session).
    pub no_tools: bool,
}
impl Limits {
    /// Without tools: a title needs none, their schemas were most of the
    /// request, and the model tried to run calls it read in the user's
    /// message.
    pub const TITLE: Self = Self {
        timeout: Duration::from_secs(25),
        chars: 416,
        output: 64 * 1024,
        no_tools: true,
    };
    /// A handoff brief: a page of Markdown, written without tools.
    pub const BRIEF: Self = Self {
        timeout: Duration::from_secs(90),
        chars: 24_000,
        output: 512 * 1024,
        no_tools: true,
    };
}
pub async fn title(
    provider: &str,
    model: Option<&str>,
    config: &Value,
    home: &Path,
    engine: Option<&EmbeddedClient>,
    prompt: &str,
) -> Outcome<String> {
    oneshot(provider, model, config, home, engine, prompt, Limits::TITLE).await
}
/// How long one reading of a conversation may take, CLI start included.
pub const READER_TIMEOUT: Duration = Duration::from_secs(120);
/// One disposable Claude turn over a conversation someone else wrote: the
/// engine's `{text, model?, usage, cost_usd?}`, its answer dropped unless
/// Claude confirms that it has no tools. The others: [`reader::read`].
pub async fn claude_reader(
    model: &str,
    config: &Value,
    engine: Option<&EmbeddedClient>,
    prompt: &str,
) -> Outcome<Value> {
    let binary = binary("claude", config).ok_or(Failure::Missing)?;
    let argv = tools::launcher("claude", &binary).map_err(|_| Failure::Unsupported)?;
    let engine = engine.ok_or(Failure::Unsupported)?;
    let mut value = tokio::time::timeout(
        READER_TIMEOUT + Duration::from_secs(5),
        engine.request(EngineCommand::Request {
            method: "POST".into(),
            path: "/oneshot".into(),
            payload: Some(
                json!({"argv":argv,"model":model,"prompt":reader::sent("claude", prompt),
                "timeout_secs":READER_TIMEOUT.as_secs(),"report":true}),
            ),
        }),
    )
    .await
    .map_err(|_| Failure::Timeout)?
    .map_err(|_| Failure::Error)?;
    if value["ok"] != true {
        return Err(text::classify(value["error"].as_str().unwrap_or("failed")));
    }
    let text = value["text"].as_str().map(reader::received);
    let text = text.filter(|text| !text.trim().is_empty());
    value["text"] = json!(text.ok_or(Failure::Empty)?);
    Ok(value)
}
/// One disposable turn with the configured harness: the prompt in, text out.
pub async fn oneshot(
    provider: &str,
    model: Option<&str>,
    config: &Value,
    home: &Path,
    engine: Option<&EmbeddedClient>,
    prompt: &str,
    limits: Limits,
) -> Outcome<String> {
    if !text::TITLE_PROVIDERS.contains(&provider) {
        return Err(Failure::Unsupported);
    }
    let binary = binary(provider, config).ok_or(Failure::Missing)?;
    let argv = tools::launcher(provider, &binary).map_err(|_| Failure::Unsupported)?;
    let model = model.map(str::to_owned);
    if provider == "claude" {
        let engine = engine.ok_or(Failure::Unsupported)?;
        let value = tokio::time::timeout(
            limits.timeout + Duration::from_secs(5),
            engine.request(EngineCommand::Request {
                method: "POST".into(),
                path: "/oneshot".into(),
                payload: Some(
                    json!({"argv":argv,"model":model,"prompt":reader::sent("claude", prompt),
                    "timeout_secs":limits.timeout.as_secs(),"no_tools":limits.no_tools}),
                ),
            }),
        )
        .await
        .map_err(|_| Failure::Timeout)?
        .map_err(|_| Failure::Error)?;
        if value["ok"] != true {
            return Err(text::classify(value["error"].as_str().unwrap_or("failed")));
        }
        return value["text"]
            .as_str()
            .map(|text| text::clip(&reader::received(text), limits.chars))
            .filter(|s| !s.trim().is_empty())
            .ok_or(Failure::Empty);
    }
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]).current_dir(home);
    // What the run needs goes when it is over.
    let mut codex = None;
    let session = reader::Session::of(provider, &argv, home);
    let input = match provider {
        "codex" => {
            command.args(reader::CODEX_EXEC);
            // Whatever an older one cannot turn off stays, in its sandbox.
            command.args(&codex.insert(reader::codex_flags(&argv, home).await).args);
            if let Some(model) = &model {
                command.args(["--model", model]);
            }
            command.arg("-");
            prompt
        }
        "opencode" => {
            command = reader::opencode_command(&argv, home)?;
            command.args(reader::opencode_run(&session.title));
            if let Some(model) = &model {
                command.args(["--model", model]);
            }
            prompt
        }
        "pi" => {
            command.args(["--print", "--no-tools", "--no-session", "--mode", "text"]);
            if let Some(model) = &model {
                command.args(["--model", model]);
            }
            prompt
        }
        "copilot" => {
            command
                .arg("--silent")
                .args(reader::COPILOT_FLAGS)
                .args(["--session-id", &session.id]);
            if let Some(model) = &model {
                command.args(["--model", model]);
            }
            prompt
        }
        "antigravity" => {
            command.args([
                "--print",
                "--output-format",
                "text",
                "--disable-slash-commands",
            ]);
            if let Some(model) = &model {
                command.args(["--model", model]);
            }
            command.arg(prompt);
            ""
        }
        _ => return Err(Failure::Unsupported),
    };
    // Launcher never uses cmd.exe: Antigravity's positional text has no shell
    // grammar.
    let input = reader::sent(provider, input);
    let raw = run(&mut command, &input, limits.output, limits.timeout).await?;
    let result = text::clip(
        reader::received(&text::extract(provider, &raw)).trim(),
        limits.chars,
    );
    if result.is_empty() {
        Err(Failure::Empty)
    } else {
        Ok(result)
    }
}
pub fn native(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut magic = [0; 4];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    matches!(
        magic,
        [0x7f, b'E', b'L', b'F']
            | [0xcf, 0xfa, 0xed, 0xfe]
            | [0xfe, 0xed, 0xfa, 0xcf]
            | [0xca, 0xfe, 0xba, 0xbe]
    )
}
pub async fn antigravity_ping(binary: &Path, home: &Path) -> Outcome<()> {
    let mut command = Command::new(binary);
    command.current_dir(home).args([
        "--print",
        "--output-format",
        "text",
        "--disable-slash-commands",
        "--effort",
        "low",
        "--print-timeout",
        "15s",
        "Reply with OK",
    ]);
    let raw = run(&mut command, "", 16 * 1024, Duration::from_secs(20)).await?;
    if raw.trim().is_empty() {
        return Err(Failure::Empty);
    }
    Ok(())
}
/// The provider check's one turn.
pub(super) const CLAUDE_PING: [&str; 17] = [
    "--safe-mode",
    "--print",
    "--tools",
    "",
    "--strict-mcp-config",
    "--mcp-config",
    "{\"mcpServers\":{}}",
    "--disable-slash-commands",
    "--no-session-persistence",
    "--system-prompt",
    "Reply OK.",
    "--output-format",
    "json",
    "--model",
    "haiku",
    // Claude Code deletes old transcripts whenever it starts; a check must not.
    "--settings",
    "{\"cleanupPeriodDays\":36500}",
];
pub async fn claude_ping(binary: &Path) -> Outcome<()> {
    if cfg!(windows) || !native(binary) {
        return Err(Failure::Unsupported);
    }
    let command = || {
        let mut c = Command::new(binary);
        c.current_dir(std::env::temp_dir()).envs([
            ("CLAUDE_CODE_SAFE_MODE", "1"),
            ("CLAUDE_CODE_MAX_RETRIES", "0"),
            ("CLAUDE_CODE_RETRY_WATCHDOG", "0"),
            ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "64"),
            ("MAX_THINKING_TOKENS", "0"),
            ("DISABLE_AUTOUPDATER", "1"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ]);
        c
    };
    let help = run(command().arg("--help"), "", 32000, Duration::from_secs(3)).await?;
    if ![
        "--safe-mode",
        "--tools",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--system-prompt",
        "--disable-slash-commands",
        "--output-format",
    ]
    .iter()
    .all(|flag| help.contains(flag))
    {
        return Err(Failure::Unsupported);
    }
    let raw = run(
        command().args(CLAUDE_PING),
        "Reply OK.",
        8000,
        Duration::from_secs(15),
    )
    .await?;
    let value: Value = serde_json::from_str(&raw).map_err(|_| Failure::Error)?;
    if value["type"] != "result" || value["is_error"] != false {
        return Err(if value["is_error"] == true {
            text::classify(value["result"].as_str().unwrap_or("failed"))
        } else {
            Failure::Error
        });
    }
    if value["result"].as_str().is_none_or(|s| s.trim() != "OK") {
        return Err(Failure::Empty);
    }
    Ok(())
}
