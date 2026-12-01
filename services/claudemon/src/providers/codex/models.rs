//! Model listing: a throwaway stdio `codex app-server` asked for `model/list`.

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::process::Stdio;

use anyhow::Context;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};

use crate::providers::ModelInfo;

// ── Model listing ────────────────────────────────────────────────────────────

/// List the models Codex offers (cached; see [`crate::providers::cached_or_fetch`]).
pub async fn list_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let (owned_bin, owned_cwd) = (bin.to_owned(), cwd.to_owned());
    crate::providers::cached_or_refresh(format!("codex:{bin}"), async move {
        fetch_models(&owned_bin, &owned_cwd).await
    })
    .await
}

/// Live query: boot a throwaway `codex app-server`, `initialize`, ask for the
/// catalog via `model/list`, then drop the process. Hidden models are skipped;
/// the rest map to the picker with their `displayName` as label, the
/// server-flagged default marked, and that model's supported reasoning-effort
/// ids preserved. The latter is intentionally live metadata: Codex effort
/// ladders vary by model and evolve with the installed CLI.
pub(super) async fn fetch_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let mut child = Command::new(bin)
        .arg("app-server")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window()
        .spawn()
        .with_context(|| format!("spawning `{bin} app-server`"))?;

    let mut stdin = child.stdin.take().context("codex app-server: no stdin")?;
    let stdout = child.stdout.take().context("codex app-server: no stdout")?;
    let mut lines = BufReader::new(stdout).lines();

    write_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "clientInfo": { "name": "workspacer", "version": "0.1" } }
        }),
    )
    .await?;
    write_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "model/list", "params": {} }),
    )
    .await?;

    // Read until the response to id=2 arrives (or stdout closes). A short overall
    // timeout keeps a wedged binary from hanging the picker.
    let read = async {
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) != Some(2) {
                continue;
            }
            let data = value
                .get("result")
                .and_then(|r| r.get("data"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let models = data
                .iter()
                .filter(|m| !m.get("hidden").and_then(Value::as_bool).unwrap_or(false))
                .filter_map(model_info_from_value)
                .collect::<Vec<_>>();
            return Ok(models);
        }
        anyhow::bail!("codex app-server closed before answering model/list");
    };

    let result = tokio::time::timeout(std::time::Duration::from_secs(10), read)
        .await
        .context("timed out listing codex models")?;
    let _ = child.kill().await;
    let mut models = result?;
    // Optional metadata must not hold an otherwise complete catalog hostage.
    // Dropping the timed-out output future also kills its probe process.
    if let Ok(Ok(output)) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        Command::new(bin)
            .args(["debug", "models", "--bundled"])
            .current_dir(cwd)
            .kill_on_drop(true)
            .scrub_host_authority()
            .no_console_window()
            .output(),
    )
    .await
    {
        if output.status.success() {
            if let Ok(raw) = serde_json::from_slice::<Value>(&output.stdout) {
                for row in raw
                    .get("models")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(id) = row.get("slug").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(model) = models.iter_mut().find(|model| model.id == id) else {
                        continue;
                    };
                    model.default_context_window =
                        row.get("context_window").and_then(Value::as_u64);
                    model.max_context_window =
                        row.get("max_context_window").and_then(Value::as_u64);
                    model.effective_context_window_percent = row
                        .get("effective_context_window_percent")
                        .and_then(Value::as_u64);
                }
            }
        }
    }
    Ok(models)
}

/// Parse one Codex app-server `model/list` row. Kept separate from the process
/// handshake so the model-specific effort contract is easy to regression-test.
pub(super) fn model_info_from_value(model: &Value) -> Option<ModelInfo> {
    let id = model
        .get("model")
        .or_else(|| model.get("id"))
        .and_then(Value::as_str)?
        .to_string();
    let label = model
        .get("displayName")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_string();
    let default = model
        .get("isDefault")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let effort_levels = model
        .get("supportedReasoningEfforts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|effort| {
            effort
                .get("reasoningEffort")
                .or_else(|| effort.get("reasoning_effort"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    // The level a turn runs at when no `-c model_reasoning_effort=` is passed.
    // Per model, and it genuinely varies (verified against the installed CLI:
    // 'medium' for gpt-5.6-sol, 'xhigh' for gpt-5.5), so it can't be a constant.
    let default_effort = model
        .get("defaultReasoningEffort")
        .or_else(|| model.get("default_reasoning_effort"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(ModelInfo {
        id,
        label,
        default,
        effort_levels,
        default_effort,
        default_context_window: None,
        max_context_window: None,
        effective_context_window_percent: None,
    })
}

/// Write one JSON-RPC message as a single newline-delimited line. Used by the
/// stdio-based `list_models` handshake (a throwaway `codex app-server`).
pub(super) async fn write_msg(stdin: &mut ChildStdin, value: &Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    stdin.write_all(&line).await?;
    stdin.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    use crate::providers::ModelInfo;

    #[cfg(unix)]
    #[tokio::test]
    async fn stalled_optional_bundled_catalog_is_killed_without_losing_live_models() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testtmp::dir().join(format!("codex-model-probe-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-codex");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
if [ "$1" = "app-server" ]; then
  read initialize
  read models
  printf '%s\n' '{"id":2,"result":{"data":[{"id":"test","model":"test","displayName":"Test"}]}}'
else
  echo $$ > probe.pid
fi
exec sleep 60
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let models = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            fetch_models(&bin.to_string_lossy(), &dir.to_string_lossy()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "test");
        let pid: i32 = std::fs::read_to_string(dir.join("probe.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("timed-out probe must be killed and reaped");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn model_info_preserves_model_specific_effort_ids() {
        let row = json!({
            "model": "gpt-5.5",
            "displayName": "GPT-5.5",
            "isDefault": true,
            "defaultReasoningEffort": "xhigh",
            "supportedReasoningEfforts": [
                { "reasoningEffort": "low", "description": "Fast" },
                { "reasoningEffort": "medium", "description": "Balanced" },
                { "reasoningEffort": "high", "description": "Deep" },
                { "reasoningEffort": "xhigh", "description": "Extra deep" }
            ]
        });

        assert_eq!(
            model_info_from_value(&row),
            Some(ModelInfo {
                id: "gpt-5.5".into(),
                label: "GPT-5.5".into(),
                default: true,
                effort_levels: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                default_effort: Some("xhigh".into()),
                default_context_window: None,
                max_context_window: None,
                effective_context_window_percent: None,
            })
        );
    }

    /// The default level is per model, not per CLI — verified against the
    /// installed binary, which reports 'medium' for gpt-5.6-sol and 'xhigh' for
    /// gpt-5.5. A row that omits it leaves the composer's "Default" row unnamed
    /// rather than guessing a level.
    #[test]
    fn model_info_default_effort_is_absent_when_the_row_omits_it() {
        let row = json!({ "model": "m", "displayName": "M" });
        assert_eq!(model_info_from_value(&row).unwrap().default_effort, None);
    }
}
