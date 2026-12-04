//! Google Antigravity CLI (`agy`) usage:
//!
//! 1. **Per-model token totals** read from disk with no live session:
//!    Antigravity CLI records every conversation step in
//!    `~/.gemini/antigravity-cli/brain/<conversation-id>/.system_generated/logs/transcript.jsonl`.
//!    Each `PLANNER_RESPONSE` line carries `model`, `input_tokens`,
//!    `cache_read_tokens`, `output_tokens`, and `created_at`.
//! 2. **Account quota windows (5-hour & weekly)** read via the unmodified
//!    `agy` CLI's official headless `/usage` command:
//!    `agy --print "/usage" --output-format json`.
//!    This never touches credentials or makes direct API calls, creates no
//!    conversation, runs 0 LLM turns, and consumes 0 tokens.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use directories::BaseDirs;
use serde_json::Value;
use time::OffsetDateTime;
use tokio::process::Command;

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use crate::session::account_usage::{AccountUsage, ModelWindow, UsageError, UsageFailure};

/// Antigravity's 5-hour quota window length in minutes.
pub const FIVE_HOUR_MINUTES: u64 = 5 * 60;
/// Antigravity's weekly quota window length in minutes.
pub const SEVEN_DAY_MINUTES: u64 = 7 * 24 * 60;
/// Maximum time to wait for `agy --print "/usage" --output-format json`.
const CLI_USAGE_TIMEOUT: Duration = Duration::from_secs(20);
/// Bound on stdout/stderr read from the `/usage` probe.
const MAX_CLI_OUTPUT_BYTES: usize = 256 * 1024;

/// Whether the resolved `agy` launcher exists on disk (as resolved by
/// `resolve_provider_bin("antigravity")`, which returns a full path when
/// installed or configured and bare `"agy"` only when missing).
pub fn cli_available(bin: &str) -> bool {
    let trimmed = bin.trim();
    !trimmed.is_empty() && Path::new(trimmed).is_file()
}

/// Short display label for a secondary quota group (e.g. `"Claude and GPT models"`
/// -> `"Claude & GPT"`).
fn short_group_label(name: &str) -> String {
    let trimmed = name.trim();
    let without_suffix = trimmed
        .strip_suffix(" models")
        .or_else(|| trimmed.strip_suffix(" Models"))
        .unwrap_or(trimmed);
    without_suffix.replace(" and ", " & ")
}

/// Parse an RFC3339 reset timestamp into epoch seconds, treating epoch 0
/// (`1970-01-01T00:00:00Z`, which `agy` emits for untouched 100%-remaining
/// buckets) as absent.
fn parse_reset_time(raw: Option<&str>) -> Option<i64> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let ts = OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .ok()?
        .unix_timestamp();
    (ts > 0).then_some(ts)
}

fn used_pct_from_remaining(remaining_fraction: f64) -> Option<f64> {
    if !remaining_fraction.is_finite() {
        return None;
    }
    Some(((1.0 - remaining_fraction) * 100.0).clamp(0.0, 100.0))
}

fn classify_cli_error(detail: String) -> UsageError {
    let lower = detail.to_ascii_lowercase();
    let kind = if lower.contains("auth")
        || lower.contains("login")
        || lower.contains("log in")
        || lower.contains("sign in")
        || lower.contains("unauthorized")
        || lower.contains("unauthenticated")
        || lower.contains("expired")
    {
        UsageFailure::NeedsReauth
    } else if lower.contains("no credentials") || lower.contains("not signed in") {
        UsageFailure::NoCredentials
    } else {
        UsageFailure::Unreachable
    };
    UsageError { kind, detail }
}

/// Parse the JSON output of `agy --print "/usage" --output-format json` into
/// Workspacer's shared [`AccountUsage`] shape.
pub fn parse_cli_usage(stdout: &str, now: OffsetDateTime) -> Result<AccountUsage, UsageError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(UsageError {
            kind: UsageFailure::Unreachable,
            detail: "agy /usage produced no output".into(),
        });
    }
    let root: Value = serde_json::from_str(trimmed).map_err(|err| {
        classify_cli_error(format!(
            "could not parse agy /usage JSON: {err}: {}",
            trimmed.chars().take(160).collect::<String>()
        ))
    })?;
    if let Some(status) = root.get("status").and_then(Value::as_str) {
        if !status.eq_ignore_ascii_case("SUCCESS") {
            let msg = root
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| root.get("response").and_then(Value::as_str))
                .unwrap_or(status)
                .trim()
                .to_owned();
            return Err(classify_cli_error(format!(
                "agy /usage returned {status}: {msg}"
            )));
        }
    }
    let groups = root
        .pointer("/command/data/groups")
        .and_then(Value::as_array)
        .ok_or_else(|| UsageError {
            kind: UsageFailure::Unreachable,
            detail: "agy /usage reply did not include command.data.groups".into(),
        })?;
    if groups.is_empty() {
        return Err(UsageError {
            kind: UsageFailure::Unreachable,
            detail: "agy /usage returned no quota groups".into(),
        });
    }

    // Primary group: the Gemini Models group (fallback: first group).
    let primary_ix = groups
        .iter()
        .position(|g| {
            g.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.to_ascii_lowercase().contains("gemini"))
                || g.get("buckets")
                    .and_then(Value::as_array)
                    .is_some_and(|bs| {
                        bs.iter().any(|b| {
                            b.get("id")
                                .and_then(Value::as_str)
                                .is_some_and(|id| id.starts_with("gemini-"))
                        })
                    })
        })
        .unwrap_or(0);

    let mut five_hour_pct = None;
    let mut five_hour_resets_at = None;
    let mut seven_day_pct = None;
    let mut seven_day_resets_at = None;
    let mut model_windows = Vec::new();

    for (ix, group) in groups.iter().enumerate() {
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        if ix == primary_ix {
            for b in buckets {
                let window = b.get("window").and_then(Value::as_str).unwrap_or("");
                let id = b.get("id").and_then(Value::as_str).unwrap_or("");
                let pct = b
                    .get("remaining_fraction")
                    .and_then(Value::as_f64)
                    .and_then(used_pct_from_remaining);
                let resets_at = parse_reset_time(b.get("reset_time").and_then(Value::as_str));
                if window == "5h" || id.ends_with("-5h") {
                    five_hour_pct = pct;
                    five_hour_resets_at = resets_at;
                } else if window == "weekly" || id.ends_with("-weekly") {
                    seven_day_pct = pct;
                    seven_day_resets_at = resets_at;
                }
            }
        } else {
            let label = group
                .get("name")
                .and_then(Value::as_str)
                .map(short_group_label)
                .unwrap_or_default();
            if label.is_empty() {
                continue;
            }
            for b in buckets {
                let window = b.get("window").and_then(Value::as_str).unwrap_or("");
                let id = b.get("id").and_then(Value::as_str).unwrap_or("");
                if window != "weekly" && !id.ends_with("-weekly") {
                    continue;
                }
                let Some(pct) = b
                    .get("remaining_fraction")
                    .and_then(Value::as_f64)
                    .and_then(used_pct_from_remaining)
                else {
                    continue;
                };
                let resets_at = parse_reset_time(b.get("reset_time").and_then(Value::as_str));
                if resets_at.is_some() || pct > 0.0 {
                    model_windows.push(ModelWindow {
                        name: label.clone(),
                        pct,
                        resets_at,
                    });
                }
            }
        }
    }

    if five_hour_pct.is_none() && seven_day_pct.is_none() && model_windows.is_empty() {
        return Err(UsageError {
            kind: UsageFailure::Unreachable,
            detail: "agy /usage groups carried no readable quota buckets".into(),
        });
    }

    Ok(AccountUsage {
        five_hour_pct,
        five_hour_resets_at,
        seven_day_pct,
        seven_day_resets_at,
        monthly_pct: None,
        monthly_resets_at: None,
        out_of_credits: None,
        model_windows,
        fetched_at: now,
    })
}

/// Ask the user's unmodified `agy` CLI for its `/usage` summary.
/// Never reads credentials directly; consumes 0 LLM turns and 0 tokens.
pub async fn fetch_cli_usage(bin: &str) -> Result<AccountUsage, UsageError> {
    let mut cmd = Command::new(bin);
    cmd.args(["--print", "/usage", "--output-format", "json"])
        .scrub_host_authority()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .no_console_window();

    let child = cmd.spawn().map_err(|err| UsageError {
        kind: UsageFailure::Unreachable,
        detail: format!("could not launch `{bin} --print /usage`: {err}"),
    })?;

    let output = tokio::time::timeout(CLI_USAGE_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| UsageError {
            kind: UsageFailure::Unreachable,
            detail: format!(
                "`{bin} --print /usage` timed out after {}s",
                CLI_USAGE_TIMEOUT.as_secs()
            ),
        })?
        .map_err(|err| UsageError {
            kind: UsageFailure::Unreachable,
            detail: format!("`{bin} --print /usage` failed: {err}"),
        })?;

    let stdout_slice = &output.stdout[..output.stdout.len().min(MAX_CLI_OUTPUT_BYTES)];
    let stderr_slice = &output.stderr[..output.stderr.len().min(MAX_CLI_OUTPUT_BYTES)];
    let stdout = String::from_utf8_lossy(stdout_slice);
    let stderr = String::from_utf8_lossy(stderr_slice);

    if !output.status.success() {
        let msg = if !stderr.trim().is_empty() {
            stderr.trim().to_owned()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_owned()
        } else {
            format!("exited with status {}", output.status)
        };
        return Err(classify_cli_error(format!(
            "`{bin} --print /usage` failed: {}",
            msg.chars().take(240).collect::<String>()
        )));
    }

    parse_cli_usage(&stdout, OffsetDateTime::now_utc())
}

/// Per-model token usage folded from Antigravity CLI transcripts.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct AntigravityModelUsage {
    pub model: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
}

impl AntigravityModelUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.output_tokens)
    }
}

/// Folded on-disk usage across all local Antigravity CLI conversations.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AntigravityUsage {
    pub by_model: Vec<AntigravityModelUsage>,
    pub totals: AntigravityModelUsage,
    pub sessions: u64,
    pub first_event_at: Option<String>,
    pub last_event_at: Option<String>,
    pub source: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AntigravityUsageError {
    NoHome,
    NoStore,
    Unreadable,
}

impl std::fmt::Display for AntigravityUsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoHome => "no home directory",
            Self::NoStore => "antigravity has recorded no sessions here",
            Self::Unreadable => "antigravity's transcript directory could not be read",
        })
    }
}

/// `~/.gemini/antigravity-cli/brain`.
fn brain_dir() -> Option<PathBuf> {
    Some(
        BaseDirs::new()?
            .home_dir()
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain"),
    )
}

/// Fold all local Antigravity CLI transcripts.
pub fn read_from_disk() -> Result<AntigravityUsage, AntigravityUsageError> {
    let dir = brain_dir().ok_or(AntigravityUsageError::NoHome)?;
    if !dir.is_dir() {
        return Err(AntigravityUsageError::NoStore);
    }
    read_brain_dir(&dir)
}

/// [`read_from_disk`] against an explicit `brain/` directory for unit tests.
pub fn read_brain_dir(brain: &Path) -> Result<AntigravityUsage, AntigravityUsageError> {
    let entries = std::fs::read_dir(brain).map_err(|_| AntigravityUsageError::Unreadable)?;
    let mut by_model: BTreeMap<String, AntigravityModelUsage> = BTreeMap::new();
    let mut sessions: u64 = 0;
    let mut first_event_at: Option<String> = None;
    let mut last_event_at: Option<String> = None;

    for entry in entries.flatten() {
        let path = entry
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if !path.is_file() {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let mut session_had_usage = false;
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.contains("_tokens") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let input = v.get("input_tokens").and_then(Value::as_u64);
            let cache_read = v.get("cache_read_tokens").and_then(Value::as_u64);
            let output = v.get("output_tokens").and_then(Value::as_u64);
            if input.is_none() && cache_read.is_none() && output.is_none() {
                continue;
            }
            session_had_usage = true;
            let model = v
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_owned();
            let e = by_model
                .entry(model.clone())
                .or_insert_with(|| AntigravityModelUsage {
                    model,
                    ..Default::default()
                });
            e.requests += 1;
            e.input_tokens = e.input_tokens.saturating_add(input.unwrap_or(0));
            e.cache_read_tokens = e.cache_read_tokens.saturating_add(cache_read.unwrap_or(0));
            e.output_tokens = e.output_tokens.saturating_add(output.unwrap_or(0));

            if let Some(ts) = v
                .get("created_at")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                match &first_event_at {
                    None => first_event_at = Some(ts.to_owned()),
                    Some(cur) if ts < cur.as_str() => first_event_at = Some(ts.to_owned()),
                    _ => {}
                }
                match &last_event_at {
                    None => last_event_at = Some(ts.to_owned()),
                    Some(cur) if ts > cur.as_str() => last_event_at = Some(ts.to_owned()),
                    _ => {}
                }
            }
        }
        if session_had_usage {
            sessions += 1;
        }
    }

    if sessions == 0 {
        return Err(AntigravityUsageError::NoStore);
    }

    let mut totals = AntigravityModelUsage::default();
    for m in by_model.values() {
        totals.requests = totals.requests.saturating_add(m.requests);
        totals.input_tokens = totals.input_tokens.saturating_add(m.input_tokens);
        totals.cache_read_tokens = totals.cache_read_tokens.saturating_add(m.cache_read_tokens);
        totals.output_tokens = totals.output_tokens.saturating_add(m.output_tokens);
    }

    Ok(AntigravityUsage {
        by_model: by_model.into_values().collect(),
        totals,
        sessions,
        first_event_at,
        last_event_at,
        source: brain.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_per_model_tokens_and_sessions_from_transcript_jsonl() {
        let tmp = tempfile::tempdir().unwrap();
        let s1 = tmp
            .path()
            .join("conv-1")
            .join(".system_generated")
            .join("logs");
        let s2 = tmp
            .path()
            .join("conv-2")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&s1).unwrap();
        std::fs::create_dir_all(&s2).unwrap();

        std::fs::write(
            s1.join("transcript.jsonl"),
            concat!(
                "{\"step_index\":0,\"type\":\"USER_INPUT\",\"created_at\":\"2026-11-20T18:00:00Z\",\"content\":\"hi\"}\n",
                "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-20T18:00:05Z\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":1000,\"cache_read_tokens\":5000,\"output_tokens\":200}\n",
                "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-20T18:01:00Z\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":500,\"cache_read_tokens\":6000,\"output_tokens\":100}\n",
                "{malformed json line}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            s2.join("transcript.jsonl"),
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-20T19:00:00Z\",\"model\":\"gemini-3.8-flash-medium\",\"input_tokens\":300,\"cache_read_tokens\":0,\"output_tokens\":50}\n",
        )
        .unwrap();

        let u = read_brain_dir(tmp.path()).unwrap();
        assert_eq!(u.sessions, 2);
        assert_eq!(u.totals.requests, 3);
        assert_eq!(u.totals.input_tokens, 1800);
        assert_eq!(u.totals.cache_read_tokens, 11000);
        assert_eq!(u.totals.output_tokens, 350);
        assert_eq!(u.totals.total_tokens(), 13150);
        assert_eq!(u.first_event_at.as_deref(), Some("2026-11-20T18:00:05Z"));
        assert_eq!(u.last_event_at.as_deref(), Some("2026-11-20T19:00:00Z"));
        assert_eq!(u.by_model.len(), 2);
        assert_eq!(u.by_model[0].model, "gemini-3.8-flash-medium");
        assert_eq!(u.by_model[1].model, "gemini-4-neon-high");
        assert_eq!(u.by_model[1].requests, 2);
    }

    #[test]
    fn empty_brain_dir_reports_no_store() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            read_brain_dir(tmp.path()).unwrap_err(),
            AntigravityUsageError::NoStore
        );
    }

    #[test]
    fn parses_live_agy_cli_usage_json_shape() {
        // Verbatim structure captured live from `agy 1.5.15 --print "/usage" --output-format json`.
        let raw = r#"{"conversation_id":"","status":"SUCCESS","duration_seconds":0,"num_turns":0,"usage":{"input_tokens":0,"output_tokens":0,"total_tokens":0},"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.9322432279586792,"reset_time":"2026-12-11T16:56:01Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.7289726734161377,"reset_time":"2026-12-04T21:56:01Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#;
        let now = OffsetDateTime::now_utc();
        let u = parse_cli_usage(raw, now).unwrap();
        assert!((u.five_hour_pct.unwrap() - 27.10273265838623).abs() < 1e-6);
        assert!((u.seven_day_pct.unwrap() - 6.77567720413208).abs() < 1e-6);
        assert_eq!(u.five_hour_resets_at, Some(1_796_421_361));
        assert_eq!(u.seven_day_resets_at, Some(1_797_008_161));
        assert!(u.monthly_pct.is_none());
        // Untouched 3p bucket (100% remaining, epoch-0 reset) is omitted.
        assert!(u.model_windows.is_empty());
    }

    #[test]
    fn active_secondary_group_maps_to_model_window() {
        let raw = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.8,"reset_time":"2026-12-04T21:56:01Z"},{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.9,"reset_time":"2026-12-11T16:56:01Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":0.6,"reset_time":"2026-12-11T16:56:01Z"}]}]}}}"#;
        let u = parse_cli_usage(raw, OffsetDateTime::now_utc()).unwrap();
        assert_eq!(u.model_windows.len(), 1);
        assert_eq!(u.model_windows[0].name, "Claude & GPT");
        assert!((u.model_windows[0].pct - 40.0).abs() < 1e-6);
        assert_eq!(u.model_windows[0].resets_at, Some(1_797_008_161));
    }

    #[test]
    fn auth_failure_classifies_as_needs_reauth() {
        let err = parse_cli_usage(
            r#"{"status":"ERROR","error":"Unauthenticated: please sign in again"}"#,
            OffsetDateTime::now_utc(),
        )
        .unwrap_err();
        assert_eq!(err.kind, UsageFailure::NeedsReauth);
    }
}
