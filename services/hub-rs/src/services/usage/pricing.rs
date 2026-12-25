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
    pub fn turn_cost(&self, model: Option<&str>, usage: &Value) -> f64 {
        Self::turn_cost_with(&self.overrides(), model, usage)
    }
    pub fn turn_cost_with(overrides: &Value, model: Option<&str>, usage: &Value) -> f64 {
        let n = |v: &Value| {
            v.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.)
                .unwrap_or(0.)
        };
        // The whole prompt, cache included: what a length-tiered price reads.
        let prompt = n(&usage["input_tokens"])
            + n(&usage["cache_creation_input_tokens"])
            + n(&usage["cache_read_input_tokens"]);
        let mut rates = (3., 15., None);
        let mut longest = None;
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            if let Some((r, matched)) = pricing::builtin_match(model, prompt as u64) {
                rates = (r.input, r.output, r.cached_input);
                longest = Some(matched);
            }
            if let Some(overrides) = overrides.as_object() {
                for (prefix, r) in overrides {
                    if model.starts_with(prefix)
                        && longest.is_none_or(|n| prefix.len() >= n)
                        && let (Some(i), Some(o)) = (r["input"].as_f64(), r["output"].as_f64())
                    {
                        rates = (i, o, r["cached_input"].as_f64());
                        longest = Some(prefix.len());
                    }
                }
            }
        }
        let write = n(&usage["cache_creation_input_tokens"]);
        let five = &usage["cache_creation"]["ephemeral_5m_input_tokens"];
        let hour = &usage["cache_creation"]["ephemeral_1h_input_tokens"];
        let write_cost = if five.is_null() && hour.is_null() {
            write * 2.
        } else {
            n(five) * 1.25 + n(hour) * 2. + (write - n(five) - n(hour)).max(0.) * 2.
        };
        (n(&usage["input_tokens"]) * rates.0
            + write_cost * rates.0
            + n(&usage["cache_read_input_tokens"]) * rates.2.unwrap_or(rates.0 * 0.1)
            + n(&usage["output_tokens"]) * rates.1)
            / 1_000_000.
    }
}
