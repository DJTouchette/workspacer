//! Live statusLine telemetry and the context-health reading derived from it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use super::{Capabilities, Provider};

/// JSON numbers cannot carry the nanosecond-seeded telemetry epoch through Go's
/// `float64` or JavaScript's `number` without collapsing adjacent values. Keep
/// the in-process value as `u64`, but put its decimal digits on the wire.
mod u64_decimal_string {
    use serde::{de, Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(value: &u64, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<u64, D::Error>
    where
        D: Deserializer<'de>,
    {
        // Accept the old numeric form when Rust reads an in-memory/legacy row;
        // every newly serialized public value is the exact string form above.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            String(String),
            Number(u64),
        }
        match Wire::deserialize(deserializer)? {
            Wire::String(value) => value.parse().map_err(de::Error::custom),
            Wire::Number(value) => Ok(value),
        }
    }
}

/// Live telemetry from Claude Code's `statusLine` command.
///
/// This is a *different channel* from hooks: Claude pipes this JSON only to the
/// configured `statusLine` command (claudemon's forwarder posts a copy to
/// `/statusline`). It carries context-window %, cumulative cost, and the 5h/7d
/// rate-limit windows — none of which appear in hook payloads or the transcript.
/// Every field is optional because Claude omits some (e.g. `rate_limits` only
/// exists for Pro/Max accounts after the first API response).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatusLine {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_display: Option<String>,
    /// Reasoning-effort level in force, when the provider confirms one (Codex's
    /// `thread/settings/updated`). Claude publishes its effective effort nowhere,
    /// so this stays absent there and the composer falls back to what it asked
    /// for. Rides the status line for the same reason `model_display` does: it's
    /// live provider truth, and it follows a change made in the provider's TUI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// `context_window.used_percentage` (0–100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_size: Option<u64>,
    /// Why a provider-reported window has no active-occupancy percentage yet.
    /// Legacy Codex token-usage frames carry only cumulative billing counters,
    /// so presenting those as the numerator would manufacture a false meter.
    /// The explicit state lets clients say they are waiting for a current
    /// request instead of silently drawing nothing (or, worse, guessing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage_state: Option<ContextUsageState>,
    /// A context-occupancy sample that is safe to use for health decisions.
    /// Unlike the display fields above, this exists only when the provider
    /// supplied the active numerator and effective denominator together. The
    /// session store stamps provider/epoch provenance before publishing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_health: Option<ContextHealth>,
    /// Internal tri-state companion for `context_health`: false means this
    /// status tick carried no context observation and should retain the last
    /// sample; true + `None` means a newer partial/null observation explicitly
    /// invalidated it. Consumed by SessionStore and never persisted or wired.
    #[serde(skip)]
    pub context_health_updated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_output_tokens: Option<u64>,
    /// The cache-read subset of `total_input_tokens`, when the provider reports
    /// one. Codex does (`cachedInputTokens` on both its wire shapes, and
    /// `cached_input_tokens` in the rollout file), and the daemon already used
    /// it to discount the cost estimate; carrying it here is what lets a client
    /// SHOW the split rather than only be billed by it.
    ///
    /// Claude's statusLine payload carries no cache figures at all, so this
    /// stays `None` there and the desktop reads the itemized transcript split
    /// (`Usage::cache`) instead. `None` means "not reported", never "nothing
    /// was cached".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// `cost.total_cost_usd` — Claude's own authoritative session cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// `rate_limits.five_hour.used_percentage` (0–100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour_pct: Option<f64>,
    /// Unix epoch seconds the 5h window resets at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour_resets_at: Option<i64>,
    /// How long the 5h window is, in minutes. See [`CLAUDE_FIVE_HOUR_WINDOW_MINUTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour_window_minutes: Option<u64>,
    /// `rate_limits.seven_day.used_percentage` (0–100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day_pct: Option<f64>,
    /// Unix epoch seconds the 7d window resets at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day_resets_at: Option<i64>,
    /// How long the weekly window is, in minutes. See [`CLAUDE_SEVEN_DAY_WINDOW_MINUTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day_window_minutes: Option<u64>,
    /// Monthly overage/credit window utilization (0–100). Sourced from Claude's
    /// stream `overage` `rateLimitType`; absent for the interactive statusLine
    /// (which carries only 5h/7d) and for providers without a monthly window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_pct: Option<f64>,
    /// Unix epoch seconds the monthly overage window resets at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_resets_at: Option<i64>,
    /// How long the monthly overage window is, in minutes. Stays `None` for
    /// Claude: a calendar month is 28-31 days and no source spells it out, so
    /// clients show that window without a duration rather than a made-up one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_window_minutes: Option<u64>,
    /// Human warning message when a window crosses its warning threshold
    /// (Claude's `status: allowed_warning`). Cleared when comfortable again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_warning: Option<String>,
    /// The monthly overage is disabled for lack of credits (Claude's
    /// `overageDisabledReason: out_of_credits`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overage_out_of_credits: Option<bool>,
    /// Session capabilities from the stream `init` frame (stream only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
    /// When the daemon received this line, so clients can age out stale data.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub received_at: Option<OffsetDateTime>,
}

/// What a session has used so far, all its lives together.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Used {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

impl From<&StatusLine> for Used {
    fn from(line: &StatusLine) -> Self {
        Used {
            model: line.model_display.clone(),
            input_tokens: line.total_input_tokens,
            output_tokens: line.total_output_tokens,
            cached_input_tokens: line.cached_input_tokens,
            cost_usd: line.cost_usd,
        }
    }
}

impl From<Used> for StatusLine {
    fn from(used: Used) -> Self {
        StatusLine {
            model_display: used.model,
            total_input_tokens: used.input_tokens,
            total_output_tokens: used.output_tokens,
            cached_input_tokens: used.cached_input_tokens,
            cost_usd: used.cost_usd,
            ..Default::default()
        }
    }
}

/// Runtime-confirmed active-context occupancy. This is intentionally separate
/// from the display-oriented `context_used_pct` / `context_window_size` pair:
/// managed-provider display can fall back to a model table, while an automatic
/// health wake must never do so.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextHealth {
    pub used_tokens: u64,
    pub window_tokens: u64,
    pub used_pct: f64,
    /// Currently always `"runtime"`; explicit so consumers fail closed if a
    /// future producer introduces requested/catalog/provisional provenance.
    pub window_source: String,
    #[serde(with = "time::serde::rfc3339")]
    /// When claudemon received/constructed this sample. This is a freshness
    /// clock, not a provider-origin ordering key: Claude statusLine and live
    /// Codex app-server usage do not expose a trustworthy source timestamp.
    pub observed_at: OffsetDateTime,
    /// Advances at provider/session/model ownership boundaries.
    #[serde(with = "u64_decimal_string")]
    pub epoch: u64,
    /// Provider that owned this sample (for example `codex` or `claude`).
    pub provider: Provider,
}

/// Explicit display state for a context window whose current occupancy is not
/// yet available. Absence means no special state, not that usage is zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextUsageState {
    WaitingForRuntimeUsage,
}

/// Claude's account windows are named by their length rather than carrying it:
/// `five_hour` is 300 minutes and `seven_day` is 10080. Nothing on Claude's
/// wire spells the duration out, so the daemon stamps it from the window's own
/// name and every client reads the same `*_window_minutes` field that Codex
/// fills from its own `windowDurationMins`.
pub const CLAUDE_FIVE_HOUR_WINDOW_MINUTES: u64 = 300;
/// See [`CLAUDE_FIVE_HOUR_WINDOW_MINUTES`].
pub const CLAUDE_SEVEN_DAY_WINDOW_MINUTES: u64 = 10_080;

impl StatusLine {
    /// Extract the fields we care about from Claude Code's raw statusLine JSON.
    /// Tolerant of missing keys — anything absent stays `None`.
    pub fn from_claude_json(v: &Value) -> Self {
        let cw = v.get("context_window");
        let cost = v.get("cost");
        let rl = v.get("rate_limits");
        let five = rl.and_then(|r| r.get("five_hour"));
        let seven = rl.and_then(|r| r.get("seven_day"));
        // The interactive statusLine has historically carried only 5h/7d; read
        // `monthly` best-effort so we pick it up automatically if Claude ever
        // adds it, without depending on it.
        let monthly = rl.and_then(|r| r.get("monthly"));
        StatusLine {
            model_display: v
                .get("model")
                .and_then(|m| m.get("display_name"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            // Claude's statusLine carries no effort field (verified: its stream
            // `init` frame doesn't either). Read it best-effort so we pick it up
            // automatically if that ever changes, without depending on it.
            effort: v.get("effort").and_then(Value::as_str).map(str::to_owned),
            // CLAMPED, because every client renders this straight — the TUI,
            // /m and remote.html all print `context_used_pct` without a bound
            // of their own, and the desktop multiplies it by the window to
            // DERIVE a token count for providers that report none. An
            // out-of-range percentage therefore does not stay a cosmetic
            // oddity: it becomes a session claiming to hold many times what it
            // can. `UsageAcc::status_line` already clamps the percentage it
            // computes for managed providers (`.min(100.0)`); this is the same
            // rule for the one it is handed rather than computes.
            context_used_pct: cw
                .and_then(|c| c.get("used_percentage"))
                .and_then(Value::as_f64)
                .filter(|p| p.is_finite())
                .map(|p| p.clamp(0.0, 100.0)),
            context_window_size: cw
                .and_then(|c| c.get("context_window_size"))
                .and_then(Value::as_u64),
            context_usage_state: None,
            context_health: {
                let window = cw
                    .and_then(|c| c.get("context_window_size"))
                    .and_then(Value::as_u64);
                let current = cw
                    .and_then(|c| c.get("current_usage"))
                    .and_then(Value::as_object);
                let used = current.and_then(|u| {
                    let keys = [
                        "input_tokens",
                        "cache_creation_input_tokens",
                        "cache_read_input_tokens",
                    ];
                    // `{}` is Claude's other unconfirmed startup shape. Require
                    // at least one recognized counter, and reject a recognized
                    // counter with the wrong type instead of coercing it to 0.
                    keys.iter()
                        .any(|key| u.contains_key(*key))
                        .then(|| {
                            keys.iter().try_fold(0u64, |sum, key| match u.get(*key) {
                                Some(value) => value.as_u64().and_then(|n| sum.checked_add(n)),
                                None => Some(sum),
                            })
                        })
                        .flatten()
                });
                match (used, window) {
                    (Some(used), Some(window)) if window > 0 && used <= window => {
                        Some(ContextHealth {
                            used_tokens: used,
                            window_tokens: window,
                            used_pct: used as f64 / window as f64 * 100.0,
                            window_source: "runtime".to_string(),
                            observed_at: OffsetDateTime::now_utc(),
                            epoch: 0,
                            // Unstamped (wire `""`): the store stamps the
                            // owning session's provider before publishing.
                            provider: Provider::Unknown(String::new()),
                        })
                    }
                    _ => None,
                }
            },
            // A context_window object is a complete Claude status observation.
            // Its real pre-first-message shape has `current_usage: null`; that
            // explicitly means "no runtime numerator yet", never confirmed 0%.
            context_health_updated: cw.is_some(),
            total_input_tokens: cw
                .and_then(|c| c.get("total_input_tokens"))
                .and_then(Value::as_u64),
            // Claude's statusLine payload carries no cache figures. Read the
            // field best-effort so we pick it up if that ever changes, and stay
            // `None` meanwhile. The desktop reads the itemized transcript
            // split for Claude, which the status line could not supply anyway.
            cached_input_tokens: cw
                .and_then(|c| c.get("cache_read_input_tokens"))
                .and_then(Value::as_u64),
            total_output_tokens: cw
                .and_then(|c| c.get("total_output_tokens"))
                .and_then(Value::as_u64),
            cost_usd: cost
                .and_then(|c| c.get("total_cost_usd"))
                .and_then(Value::as_f64),
            five_hour_pct: five
                .and_then(|f| f.get("used_percentage"))
                .and_then(Value::as_f64),
            five_hour_resets_at: five
                .and_then(|f| f.get("resets_at"))
                .and_then(Value::as_i64),
            five_hour_window_minutes: five.map(|_| CLAUDE_FIVE_HOUR_WINDOW_MINUTES),
            seven_day_pct: seven
                .and_then(|s| s.get("used_percentage"))
                .and_then(Value::as_f64),
            seven_day_resets_at: seven
                .and_then(|s| s.get("resets_at"))
                .and_then(Value::as_i64),
            seven_day_window_minutes: seven.map(|_| CLAUDE_SEVEN_DAY_WINDOW_MINUTES),
            monthly_pct: monthly
                .and_then(|m| m.get("used_percentage"))
                .and_then(Value::as_f64),
            monthly_resets_at: monthly
                .and_then(|m| m.get("resets_at"))
                .and_then(Value::as_i64),
            monthly_window_minutes: None,
            // The interactive statusLine JSON doesn't carry warning/overage
            // status or capabilities — those ride the stream events only.
            rate_limit_warning: None,
            overage_out_of_credits: None,
            capabilities: None,
            received_at: Some(OffsetDateTime::now_utc()),
        }
    }
}
