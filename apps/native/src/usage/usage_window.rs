//! A session's own view of its account's usage windows, from its status line.
use crate::kernel::usage::{Window, exhausted};
use serde_json::Value;

/// One account's usage windows from a session's status line: what decides
/// whether the session can go on, and when it can again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageWindows {
    pub five_hour_pct: Option<f64>,
    /// Unix seconds.
    pub five_hour_resets_at: Option<i64>,
    pub seven_day_pct: Option<f64>,
    pub seven_day_resets_at: Option<i64>,
    /// The provider's own "you are close" message, cleared when comfortable.
    pub warning: Option<String>,
}

impl UsageWindows {
    /// The window that stops work at `now` (Unix seconds), with its reset.
    pub fn exhausted(&self, now: i64) -> Option<(&'static str, Option<i64>)> {
        let window = |pct, resets_at| Window { pct, resets_at };
        exhausted(
            window(self.five_hour_pct, self.five_hour_resets_at),
            window(self.seven_day_pct, self.seven_day_resets_at),
            now,
        )
    }

    /// The provider's warning, unless the window it was about has reset since:
    /// nothing reads an idle session's account again to take it back.
    pub fn warning(&self, now: i64) -> Option<&str> {
        const CLOSE: f64 = 80.;
        let close = [
            (self.five_hour_pct, self.five_hour_resets_at),
            (self.seven_day_pct, self.seven_day_resets_at),
        ]
        .into_iter()
        .filter(|(pct, _)| pct.is_some_and(|pct| pct >= CLOSE))
        .map(|(_, resets_at)| resets_at.is_none_or(|at| at > now))
        .collect::<Vec<_>>();
        let over = !close.is_empty() && !close.contains(&true);
        self.warning.as_deref().filter(|_| !over)
    }

    pub(crate) fn merge(&mut self, status: &Value) {
        let field = |names: &[&str]| names.iter().find_map(|name| status.get(*name));
        let pct = |names: &[&str]| {
            field(names)
                .and_then(Value::as_f64)
                .filter(|p| p.is_finite())
        };
        let at = |names: &[&str]| field(names).and_then(Value::as_i64).filter(|t| *t > 0);
        self.five_hour_pct = pct(&["fiveHourPct", "five_hour_pct"]);
        self.five_hour_resets_at = at(&["fiveHourResetsAt", "five_hour_resets_at"]);
        self.seven_day_pct = pct(&["sevenDayPct", "seven_day_pct"]);
        self.seven_day_resets_at = at(&["sevenDayResetsAt", "seven_day_resets_at"]);
        self.warning = field(&["rateLimitWarning", "rate_limit_warning"])
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(|w| crate::conversation::presentation::head(w, 240));
    }
}

#[cfg(test)]
mod tests {
    use crate::sessions::session::Session;
    use serde_json::json;

    /// Going on on another account, the old one's reading must not come back
    /// with a row sent while the session was changing over.
    #[test]
    fn a_session_on_another_account_forgets_the_last_ones_limits() {
        let mut s = Session::default();
        let row = |profile: &str, pct: f64| {
            json!({"settings":{"profileId":profile},
            "statusLine":{"fiveHourPct":pct,"fiveHourResetsAt":1_800_000_000}})
        };
        let now = 1_700_000_000;
        s.merge(&row("home", 100.));
        assert!(s.limits.exhausted(now).is_some());
        s.merge(&row("work", 100.));
        assert_eq!(s.limits.exhausted(now), None, "still the last account's");
        s.merge(&row("work", 12.));
        assert_eq!(s.limits.five_hour_pct, Some(12.));
        s.merge(&row("work", 100.));
        assert!(s.limits.exhausted(now).is_some(), "its own, spent too");
    }

    #[test]
    fn status_line_limits_say_which_window_stops_work() {
        let mut s = Session::default();
        s.merge(&json!({"statusLine":{"fiveHourPct":42.0,"sevenDayPct":10.0}}));
        let now = 1_799_000_000;
        assert_eq!(s.limits.exhausted(now), None);
        s.merge(
            &json!({"statusLine":{"fiveHourPct":99.6,"fiveHourResetsAt":1_800_000_000,
            "sevenDayPct":100.0,"rateLimitWarning":"Approaching your limit"}}),
        );
        let spent = Some(("5-hour", Some(1_800_000_000)));
        assert_eq!(s.limits.exhausted(now), spent);
        // Nothing reads an idle session's account again: the reset does.
        assert_eq!(s.limits.exhausted(1_800_000_000), Some(("weekly", None)));
        assert_eq!(s.limits.warning(now), Some("Approaching your limit"));
        s.merge(
            &json!({"statusLine":{"fiveHourPct":99.6,"fiveHourResetsAt":1_800_000_000,
            "rateLimitWarning":"Approaching your limit"}}),
        );
        assert_eq!(s.limits.warning(now), Some("Approaching your limit"));
        assert_eq!(s.limits.warning(1_800_000_000), None, "that one is over");
        s.merge(&json!({"statusLine":{"five_hour_pct":3.0,"seven_day_pct":99.5}}));
        assert_eq!(s.limits.exhausted(now), Some(("weekly", None)));
        assert_eq!(s.limits.warning, None, "a cleared warning clears");
    }
}
