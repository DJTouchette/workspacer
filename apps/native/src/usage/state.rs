//! The Usage slice of the published view: the latest Account usage report, and
//! the history a view asked for.
use std::sync::Arc;

use crate::usage::accounts::{Account, UsageReport};
use crate::usage::history::HistorySlot;

#[derive(Clone, Debug, Default)]
pub struct UsageState {
    /// The last `usage.report` read; kept across failed refreshes.
    report: Option<Arc<UsageReport>>,
    /// Why the latest `usage.report` read failed; cleared by the next success.
    pub error: Option<String>,
    /// `analytics.summary` over a range of days.
    pub history: HistorySlot,
}

crate::typed_slots!(UsageState {
    "usage-history" => history,
});

impl UsageState {
    /// The last report read, if any.
    pub fn report(&self) -> Option<&UsageReport> {
        self.report.as_deref()
    }

    /// Each listed account's readings at `now` (epoch seconds); empty before
    /// the first report.
    pub fn accounts(&self, now: i64) -> Vec<Account> {
        self.report().map(|r| r.accounts(now)).unwrap_or_default()
    }

    /// When the hub evaluated the last report (epoch seconds).
    pub fn evaluated_at(&self) -> Option<i64> {
        self.report()?.evaluated_at
    }

    /// Hold what another connection to the same hub read; returns whether it
    /// is newer than, or fails otherwise than, what is held.
    pub fn copy(&mut self, other: &Self) -> bool {
        let older = other.evaluated_at() < self.evaluated_at();
        if older || (other.report == self.report && other.error == self.error) {
            return false;
        }
        *self = other.clone();
        true
    }

    /// Hold `report` (or none) and `error`; returns whether either changed.
    pub fn settle(&mut self, report: Option<UsageReport>, error: Option<String>) -> bool {
        if report.as_ref() == self.report() && error == self.error {
            return false;
        }
        self.report = report.map(Arc::new);
        self.error = error;
        true
    }
}
