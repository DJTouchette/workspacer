//! What the hub recorded of past sessions' usage: cost and tokens by day,
//! project, model and provider (`analytics.summary`).
//!
//! Costs are list-price estimates, never a bill. Tokens of a model whose price
//! is not known cost nothing here and are counted apart, so a total that
//! leaves them out can say so.
use chrono::{Days, NaiveDate};

use crate::requests::{Slot, UsageRequest};

/// The ranges offered, in days.
pub const RANGES: [u16; 3] = [7, 30, 90];

pub type HistorySlot = Slot<History, UsageRequest>;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spend {
    pub sessions: u64,
    pub cost_usd: f64,
    /// Every token, those without a price included.
    pub tokens: u64,
    /// Tokens `cost_usd` leaves out.
    pub unpriced_tokens: u64,
}

impl Spend {
    /// "≈$4.12", "≈$4.12 + unpriced", or "Unpriced" when no part of it has a
    /// known price.
    pub fn cost_label(&self) -> String {
        match (self.cost_usd > 0., self.unpriced_tokens > 0) {
            (false, true) => "Unpriced".into(),
            (true, true) => format!("{} + unpriced", dollars(self.cost_usd)),
            _ => dollars(self.cost_usd),
        }
    }
}

/// "≈$4.12"; a cost under a cent says so rather than rounding to nothing.
pub fn dollars(usd: f64) -> String {
    match usd {
        usd if usd <= 0. => "$0.00".into(),
        usd if usd < 0.01 => "<$0.01".into(),
        usd => format!("≈${usd:.2}"),
    }
}

/// One day, project, model or provider.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slice {
    pub key: String,
    pub spend: Spend,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    pub total: Spend,
    /// Sessions that recorded no usage at all, counted in `total.sessions`.
    pub unrecorded: u64,
    /// By the UTC day a session started (`2026-12-29`), oldest first; days
    /// without a session are left out.
    pub days: Vec<Slice>,
    /// Costliest first, cut to the hub's own limit, as `models` are.
    pub projects: Vec<Slice>,
    pub models: Vec<Slice>,
    pub providers: Vec<Slice>,
}

/// The first of `days` days that end with `today`.
pub fn first_day(days: u16, today: NaiveDate) -> NaiveDate {
    let back = Days::new(u64::from(days.saturating_sub(1)));
    today.checked_sub_days(back).unwrap_or(today)
}

impl History {
    /// Every day of the `days` ending with `today`, empty ones included.
    pub fn daily(&self, days: u16, today: NaiveDate) -> Vec<(NaiveDate, Spend)> {
        first_day(days, today)
            .iter_days()
            .take(usize::from(days))
            .map(|day| {
                let key = day.to_string();
                let spend = self.days.iter().find(|slice| slice.key == key);
                (day, spend.map(|slice| slice.spend).unwrap_or_default())
            })
            .collect()
    }

    /// The first `most` of `slices`, and what the total has beyond them, so
    /// the rows shown always add up to it. The remainder has no session count:
    /// one session can use several models.
    pub fn top(&self, slices: &[Slice], most: usize) -> (Vec<Slice>, Option<Spend>) {
        let shown: Vec<Slice> = slices.iter().take(most).cloned().collect();
        let sum = |of: fn(&Spend) -> u64| shown.iter().map(|s| of(&s.spend)).sum::<u64>();
        let cost: f64 = shown.iter().map(|s| s.spend.cost_usd).sum();
        let rest = Spend {
            sessions: 0,
            cost_usd: (self.total.cost_usd - cost).max(0.),
            tokens: self.total.tokens.saturating_sub(sum(|s| s.tokens)),
            unpriced_tokens: self
                .total
                .unpriced_tokens
                .saturating_sub(sum(|s| s.unpriced_tokens)),
        };
        // Less than a cent is rounding, not something left out.
        let any = rest.cost_usd >= 0.01 || rest.tokens > 0 || rest.unpriced_tokens > 0;
        (shown, any.then_some(rest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requests::Reply;
    use serde_json::json;

    fn history() -> History {
        History::parse(&json!({
            "totals":{"sessions":3,"costUSD":5.5,"inputTokens":900,"outputTokens":100,"unpricedTokens":400,"unrecordedSessions":1},
            "byDay":[{"key":"2026-12-28","sessions":3,"costUSD":5.5,"tokens":1000,"unpricedTokens":400}],
            "byProject":[{"key":"/work/a","sessions":2,"costUSD":5.0,"tokens":500,"unpricedTokens":0},
                {"key":"/work/b","sessions":1,"costUSD":0.5,"tokens":500,"unpricedTokens":400}],
            "byModel":[{"key":"gpt-5.6","sessions":1,"costUSD":0,"tokens":400,"unpricedTokens":400}],
            "byProvider":[]
        }))
        .unwrap()
    }

    #[test]
    fn a_range_covers_whole_days_and_keeps_the_empty_ones() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();
        assert_eq!(first_day(7, today).to_string(), "2026-12-23");
        let daily = history().daily(7, today);
        assert_eq!(daily.len(), 7);
        assert_eq!(daily[5].1.cost_usd, 5.5);
        assert_eq!(daily[6], (today, Spend::default()));
    }

    #[test]
    fn what_the_rows_leave_out_is_said() {
        let history = history();
        assert_eq!(history.unrecorded, 1);
        let (rows, rest) = history.top(&history.projects, 1);
        assert_eq!(rows.len(), 1);
        let rest = rest.unwrap();
        assert_eq!(
            (rest.cost_usd, rest.tokens, rest.unpriced_tokens),
            (0.5, 500, 400)
        );
        assert_eq!(history.top(&history.projects, 9).1, None);
    }

    #[test]
    fn a_cost_never_hides_tokens_without_a_price() {
        let spend = |cost_usd, unpriced_tokens| Spend {
            cost_usd,
            tokens: 10,
            unpriced_tokens,
            sessions: 1,
        };
        assert_eq!(spend(4.123, 0).cost_label(), "≈$4.12");
        assert_eq!(spend(4.123, 5).cost_label(), "≈$4.12 + unpriced");
        assert_eq!(spend(0., 10).cost_label(), "Unpriced");
        assert_eq!(spend(0.001, 0).cost_label(), "<$0.01");
        assert_eq!(spend(0., 0).cost_label(), "$0.00");
    }

    /// An older hub counts no unpriced tokens; what cost nothing still is.
    #[test]
    fn an_older_hubs_free_tokens_read_as_unpriced() {
        let history = History::parse(&json!({
            "totals":{"sessions":2,"costUSD":1.0,"inputTokens":30,"outputTokens":0},
            "byDay":[],"byProject":[],"byProvider":[],
            "byModel":[{"key":"gpt-5","sessions":1,"costUSD":1.0,"tokens":10},
                {"key":"gpt-5.6","sessions":1,"costUSD":0.0,"tokens":20}]
        }))
        .unwrap();
        assert_eq!(history.models[1].spend.unpriced_tokens, 20);
        assert_eq!(history.total.unpriced_tokens, 20);
        assert_eq!(History::parse(&json!({"error":"x"})), None);
    }
}
