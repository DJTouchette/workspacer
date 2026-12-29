//! What the open session has cost so far, as an estimate at list prices.
use serde_json::Value;

use super::history::dollars;

/// A session's running cost. Each source is replaced whole when a snapshot
/// carries it: the engine's fold of the transcript, and the provider's own
/// total on the status line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionCost {
    folded: Option<f64>,
    reported: Option<f64>,
    /// Tokens the fold found on models without a known price.
    unpriced: Option<u64>,
    /// Every token the status line counted.
    counted: u64,
}

impl SessionCost {
    pub fn merge(&mut self, row: &Value) {
        let cost = |v: &Value| v.as_f64().filter(|n| n.is_finite() && *n >= 0.);
        if let Some(usage) = row.get("usage").filter(|v| v.is_object()) {
            self.folded = cost(&usage["pricedCostUSD"]).or_else(|| cost(&usage["costUSD"]));
            self.unpriced = usage["unpricedTokens"].as_u64().filter(|n| *n > 0);
        }
        let line = row.get("statusLine").or_else(|| row.get("status_line"));
        if let Some(line) = line.filter(|v| v.is_object()) {
            let either = |a: &str, b: &str| line.get(a).or_else(|| line.get(b)).cloned();
            let count = |a, b| either(a, b).and_then(|v| v.as_u64()).unwrap_or(0);
            self.reported = either("costUSD", "cost_usd").as_ref().and_then(cost);
            self.counted = count("totalInputTokens", "total_input_tokens")
                .saturating_add(count("totalOutputTokens", "total_output_tokens"));
        }
    }

    /// The dollars known, and the tokens they leave out. Claude's own total
    /// restarts when its process does, so the larger figure stands, unless it
    /// may hold a price for what has none. Another provider's session has no
    /// fold: tokens without a cost have no price.
    fn parts(&self, claude: bool) -> (f64, u64) {
        let unpriced = self.unpriced.unwrap_or(0);
        let usd = match (self.folded, self.reported) {
            (Some(folded), _) if unpriced > 0 => folded,
            (folded, reported) => folded.unwrap_or(0.).max(reported.unwrap_or(0.)),
        };
        match claude || usd > 0. {
            true => (usd, unpriced),
            false => (usd, unpriced.max(self.counted)),
        }
    }

    /// For beside the title: "≈$4.12", "≈$4.12+" when tokens without a price
    /// come on top, "unpriced" when none has one. `None` before any usage.
    pub fn short(&self, claude: bool) -> Option<String> {
        match self.parts(claude) {
            (usd, 0) if usd > 0. => Some(dollars(usd)),
            (_, 0) => None,
            (usd, _) if usd > 0. => Some(format!("{}+", dollars(usd))),
            _ => Some("unpriced".into()),
        }
    }

    /// The same in a sentence; `count` words a number of tokens.
    pub fn sentence(&self, claude: bool, count: impl Fn(u64) -> String) -> Option<String> {
        let (usd, unpriced) = self.parts(claude);
        let known = (usd > 0.).then(|| {
            format!(
                "This session: {} at list prices, an estimate rather than a bill",
                dollars(usd)
            )
        });
        let unknown = (unpriced > 0).then(|| {
            format!(
                "{} tokens have no cost estimate: it used a model without a known price",
                count(unpriced)
            )
        });
        match (known, unknown) {
            (Some(known), Some(unknown)) => Some(format!("{known}\n{unknown}")),
            (known, unknown) => known.or(unknown),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(rows: &[Value], claude: bool) -> Option<String> {
        let mut cost = SessionCost::default();
        for row in rows {
            cost.merge(row);
        }
        cost.short(claude)
    }

    #[test]
    fn a_session_cost_is_the_larger_known_figure() {
        assert_eq!(read(&[], true), None);
        assert_eq!(read(&[json!({"usage":{"costUSD":0.0}})], true), None);
        let folded = json!({"usage":{"costUSD":4.123}});
        assert_eq!(read(std::slice::from_ref(&folded), true).unwrap(), "≈$4.12");
        // Claude's process restarted, and a sparse status row arrives.
        let restarted = json!({"statusLine":{"costUSD":0.02}});
        assert_eq!(read(&[folded, restarted], true).unwrap(), "≈$4.12");
    }

    #[test]
    fn a_guessed_price_is_never_shown() {
        let mixed =
            json!({"usage":{"costUSD":22.0,"pricedCostUSD":4.0,"unpricedTokens":1_000_000}});
        assert_eq!(read(std::slice::from_ref(&mixed), true).unwrap(), "≈$4.00+");
        // The CLI's own total may be a guess too.
        let own = json!({"statusLine":{"costUSD":9.0}});
        assert_eq!(read(&[mixed.clone(), own], true).unwrap(), "≈$4.00+");
        let only = json!({"usage":{"costUSD":18.0,"pricedCostUSD":0.0,"unpricedTokens":5}});
        assert_eq!(read(&[only], true).unwrap(), "unpriced");
        let mut cost = SessionCost::default();
        cost.merge(&mixed);
        let text = cost.sentence(true, |n| n.to_string()).unwrap();
        assert!(text.contains("estimate") && text.contains("1000000 tokens"));
    }

    #[test]
    fn codex_tokens_without_a_cost_are_unpriced() {
        let row = |cost: Value| {
            json!({"usage":{"costUSD":0.0},"statusLine":{"costUSD":cost,
                "totalInputTokens":100,"totalOutputTokens":5}})
        };
        assert_eq!(read(&[row(Value::Null)], false).unwrap(), "unpriced");
        assert_eq!(read(&[row(json!(0.5))], false).unwrap(), "≈$0.50");
        // Claude's are not judged until the transcript has been read.
        assert_eq!(read(&[row(Value::Null)], true), None);
    }
}
