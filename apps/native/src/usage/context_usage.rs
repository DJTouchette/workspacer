//! Context-window occupancy and the reading the context meter shows.
use serde_json::Value;

/// Context-window occupancy as the runtime reports it: the status line's
/// percentage/window pair, transcript-derived tokens held, and the daemon's
/// resolved window. Each source is replaced whole when a snapshot carries it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextUsage {
    pub status_pct: Option<f64>,
    pub status_window: Option<u64>,
    /// The provider knows its window but not current-request usage.
    pub waiting: bool,
    pub held_tokens: u64,
    pub usage_limit: Option<u64>,
    pub resolved_window: Option<u64>,
}

/// What the context meter shows; `pct` is 0–100.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextReading {
    pub pct: f64,
    pub tokens: Option<u64>,
    pub window: Option<u64>,
}

impl ContextUsage {
    pub(crate) fn merge(&mut self, value: &Value) {
        let field = |object: &Value, names: &[&str]| {
            names
                .iter()
                .find_map(|name| object.get(*name))
                .filter(|v| !v.is_null())
                .cloned()
        };
        if let Some(status) = field(value, &["statusLine", "status_line"]) {
            self.status_pct = field(&status, &["contextUsedPct", "context_used_pct"])
                .and_then(|v| v.as_f64())
                .filter(|pct| pct.is_finite());
            self.status_window = field(&status, &["contextWindowSize", "context_window_size"])
                .and_then(|v| v.as_u64())
                .filter(|w| *w > 0);
            self.waiting = matches!(
                field(&status, &["contextUsageState", "context_usage_state"])
                    .as_ref()
                    .and_then(Value::as_str),
                Some("waitingForRuntimeUsage" | "waiting_for_runtime_usage")
            );
        }
        if let Some(usage) = field(value, &["usage"]) {
            self.held_tokens = field(&usage, &["contextTokens", "context_tokens"])
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            self.usage_limit = field(&usage, &["contextLimit", "context_limit"])
                .and_then(|v| v.as_u64())
                .filter(|w| *w > 0);
        }
        if let Some(window) = field(value, &["resolvedContextWindow", "resolved_context_window"])
            .and_then(|v| v.as_u64())
            .filter(|w| *w > 0)
        {
            self.resolved_window = Some(window);
        }
    }

    /// TWIN: `derive_stats` in apps/tui/src/types.rs and desktop
    /// `deriveSessionStats`. A status percentage and its window are one claim;
    /// when the session demonstrably holds more than that window (past the
    /// shared 2% tolerance) both are rejected for the resolved window.
    pub fn reading(&self) -> Option<ContextReading> {
        if self.waiting {
            return None;
        }
        let owner = self.resolved_window.or(self.usage_limit);
        let from_usage = || {
            let window = owner?;
            (self.held_tokens > 0).then_some(ContextReading {
                pct: self.held_tokens as f64 / window as f64 * 100.,
                tokens: Some(self.held_tokens),
                window: Some(window),
            })
        };
        let disproved = self
            .status_window
            .is_some_and(|window| self.held_tokens > window.saturating_mul(102) / 100);
        if disproved {
            return from_usage();
        }
        match self.status_pct {
            Some(pct) => {
                let window = self.status_window.or(owner);
                Some(ContextReading {
                    pct,
                    tokens: match (self.status_window, self.held_tokens) {
                        (Some(window), _) => Some((pct / 100. * window as f64).round() as u64),
                        (None, held) if held > 0 => Some(held),
                        _ => None,
                    },
                    window,
                })
            }
            None => from_usage(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::sessions::session::Session;
    use serde_json::json;

    #[test]
    fn context_reading_follows_the_runtime_and_rejects_disproved_windows() {
        let mut session = Session::default();
        assert_eq!(session.context.reading(), None);
        session.merge(&json!({"usage":{"contextTokens":50_000,"contextLimit":200_000}}));
        let reading = session.context.reading().unwrap();
        assert_eq!(reading.pct, 25.);
        assert_eq!(reading.tokens, Some(50_000));
        // The status line is authoritative and supplies its own window.
        session.merge(&json!({"statusLine":{"contextUsedPct":42.0,"contextWindowSize":200_000}}));
        let reading = session.context.reading().unwrap();
        assert_eq!(reading.pct, 42.);
        assert_eq!(reading.tokens, Some(84_000));
        // Snapshots without the sources keep the last reading.
        session.merge(&json!({"mode":"responding"}));
        assert_eq!(session.context.reading().unwrap().pct, 42.);
        // Holding more than the claimed window disproves the pair.
        session.merge(&json!({
            "usage":{"contextTokens":400_000,"contextLimit":1_000_000},
            "resolvedContextWindow":1_000_000
        }));
        let reading = session.context.reading().unwrap();
        assert_eq!(reading.pct, 40.);
        assert_eq!(reading.window, Some(1_000_000));
        // Waiting for current-request usage shows nothing rather than a guess.
        session.merge(&json!({"statusLine":{"contextWindowSize":200_000,"contextUsageState":"waitingForRuntimeUsage"}}));
        assert!(session.context.waiting);
        assert_eq!(session.context.reading(), None);
        // claudemon's snake_case spelling reads the same.
        let mut raw = Session::default();
        raw.merge(
            &json!({"status_line":{"context_used_pct":10.0,"context_window_size":1_000_000}}),
        );
        assert_eq!(raw.context.reading().unwrap().tokens, Some(100_000));
    }
}
