//! The Usage context's part of the controller loop: polling the account
//! usage report.
use anyhow::Result;
use serde_json::Value;
use tokio::time::Instant;

use crate::controller::*;

impl ControllerLoop {
    /// Read account usage. `refresh` is a person asking for it: the hub
    /// re-reads every account instead of serving its cached report, and the
    /// request goes out even while a routine poll is in flight.
    pub(crate) fn fetch_usage(&mut self, refresh: bool) {
        if !self.view.shell.connected || (self.usage_pending && !refresh) {
            return;
        }
        self.usage_pending = true;
        self.last_usage = Instant::now();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            let report = if refresh {
                backend.usage_refresh().await
            } else {
                backend.usage_report().await
            };
            Completion::Usage(epoch, report)
        }));
    }

    pub(crate) fn usage_read(&mut self, result: Result<Value>) -> bool {
        self.usage_pending = false;
        self.log_first_reply("usage", self.last_usage);
        // Older hubs lack usage.report; a failed refresh keeps the last
        // reading, whose rolled-over windows drop out on their own.
        // The hub caches its report for a minute, so most polls
        // repeat the last one; only a change republishes.
        let (usage, usage_error) = match result {
            Ok(report) => (Some(crate::wire::dto::usage::usage_report(&report)), None),
            Err(error) => (
                self.view.usage.report().cloned(),
                Some(crate::conversation::presentation::head(
                    &error.to_string(),
                    200,
                )),
            ),
        };
        if self.view.usage.settle(usage, usage_error) {
            self.dirty = true;
        }
        true
    }
}
