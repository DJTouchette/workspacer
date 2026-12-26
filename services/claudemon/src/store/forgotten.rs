//! Sessions deleted from History, remembered while a write from before the
//! delete can still arrive.

use std::collections::HashMap;

use time::{Duration, OffsetDateTime};

/// How long a delete is remembered: far longer than any writer runs behind.
const KEPT: Duration = Duration::HOUR;

/// When each session was deleted. In memory only: a queued write does not
/// outlive the process either.
#[derive(Default)]
pub(super) struct Forgotten(HashMap<String, OffsetDateTime>);

impl Forgotten {
    pub(super) fn note(&mut self, id: &str, at: OffsetDateTime) {
        self.0.retain(|_, was| at - *was < KEPT);
        self.0.insert(id.to_owned(), at);
    }

    /// Whether something that was so at `at` is from before the delete.
    pub(super) fn covers(&self, id: &str, at: OffsetDateTime) -> bool {
        self.0.get(id).is_some_and(|deleted| at <= *deleted)
    }
}
