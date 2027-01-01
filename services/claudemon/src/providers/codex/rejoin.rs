//! A headless session's thread that Codex refuses to go on with: a file that it
//! needs is gone, or cannot be read now.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::translate::error_message;

const ASKS_AGAIN: Duration = Duration::from_secs(5);
const ASKS_AT_LEAST: Duration = Duration::from_secs(60);

/// Until Codex goes on with the thread, messages wait and it is asked again:
/// with the next one, and now and then while one waits or its turn runs.
#[derive(Debug)]
pub(super) struct Rejoin {
    /// Its answer is still to come.
    is_asked: bool,
    wait: Duration,
    again_at: Instant,
}

impl Rejoin {
    /// Codex was asked to go on with the thread for the first time.
    pub(super) fn asked(now: Instant) -> Self {
        Self {
            is_asked: true,
            wait: ASKS_AGAIN,
            again_at: now,
        }
    }

    /// Whether `value` says that Codex does not go on with the thread, and why.
    pub(super) fn refused(&mut self, value: &Value, now: Instant) -> Option<String> {
        let err = value.get("error").filter(|_| value["id"] == 2)?;
        self.is_asked = false;
        self.again_at = now + self.wait;
        self.wait = (self.wait * 2).min(ASKS_AT_LEAST);
        Some(error_message(Some(err)).unwrap_or_else(|| err.to_string()))
    }

    /// Whether to ask now: `is_sent` for a new message, `waits` while something
    /// waits for Codex.
    pub(super) fn asks_now(&mut self, is_sent: bool, waits: bool, now: Instant) -> bool {
        if is_sent {
            self.wait = ASKS_AGAIN;
        }
        let asks = !self.is_asked && (is_sent || waits && now >= self.again_at);
        self.is_asked |= asks;
        asks
    }
}

/// What the chat says to a message that waits.
pub(super) fn cannot_go_on(why: &str) -> String {
    format!(
        "Codex cannot go on with this conversation now: {why}\n\nYour messages wait here, and \
         Codex is asked again. To go on without it, hand the chat off to a new session."
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_refused_thread_is_asked_for_with_each_message_and_less_and_less_while_one_waits() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let no = json!({"id": 2, "error": {"code": -32600, "message": "missing source rollout"}});
        let mut rejoin = Rejoin::asked(start);
        // The answer is awaited first.
        assert!(!rejoin.asks_now(true, true, at(1)));
        assert_eq!(rejoin.refused(&json!({"id": 3, "error": {}}), at(1)), None);
        let why = rejoin.refused(&no, at(1));
        assert_eq!(why.as_deref(), Some("missing source rollout"));
        // Nobody waits for it.
        assert!(!rejoin.asks_now(false, false, at(1000)));
        assert!(rejoin.asks_now(true, true, at(1000)));
        let mut asked = Vec::new();
        rejoin.refused(&no, at(1000));
        for second in 1000..1200 {
            if rejoin.asks_now(false, true, at(second)) {
                asked.push(second - 1000);
                rejoin.refused(&no, at(second));
            }
        }
        assert_eq!(asked, [5, 15, 35, 75, 135, 195]);
    }
}
