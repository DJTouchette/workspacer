//! Usage windows: which one stops an account's work, and until when.

/// One rolling usage window as a session's status line reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Window {
    /// Percent used.
    pub pct: Option<f64>,
    /// When it resets (Unix seconds).
    pub resets_at: Option<i64>,
}

impl Window {
    /// Whether it stops work at `now` (Unix seconds). A window whose reset
    /// has passed is empty, whatever was last read of it. 99.5 rather than
    /// 100: the endpoint rounds, and a capped account can report either.
    pub fn spent(&self, now: i64) -> bool {
        self.pct.is_some_and(|pct| pct >= 99.5) && self.resets_at.is_none_or(|at| at > now)
    }
}

/// The spent window that lasts longest, with its reset: work goes on when
/// that one is over. The 5-hour one when neither says it lasts longer.
pub fn exhausted(
    five_hour: Window,
    weekly: Window,
    now: i64,
) -> Option<(&'static str, Option<i64>)> {
    [("weekly", weekly), ("5-hour", five_hour)]
        .into_iter()
        .filter(|(_, window)| window.spent(now))
        .map(|(name, window)| (name, window.resets_at))
        .max_by_key(|(_, resets_at)| *resets_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_stops_until_the_last_spent_window_resets() {
        let window = |pct: f64, at: Option<i64>| Window {
            pct: Some(pct),
            resets_at: at,
        };
        let open = Window::default();
        let of = |five, weekly| exhausted(five, weekly, 1_000);
        assert_eq!(of(open, open), None);
        assert_eq!(of(window(99.4, Some(2_000)), open), None);
        let spent = window(99.6, Some(2_000));
        assert_eq!(of(spent, open), Some(("5-hour", Some(2_000))));
        assert_eq!(
            of(spent, window(100., Some(9_000))),
            Some(("weekly", Some(9_000)))
        );
        assert_eq!(of(spent, window(100., None)), Some(("5-hour", Some(2_000))));
        assert_eq!(
            of(window(100., None), window(100., None)),
            Some(("5-hour", None))
        );
        // Its reset has passed: empty, though nothing read it since.
        assert_eq!(of(window(100., Some(1_000)), open), None);
        assert_eq!(
            of(window(100., Some(900)), window(100., Some(9_000))),
            Some(("weekly", Some(9_000)))
        );
    }
}
