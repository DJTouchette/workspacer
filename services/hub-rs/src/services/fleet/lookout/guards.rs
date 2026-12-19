//! The Lookout's rate limits: Peer tells per caller token, the hourly
//! budget of turn summaries and the Lookout's own triage changes.
use std::collections::{BTreeMap, VecDeque};

pub const HOUR_MS: i64 = 60 * 60 * 1000;
/// Tells one caller token may deliver per hour.
pub const TELLS_PER_HOUR: usize = 20;
/// Turn summaries the hub writes per hour.
pub const SUMMARIES_PER_HOUR: usize = 60;
/// Triage changes the Lookout may make per hour (`lookout.triage`).
pub const TRIAGES_PER_HOUR: usize = 60;
/// Caller tokens whose tells are tracked; past it the quietest go first.
const MAX_CALLERS: usize = 1_000;

/// At most `limit` events per hour, sliding.
#[derive(Debug, Default)]
pub struct Window {
    at: VecDeque<i64>,
}

impl Window {
    /// Count one event at `now` unless `limit` were already counted in the
    /// past hour. Returns whether it was counted.
    pub fn admit(&mut self, now: i64, limit: usize) -> bool {
        self.expire(now);
        if self.at.len() >= limit {
            return false;
        }
        self.at.push_back(now);
        true
    }

    /// Whether one more event at `now` would be admitted (nothing counted).
    pub fn has_room(&mut self, now: i64, limit: usize) -> bool {
        self.expire(now);
        self.at.len() < limit
    }

    /// When the next event will be admitted, when none would be at `now`.
    pub fn next_free(&mut self, now: i64, limit: usize) -> Option<i64> {
        self.expire(now);
        (self.at.len() >= limit)
            .then(|| self.at.get(self.at.len() - limit).copied().unwrap_or(now) + HOUR_MS)
    }

    /// Give back the event counted at `at` (it did not happen after all).
    pub fn release(&mut self, at: i64) {
        if let Some(index) = self.at.iter().rposition(|t| *t == at) {
            self.at.remove(index);
        }
    }

    /// Nothing counted in the past hour.
    pub fn is_idle(&mut self, now: i64) -> bool {
        self.expire(now);
        self.at.is_empty()
    }

    fn expire(&mut self, now: i64) {
        while self.at.front().is_some_and(|at| now - at >= HOUR_MS) {
            self.at.pop_front();
        }
    }

    fn newest(&self) -> i64 {
        self.at.back().copied().unwrap_or(0)
    }
}

/// Tells per caller token.
#[derive(Debug, Default)]
pub struct Tells {
    callers: BTreeMap<String, Window>,
}

impl Tells {
    pub fn admit(&mut self, caller: &str, now: i64) -> bool {
        if self.callers.len() >= MAX_CALLERS && !self.callers.contains_key(caller) {
            let quietest = self
                .callers
                .iter()
                .min_by_key(|(_, window)| window.newest())
                .map(|(id, _)| id.clone());
            if let Some(id) = quietest {
                self.callers.remove(&id);
            }
        }
        self.callers
            .entry(caller.to_owned())
            .or_default()
            .admit(now, TELLS_PER_HOUR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_admits_its_limit_per_hour_then_recovers() {
        let mut window = Window::default();
        for i in 0..SUMMARIES_PER_HOUR {
            assert!(window.admit(i as i64, SUMMARIES_PER_HOUR));
        }
        assert!(!window.admit(1_000, SUMMARIES_PER_HOUR));
        assert!(window.admit(HOUR_MS + 1, SUMMARIES_PER_HOUR));
    }

    #[test]
    fn tells_are_limited_per_caller_token() {
        let mut tells = Tells::default();
        for _ in 0..TELLS_PER_HOUR {
            assert!(tells.admit("peer-a", 5));
        }
        assert!(!tells.admit("peer-a", 6));
        assert!(tells.admit("peer-b", 6), "another token has its own budget");
        assert!(tells.admit("peer-a", HOUR_MS + 6));
    }
}
