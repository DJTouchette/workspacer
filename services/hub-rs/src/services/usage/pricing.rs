//! Software cost estimates; never provider billing or live prices. A user's
//! existing `model-rates.json` overrides still apply to the built-in rates.
use claudemon::session::pricing;
use serde_json::{Value, json};
use std::path::PathBuf;
pub struct Pricing {
    pub path: PathBuf,
}
impl Pricing {
    pub fn new(home: PathBuf) -> Self {
        Self {
            path: home.join(".workspacer/model-rates.json"),
        }
    }
    pub fn overrides(&self) -> Value {
        // Compatibility: malformed/unreadable edits leave builtin estimates active.
        std::fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(|v| v.is_object() || v.is_array())
            .unwrap_or(json!({}))
    }
    pub fn turn_cost(&self, model: Option<&str>, usage: &Value) -> Option<f64> {
        Self::turn_cost_with(&self.overrides(), model, usage)
    }
    /// [`Self::turn_cost`], with a model of no known price taken at Sonnet's
    /// usual rates: for a live readout with nowhere to say "unpriced".
    pub fn turn_estimate(&self, model: Option<&str>, usage: &Value) -> f64 {
        self.turn_cost(model, usage)
            .or_else(|| Self::turn_cost_with(&json!({}), Some("claude-sonnet-4"), usage))
            .unwrap_or(0.)
    }
    /// What a turn cost, or `None` for a model with no known price: history
    /// counts those tokens as unpriced rather than guess a rate.
    pub fn turn_cost_with(overrides: &Value, model: Option<&str>, usage: &Value) -> Option<f64> {
        let n = |v: &Value| {
            v.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.)
                .unwrap_or(0.)
        };
        // The whole prompt, cache included: what a length-tiered price reads.
        let prompt = n(&usage["input_tokens"])
            + n(&usage["cache_creation_input_tokens"])
            + n(&usage["cache_read_input_tokens"]);
        let rates = Self::rates(overrides, model?, prompt as u64)?;
        let write = n(&usage["cache_creation_input_tokens"]);
        let five = &usage["cache_creation"]["ephemeral_5m_input_tokens"];
        let hour = &usage["cache_creation"]["ephemeral_1h_input_tokens"];
        let write_cost = if five.is_null() && hour.is_null() {
            write * 2.
        } else {
            n(five) * 1.25 + n(hour) * 2. + (write - n(five) - n(hour)).max(0.) * 2.
        };
        Some(
            (n(&usage["input_tokens"]) * rates.0
                + write_cost * rates.0
                + n(&usage["cache_read_input_tokens"]) * rates.2.unwrap_or(rates.0 * 0.1)
                + n(&usage["output_tokens"]) * rates.1)
                / 1_000_000.,
        )
    }
    /// `model`'s input, output and cached-input rates for a prompt this long,
    /// from the built-in table and the user's `overrides`.
    fn rates(overrides: &Value, model: &str, prompt: u64) -> Option<(f64, f64, Option<f64>)> {
        if model.is_empty() {
            return None;
        }
        let builtin = pricing::builtin_match(model, prompt);
        let mut rates = builtin.map(|(r, _)| (r.input, r.output, r.cached_input));
        let mut longest = builtin.map(|(_, matched)| matched);
        for (prefix, r) in overrides.as_object().into_iter().flatten() {
            if model.starts_with(prefix)
                && longest.is_none_or(|n| prefix.len() >= n)
                && let (Some(i), Some(o)) = (r["input"].as_f64(), r["output"].as_f64())
            {
                rates = Some((i, o, r["cached_input"].as_f64()));
                longest = Some(prefix.len());
            }
        }
        rates
    }
    /// Whether this build or the user knows a price for `model`.
    pub fn prices(overrides: &Value, model: &str) -> bool {
        Self::rates(overrides, model, 0).is_some()
    }
}
