//! Usage accounting for managed sessions: rate-limit snapshots and the
//! running [`UsageAcc`] tally behind the status line.

use serde_json::Value;
use time::OffsetDateTime;

use crate::session::state::{Capabilities, ContextHealth, ContextUsageState, StatusLine, Used};

use super::{context_window_for, AgentUpdate};

pub(crate) fn rate_limits_from(v: &Value) -> Option<AgentUpdate> {
    fn window(w: &Value) -> (Option<f64>, Option<i64>, Option<u64>) {
        let pick = |keys: [&str; 2]| keys.iter().find_map(|k| w.get(*k));
        (
            pick(["usedPercent", "used_percent"]).and_then(Value::as_f64),
            pick(["resetsAt", "resets_at"]).and_then(Value::as_i64),
            pick(["windowDurationMins", "window_minutes"]).and_then(Value::as_u64),
        )
    }
    type Slot = (Option<f64>, Option<i64>, Option<u64>);
    let mut five: Slot = (None, None, None);
    let mut seven: Slot = (None, None, None);
    for key in ["primary", "secondary"] {
        let Some(w) = v.get(key).filter(|w| !w.is_null()) else {
            continue;
        };
        let (pct, resets, mins) = window(w);
        if pct.is_none() && resets.is_none() {
            continue;
        }
        let is_seven_day = mins.map_or(key == "secondary", |m| m > 720);
        if is_seven_day {
            seven = (pct, resets, mins);
        } else {
            five = (pct, resets, mins);
        }
    }
    if five == (None, None, None) && seven == (None, None, None) {
        return None;
    }
    Some(AgentUpdate::RateLimits {
        five_hour_pct: five.0,
        five_hour_resets_at: five.1,
        // Codex's own `windowDurationMins`: a "5h slot" window can be any
        // length up to 12h, so pass the reported figure rather than assuming.
        five_hour_window_minutes: five.2,
        seven_day_pct: seven.0,
        seven_day_resets_at: seven.1,
        seven_day_window_minutes: seven.2,
        // Codex reports only primary/secondary windows; no monthly overage.
        monthly_pct: None,
        monthly_resets_at: None,
        monthly_window_minutes: None,
    })
}

/// One rolling account window as a provider reported it. Every field is
/// optional on purpose: providers report different subsets, and "not reported"
/// has to stay distinguishable from zero all the way to the client.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct WindowReading {
    pub pct: Option<f64>,
    pub resets_at: Option<i64>,
    pub minutes: Option<u64>,
}

fn sum<T: std::ops::Add<Output = T>>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a + b),
        (a, b) => a.or(b),
    }
}

/// Running tally of model/usage/cost across a managed session, for the status
/// line. How input/output/cached_input/cost fold depends on what the provider's
/// wire figures mean, selected per-adapter via [`UsageAcc::additive`]:
///   - Default (max): the figures are session-CUMULATIVE running totals
///     (Claude, Codex), so the max is the latest total and the displayed
///     numbers never regress mid-turn.
///   - Additive (sum): the figures are PER-MESSAGE / per-step (OpenCode, Pi),
///     so summing them across the session gives the true totals — a max would
///     keep only the single biggest message and under-report.
///
/// Context occupancy (`context_tokens` / `context_window`) is the LATEST reading
/// in BOTH modes — never summed — because compaction legitimately shrinks it and
/// it feeds the context meter's occupancy, not a running total.
#[derive(Default)]
pub struct UsageAcc {
    pub(super) model: Option<String>,
    pub(super) input: Option<u64>,
    pub(super) output: Option<u64>,
    cached_input: Option<u64>,
    pub(super) cost: Option<f64>,
    pub(super) context_tokens: Option<u64>,
    context_window: Option<u64>,
    /// Explicitly distinguishes "the provider has not reported a current
    /// request yet" from a real 0% reading. In particular, legacy Codex flat
    /// usage has a window beside cumulative billing totals but no active
    /// numerator.
    context_usage_state: Option<ContextUsageState>,
    /// Model that owned the last provider-reported context window. Copilot
    /// reports the window at `model.turn_started` and the prompt numerator at
    /// `model.model_call_success`; matching this owner lets that adjacent pair
    /// be correlated without ever falling back to the catalog.
    context_window_model: Option<String>,
    correlate_runtime_window_by_model: bool,
    /// Latest active-occupancy/effective-window pair received together, or from
    /// an explicitly enabled same-model runtime correlation. Unlike the display
    /// window, this is never filled from a model table and is therefore safe to
    /// publish as health evidence.
    context_health: Option<ContextHealth>,
    /// Whether the newest provider update addressed context health at all.
    /// This distinguishes an unrelated cost/rate tick from an explicit newer
    /// partial sample that must clear the previously published health pair.
    context_health_updated: bool,
    five_hour_pct: Option<f64>,
    five_hour_resets_at: Option<i64>,
    five_hour_window_minutes: Option<u64>,
    seven_day_pct: Option<f64>,
    seven_day_resets_at: Option<i64>,
    seven_day_window_minutes: Option<u64>,
    monthly_pct: Option<f64>,
    monthly_resets_at: Option<i64>,
    monthly_window_minutes: Option<u64>,
    rate_limit_warning: Option<String>,
    overage_out_of_credits: Option<bool>,
    pub(super) capabilities: Option<Capabilities>,
    /// Claude's command catalog (see `AgentUpdate::CommandCatalog`): what
    /// describes the composer's commands, and lists them before init.
    pub(super) command_catalog: Vec<crate::session::slash_commands::CatalogEntry>,
    /// The raw catalog `command_catalog` was parsed from, kept so a later
    /// init frame can re-resolve its MCP display names against the names
    /// init actually lists.
    pub(super) command_catalog_raw: Option<serde_json::Value>,
    /// Provider-confirmed reasoning effort (see `AgentUpdate::Effort`).
    pub(super) effort: Option<String>,
    /// Estimate cost from the pricing table when no native cost arrives.
    /// Opt-in per adapter: only sound where the wire's input/output totals are
    /// session-cumulative AND never carry dollars (Codex). Claude's stream
    /// totals are per-request maxes — an estimate there would flash a wrong
    /// figure before the first `result` event's real `total_cost_usd`.
    estimate_costs: bool,
    /// Models with no known price that this session's tokens were counted
    /// under. While one has none, no estimate is made: pricing the whole
    /// session at the current model's rate would put a price on their tokens.
    unpriced_models: std::collections::BTreeSet<String>,
    /// Sum input/output/cached_input/cost across `merge` calls instead of taking
    /// the max. Opt-in per adapter: only for providers whose wire figures are
    /// per-message / per-step (OpenCode, Pi) rather than session-cumulative.
    /// Never affects context occupancy, which stays latest-wins in both modes.
    additive: bool,
    /// What the session used before the process counted here.
    earlier: Used,
}

impl UsageAcc {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pre-fill the model from spawn settings so the status line names it even
    /// before (or without) the provider's own usage events carrying one. A
    /// later event that does carry a model still overrides this.
    pub fn seed_model(&mut self, model: Option<&str>) {
        if self.model.is_none() {
            self.model = model.map(str::to_owned);
        }
    }

    /// The session's totals already include earlier use of `models`: one of
    /// them without a price leaves the whole without an estimate.
    pub fn counted_under(&mut self, models: impl IntoIterator<Item = String>) {
        self.unpriced_models.extend(
            models
                .into_iter()
                .filter(|model| crate::session::pricing::rates_for(model).is_none()),
        );
    }

    /// Count on from what the session used in its `earlier` lives, for an
    /// agent that starts counting anew when it is resumed.
    pub fn count_on_from(&mut self, earlier: Used) {
        self.earlier = earlier;
    }

    /// The cost of all lives, given this one's. One with tokens and no price
    /// leaves the whole without a cost.
    fn whole_cost(&self, cost: Option<f64>) -> Option<f64> {
        let earlier = &self.earlier;
        let unpriced = |input: Option<u64>, output: Option<u64>, cost: Option<f64>| {
            cost.is_none() && (input.is_some() || output.is_some())
        };
        if unpriced(self.input, self.output, cost)
            || unpriced(
                earlier.input_tokens,
                earlier.output_tokens,
                earlier.cost_usd,
            )
        {
            return None;
        }
        sum(earlier.cost_usd, cost)
    }

    /// Turn on pricing-table cost estimation (see the field's caveats).
    pub fn estimate_costs(&mut self) {
        self.estimate_costs = true;
    }

    /// Fold token/cost figures additively instead of by max (see the field's
    /// caveats). Use only for adapters whose wire figures are per-message.
    pub fn additive(&mut self) {
        self.additive = true;
    }

    /// Allow a per-call numerator to pair with the latest provider-reported
    /// window only when both name the same model. Copilot's captured wire splits
    /// those two facts across the start/success events of one model call.
    pub fn correlate_runtime_window_by_model(&mut self) {
        self.correlate_runtime_window_by_model = true;
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn merge(
        &mut self,
        model: Option<String>,
        input: Option<u64>,
        output: Option<u64>,
        cached_input: Option<u64>,
        cost: Option<f64>,
        context_tokens: Option<u64>,
        context_window: Option<u64>,
    ) {
        // Keep the identity carried by THIS observation separate from the
        // accumulator's display model. A seeded/previous model is useful for a
        // label but cannot prove that two split Copilot events belong together.
        let observation_model = model.clone();
        if model.is_some() {
            self.model = model;
        }
        // Per-message adapters (additive) SUM these across the session; cumulative
        // adapters MAX so the latest running total wins and never regresses.
        if let Some(i) = input {
            self.input = Some(match self.input {
                Some(c) if self.additive => c + i,
                Some(c) => c.max(i),
                None => i,
            });
        }
        if let Some(o) = output {
            self.output = Some(match self.output {
                Some(c) if self.additive => c + o,
                Some(c) => c.max(o),
                None => o,
            });
        }
        if let Some(ci) = cached_input {
            self.cached_input = Some(match self.cached_input {
                Some(c) if self.additive => c + ci,
                Some(c) => c.max(ci),
                None => ci,
            });
        }
        if let Some(c) = cost {
            self.cost = Some(match self.cost {
                Some(p) if self.additive => p + c,
                Some(p) => p.max(c),
                None => c,
            });
        }
        if self.estimate_costs && (input.is_some() || output.is_some()) {
            if let Some(model) = self.model.as_deref() {
                if !self.unpriced_models.contains(model)
                    && crate::session::pricing::rates_for(model).is_none()
                {
                    self.unpriced_models.insert(model.to_owned());
                }
            }
        }
        // context_tokens / context_window stay latest-wins in BOTH modes — never
        // summed (see the type doc): they feed occupancy, and compaction shrinks it.
        let model_owners_match = self
            .context_window_model
            .as_deref()
            .zip(observation_model.as_deref())
            .is_some_and(|(window_model, usage_model)| window_model == usage_model);
        let health_window = context_window.or_else(|| {
            (self.correlate_runtime_window_by_model
                && context_tokens.is_some()
                && model_owners_match)
                .then_some(self.context_window)
                .flatten()
        });
        if context_tokens.is_some() || context_window.is_some() {
            self.context_health_updated = true;
            self.context_health = match (context_tokens, health_window) {
                (Some(used), Some(window)) if window > 0 && used <= window => Some(ContextHealth {
                    used_tokens: used,
                    window_tokens: window,
                    used_pct: used as f64 / window as f64 * 100.0,
                    window_source: "runtime".to_string(),
                    observed_at: OffsetDateTime::now_utc(),
                    epoch: 0,
                    // Unstamped: the store stamps the session's provider.
                    provider: crate::session::state::Provider::Unknown(String::new()),
                }),
                // A newer partial/invalid occupancy update makes the prior
                // correlated pair no longer current. Wait for the next full
                // provider pair instead of retaining apparently fresh health.
                _ => None,
            };
        }
        let context_tokens_displayable = !self.correlate_runtime_window_by_model
            || context_window.is_some()
            || model_owners_match;
        if context_tokens.is_some() && context_tokens_displayable {
            self.context_tokens = context_tokens; // latest, not max — compaction shrinks it
            self.context_usage_state = None;
        } else if context_window.is_some()
            || (context_tokens.is_some() && self.correlate_runtime_window_by_model)
        {
            // A window-only tick cannot keep an older request's numerator. The
            // common case is a legacy Codex flat frame: its input counter is
            // cumulative billing, not active occupancy. A split Copilot usage
            // event with no explicit matching model is equally unproven.
            self.context_tokens = None;
            self.context_usage_state = Some(ContextUsageState::WaitingForRuntimeUsage);
        }
        if context_window.is_some() {
            self.context_window = context_window;
            self.context_window_model = observation_model;
        }
    }

    /// Fold in a rate-limit reading — latest wins per field (they only move
    /// forward between readings; a lower % just means the window rolled).
    /// Field-wise, because the wire doesn't always pair them: Claude's
    /// `rate_limit_event` can carry `resetsAt` without `utilization`, and that
    /// reading must still land instead of being dropped.
    /// A window's length folds the same way. A percentage belongs to its own
    /// window: a reading of the next one that names none starts it empty.
    pub(super) fn merge_rate_limits(
        &mut self,
        five: WindowReading,
        seven: WindowReading,
        monthly: WindowReading,
    ) {
        fn take<T: Copy>(dst: &mut Option<T>, src: Option<T>) {
            if src.is_some() {
                *dst = src;
            }
        }
        for (pct, resets_at, read) in [
            (&mut self.five_hour_pct, self.five_hour_resets_at, &five),
            (&mut self.seven_day_pct, self.seven_day_resets_at, &seven),
            (&mut self.monthly_pct, self.monthly_resets_at, &monthly),
        ] {
            if let (Some(had), Some(now)) = (resets_at, read.resets_at) {
                // The same window's reset is worded a few seconds apart.
                if now > had + 60 {
                    *pct = None;
                }
            }
        }
        take(&mut self.five_hour_pct, five.pct);
        take(&mut self.five_hour_resets_at, five.resets_at);
        take(&mut self.five_hour_window_minutes, five.minutes);
        take(&mut self.seven_day_pct, seven.pct);
        take(&mut self.seven_day_resets_at, seven.resets_at);
        take(&mut self.seven_day_window_minutes, seven.minutes);
        take(&mut self.monthly_pct, monthly.pct);
        take(&mut self.monthly_resets_at, monthly.resets_at);
        take(&mut self.monthly_window_minutes, monthly.minutes);
    }

    /// Fold in a rate-limit *status* reading. Both fields are latest-wins,
    /// including clearing a warning back to `None` when a later event reports the
    /// window is comfortable again.
    pub(super) fn merge_rate_limit_status(
        &mut self,
        warning: Option<String>,
        out_of_credits: Option<bool>,
    ) {
        self.rate_limit_warning = warning;
        if out_of_credits.is_some() {
            self.overage_out_of_credits = out_of_credits;
        }
    }

    /// Build the `StatusLine` for `SessionStore::apply_status_line` — the same
    /// shape Claude's own statusLine feeds, so the renderer's bottom bar (model
    /// · context meter · tokens · cost) renders identically for every provider.
    /// The context %, previously Claude-only, is computed from the latest
    /// context occupancy over the provider-reported window (falling back to
    /// [`context_window_for`] by model id).
    fn build_status_line(&self, context_health_updated: bool) -> StatusLine {
        let window = self
            .context_window
            .or_else(|| self.model.as_deref().and_then(context_window_for));
        let pct = match (self.context_tokens, window) {
            (Some(ctx), Some(win)) if win > 0 => {
                Some(((ctx as f64 / win as f64) * 100.0).min(100.0))
            }
            _ => None,
        };
        // No native cost (Codex — OpenAI's wire carries no dollars): estimate
        // from the cumulative token totals and the pricing table. Unknown
        // models stay blank rather than invent a figure.
        let cost = self.cost.or_else(|| {
            let priced = self
                .unpriced_models
                .iter()
                .all(|model| crate::session::pricing::rates_for(model).is_some());
            (self.estimate_costs && priced)
                .then(|| {
                    crate::session::pricing::estimate_cost(
                        self.model.as_deref(),
                        self.input,
                        self.cached_input,
                        self.output,
                    )
                })
                .flatten()
        });
        // Providers that never send an explicit warning (Codex) still get one
        // synthesized from the utilization windows they do report.
        let warning = self.rate_limit_warning.clone().or_else(|| {
            synthesized_rate_limit_warning(&[
                ("5-hour", self.five_hour_pct),
                ("7-day", self.seven_day_pct),
                ("monthly", self.monthly_pct),
            ])
        });
        StatusLine {
            model_display: self.model.clone(),
            context_used_pct: pct,
            context_window_size: window,
            context_usage_state: self.context_usage_state,
            context_health: self.context_health.clone(),
            context_health_updated,
            total_input_tokens: sum(self.earlier.input_tokens, self.input),
            total_output_tokens: sum(self.earlier.output_tokens, self.output),
            cached_input_tokens: sum(self.earlier.cached_input_tokens, self.cached_input),
            cost_usd: self.whole_cost(cost),
            five_hour_pct: self.five_hour_pct,
            five_hour_resets_at: self.five_hour_resets_at,
            five_hour_window_minutes: self.five_hour_window_minutes,
            seven_day_pct: self.seven_day_pct,
            seven_day_resets_at: self.seven_day_resets_at,
            seven_day_window_minutes: self.seven_day_window_minutes,
            monthly_pct: self.monthly_pct,
            monthly_resets_at: self.monthly_resets_at,
            monthly_window_minutes: self.monthly_window_minutes,
            rate_limit_warning: warning,
            overage_out_of_credits: self.overage_out_of_credits,
            capabilities: self.capabilities.clone(),
            effort: self.effort.clone(),
            received_at: Some(OffsetDateTime::now_utc()),
        }
    }

    #[cfg(test)]
    pub(super) fn status_line(&self) -> StatusLine {
        self.build_status_line(false)
    }

    /// Build the next line for SessionStore, consuming the explicit context
    /// update marker so later unrelated ticks retain (rather than repeatedly
    /// clear) whichever health sample the store accepted.
    pub(super) fn take_status_line(&mut self) -> StatusLine {
        let updated = std::mem::take(&mut self.context_health_updated);
        self.build_status_line(updated)
    }
}

/// "You're close to your … usage limit — NN% used" once a window crosses 80%,
/// mirroring the phrasing Claude's own `rate_limit_event` warning uses so the
/// banner reads identically for every provider. Highest window wins. Clears
/// (returns `None`) once every window is back under the threshold.
fn synthesized_rate_limit_warning(windows: &[(&str, Option<f64>)]) -> Option<String> {
    const THRESHOLD: f64 = 80.0;
    windows
        .iter()
        .filter_map(|(label, pct)| pct.map(|p| (*label, p)))
        .filter(|(_, p)| *p >= THRESHOLD)
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(label, p)| format!("You're close to your {label} usage limit — {p:.0}% used"))
}
