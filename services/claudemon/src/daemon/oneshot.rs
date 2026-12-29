//! One-shot headless prompts — a single `claude --print` turn whose answer is
//! returned as text, with no session left behind.
//!
//! This exists for the little jobs *about* a session rather than in it: naming
//! an agent after its first exchange (the desktop's auto-title), and whatever
//! else wants a sentence out of a cheap model. The caller could shell out to
//! `claude --print` itself — but a real headless `claude` fires the user's
//! Claude Code hooks against `/hook`, and `SessionStore::ingest` would register
//! a stray session for every one of them. A ghost row per titled agent is
//! exactly the failure keep-warm already solved, so this reuses that machinery:
//! pin `--session-id <uuid>`, mark the uuid via [`SessionStore::mark_heartbeat`]
//! so `ingest` drops its hooks wholesale, unmark once the child has exited.
//!
//! Same division of labor as spawns and heartbeats: the client resolves the
//! launcher argv (PATH/nvm quirks live there), the daemon runs it.

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::process::Stdio;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::api::ApiState;
use crate::providers::claude_stream::ask::AskUsage;
use serde_json::Value;

/// Cheapest model that can write a sentence; callers normally pass their own.
const DEFAULT_MODEL: &str = "haiku";
/// Whole-run ceiling: spawn + one small turn + exit.
const DEFAULT_TIMEOUT_SECS: u64 = 45;
const MAX_TIMEOUT_SECS: u64 = 120;
pub(crate) const MAX_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(MAX_TIMEOUT_SECS);
/// Titles send an opening exchange; a handoff summary sends a bounded digest
/// and conversation tail (the hub caps those at 48k chars, ~12k tokens).
const MAX_PROMPT_CHARS: usize = 64_000;
/// A one-shot answers in a sentence; anything past this is a runaway.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// A `report` one-shot reads a whole conversation (the hub sends at most
/// 240,000 bytes of one, plus the question).
const MAX_REPORT_PROMPT_BYTES: usize = 300_000;
/// Its stdout is event lines (partial messages too, where a CLI sends them).
const MAX_REPORT_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct OneshotRequest {
    /// Resolved launcher argv, e.g. `["claude"]` or `["cmd.exe","/c","claude"]`.
    pub argv: Vec<String>,
    /// Model alias/id. Absent or empty ⇒ `haiku`.
    #[serde(default)]
    pub model: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub no_tools: bool,
    #[serde(default)]
    pub harness_default: bool,
    /// Also say which model answered, its tokens and cost. Always runs
    /// without tools, and gives no answer unless the CLI itself reports that
    /// it started with none.
    #[serde(default)]
    pub report: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct OneshotResponse {
    pub ok: bool,
    /// The model's raw stdout, untouched — callers own their own sanitizing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `report` only: the model that answered, its tokens and list price.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<AskUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

/// The answer in a `report` run's event lines. Refused unless the CLI's own
/// `init` says it had no tool and no MCP server: the flags asking for that
/// are not trusted by themselves.
fn reported(out: &str) -> anyhow::Result<OneshotResponse> {
    use anyhow::{bail, Context};
    let (mut init, mut result) = (None, None);
    for value in out
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        match (value["type"].as_str(), value["subtype"].as_str()) {
            (Some("system"), Some("init")) => init = Some(value),
            (Some("result"), _) => result = Some(value),
            _ => {}
        }
    }
    let init = init.context("claude did not say which tools it started with")?;
    for key in ["tools", "mcp_servers"] {
        if init[key].as_array().is_none_or(|list| !list.is_empty()) {
            bail!("claude did not start without {key}; its answer was dropped");
        }
    }
    let result = result.context("claude gave no result")?;
    let text = result["result"].as_str().unwrap_or("").trim();
    if result["is_error"] == true || result["subtype"] != "success" {
        bail!("claude gave no answer: {text}");
    }
    Ok(OneshotResponse {
        ok: true,
        text: Some(text.to_owned()),
        model: init["model"].as_str().map(str::to_owned),
        usage: Some(AskUsage::of(&result["usage"])),
        cost_usd: result["total_cost_usd"].as_f64(),
        error: None,
    })
}

fn bad_request(msg: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(OneshotResponse {
            ok: false,
            error: Some(msg.to_string()),
            ..Default::default()
        }),
    )
        .into_response()
}

/// Run the child and read its stdout. Errors carry stderr's tail — a failing
/// `claude` (not logged in, unknown model) says why there.
async fn run_claude_print(
    argv: &[String],
    model: Option<&str>,
    prompt: &str,
    session_id: &str,
    no_tools: bool,
    report: bool,
) -> anyhow::Result<String> {
    use anyhow::Context;

    let (bin, base) = argv.split_first().context("argv must be non-empty")?;
    let mut cmd = Command::new(bin);
    // The prompt goes on STDIN, never in argv. It carries text an agent wrote,
    // and argv[0] is whatever the client resolved — on Windows that can be
    // `cmd.exe /c claude`, where a quote in the prompt ends cmd's quoting and
    // the rest is a command. stdin has no such grammar, so the whole class is
    // gone regardless of the launcher.
    cmd.args(base).args(["--print", "--session-id", session_id]);
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    if no_tools {
        // --tools only removes built-ins; strict empty MCP removes external
        // tools too. Keep subscription auth (do NOT use --bare).
        cmd.args([
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            "{\"mcpServers\":{}}",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--settings",
            // The CLI deletes old transcripts whenever it starts; a run nobody
            // asked for must not (see `super::init::keep_transcripts`).
            "{\"disableAllHooks\":true,\"cleanupPeriodDays\":36500}",
        ]);
    } else {
        cmd.args(["--settings", "{\"cleanupPeriodDays\":36500}"]);
    }
    if report {
        cmd.args(["--output-format", "stream-json", "--verbose"]);
        // Nothing reads this prompt again, and writing the cache costs up to
        // twice the input price.
        cmd.env("DISABLE_PROMPT_CACHING", "1");
    }
    let cap = if report {
        MAX_REPORT_OUTPUT_BYTES
    } else {
        MAX_OUTPUT_BYTES
    } as u64;
    let mut child = cmd
        // Home, not a repo: a one-shot has no project context to pick up.
        .current_dir(super::heartbeat::home_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window()
        .spawn()
        .context("spawning claude for one-shot")?;

    // Write the prompt and CLOSE stdin before reading: `--print` reads to EOF,
    // so holding the handle open would deadlock exactly like an undrained pipe.
    {
        let mut stdin = child.stdin.take().context("one-shot: no stdin")?;
        stdin.write_all(prompt.as_bytes()).await?;
        let _ = stdin.shutdown().await;
    }

    // Both pipes drain CONCURRENTLY. Reading stdout to EOF first would hang any
    // child that fills the 64 KiB stderr buffer: it blocks in write(2), so it
    // never exits, so stdout never reaches EOF, and the whole call burns its
    // timeout instead of returning the answer it already produced.
    let stdout = child.stdout.take().context("one-shot: no stdout")?;
    let stderr = child.stderr.take().context("one-shot: no stderr")?;
    let read_capped = |r: tokio::process::ChildStdout| async move {
        let mut buf = Vec::new();
        let _ = r.take(cap).read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).to_string()
    };
    let read_capped_err = |r: tokio::process::ChildStderr| async move {
        let mut buf = Vec::new();
        let _ = r.take(MAX_OUTPUT_BYTES as u64).read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).to_string()
    };
    let (out, err_text) = tokio::join!(read_capped(stdout), read_capped_err(stderr));
    let status = child.wait().await.context("waiting for claude")?;
    if !status.success() {
        let tail: String = err_text
            .trim()
            .chars()
            .rev()
            .take(300)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        anyhow::bail!("claude exited {status}: {tail}");
    }
    Ok(out)
}

/// POST /oneshot — one headless turn, text back, no session recorded.
pub async fn handle(State(state): State<ApiState>, Json(req): Json<OneshotRequest>) -> Response {
    if req.argv.is_empty() {
        return bad_request("argv must be non-empty");
    }
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return bad_request("prompt must be non-empty");
    }
    if (req.report && prompt.len() > MAX_REPORT_PROMPT_BYTES)
        || (!req.report && prompt.chars().count() > MAX_PROMPT_CHARS)
    {
        return bad_request("prompt too long");
    }
    let model = match req.model.as_deref() {
        Some(m) if !m.trim().is_empty() => m.trim().to_string(),
        _ => DEFAULT_MODEL.to_string(),
    };
    let timeout_secs = req
        .timeout_secs
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .min(MAX_TIMEOUT_SECS);

    // Pin + suppress: the hooks this run fires must not become a session.
    let sid = uuid::Uuid::new_v4().to_string();
    state.store.mark_heartbeat(&sid);
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        run_claude_print(
            &req.argv,
            if req.harness_default {
                None
            } else {
                Some(&model)
            },
            prompt,
            &sid,
            req.no_tools || req.report,
            req.report,
        ),
    )
    .await;
    // The child has exited (or been killed on timeout via kill_on_drop), so
    // every hook it fires has already arrived; stop suppressing the id.
    state.store.unmark_heartbeat(&sid);

    match outcome {
        Ok(Ok(out)) if req.report => Json(reported(&out).unwrap_or_else(|err| OneshotResponse {
            error: Some(format!("{err:#}")),
            ..Default::default()
        }))
        .into_response(),
        Ok(Ok(text)) => Json(OneshotResponse {
            ok: true,
            text: Some(text),
            ..Default::default()
        })
        .into_response(),
        Ok(Err(err)) => Json(OneshotResponse {
            error: Some(format!("{err:#}")),
            ..Default::default()
        })
        .into_response(),
        Err(_) => Json(OneshotResponse {
            error: Some(format!("timed out after {timeout_secs}s")),
            ..Default::default()
        })
        .into_response(),
    }
}

#[cfg(all(test, unix))]
mod summary_tests {
    use super::*;
    // Consume stdin like the real CLI before echoing argv, so the fixture cannot
    // exit while run_claude_print is still writing the prompt. No auth/model/session.
    #[tokio::test]
    async fn summary_no_tools_reaches_the_process_and_null_omits_model() {
        let argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            r#"cat >/dev/null; printf '%s\n' "$@""#.into(),
            "fake-cli".into(),
        ];
        let out = run_claude_print(&argv, None, "data", "fake-session", true, false)
            .await
            .unwrap();
        assert!(out.contains("--tools"));
        assert!(out.contains("--strict-mcp-config"));
        assert!(out.contains("mcpServers"));
        assert!(out.contains(r#"{"disableAllHooks":true,"cleanupPeriodDays":36500}"#));
        assert!(!out.contains("--model"));
        let ordinary = run_claude_print(&argv, Some("haiku"), "data", "fake-session", false, false)
            .await
            .unwrap();
        assert!(ordinary.contains("haiku"));
        assert!(!ordinary.contains("--tools"));
    }

    /// A `report` answer counts only when the CLI itself says it started
    /// with no tool and no MCP server.
    #[test]
    fn a_report_needs_the_cli_to_confirm_it_has_no_tools() {
        let run = |init: &str, result: &str| reported(&format!("{init}\nnoise\n{result}\n"));
        let bare =
            r#"{"type":"system","subtype":"init","tools":[],"mcp_servers":[],"model":"haiku-x"}"#;
        let good = r#"{"type":"result","subtype":"success","is_error":false,"result":" Because. ","total_cost_usd":0.02,"usage":{"input_tokens":9,"output_tokens":3}}"#;
        let answer = run(bare, good).unwrap();
        assert_eq!(answer.text.as_deref(), Some("Because."));
        assert_eq!(answer.model.as_deref(), Some("haiku-x"));
        assert_eq!(answer.usage.unwrap().input_tokens, 9);
        assert_eq!(answer.cost_usd, Some(0.02));
        for init in [
            r#"{"type":"system","subtype":"init","tools":["Bash"],"mcp_servers":[]}"#,
            r#"{"type":"system","subtype":"init","tools":[],"mcp_servers":[{"name":"x"}]}"#,
            r#"{"type":"system","subtype":"init","tools":[]}"#,
            "",
        ] {
            assert!(run(init, good).is_err(), "{init}");
        }
        assert!(run(bare, "").is_err());
        let failed = r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#;
        assert!(run(bare, failed).is_err());
    }

    #[tokio::test]
    async fn a_report_runs_without_tools_and_asks_for_events() {
        let argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            r#"cat >/dev/null; printf '%s\n' "$@" "uncached=$DISABLE_PROMPT_CACHING""#.into(),
            "fake-cli".into(),
        ];
        let out = run_claude_print(&argv, Some("haiku"), "data", "fake-session", true, true)
            .await
            .unwrap();
        for flag in [
            "--tools",
            "--strict-mcp-config",
            "stream-json",
            "--verbose",
            "uncached=1",
        ] {
            assert!(out.contains(flag), "{flag}");
        }
    }
}
