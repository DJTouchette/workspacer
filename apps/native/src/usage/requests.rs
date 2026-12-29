//! The Usage context's requests: what the hub recorded of past usage. (The
//! account limits are polled instead; see `usage_controller`.)
use anyhow::Result;
use serde_json::{Value, json};

use crate::kernel::methods;
use crate::requests::Policy;
use crate::wire::backend::Backend;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Cost and tokens of the sessions started in the last `days` days, today
    /// included (`analytics.summary`).
    History { days: u16 },
}

impl Policy for Request {
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::History { .. } => Vec::new(),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::History { .. } => "usage-history",
        }
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            Self::History { .. } => Some(methods::ANALYTICS_SUMMARY),
        }
    }

    /// A refresh keeps the figures on screen; another range blanks them.
    fn keeps(&self, before: &Self, before_failed: bool) -> bool {
        !before_failed && self == before
    }
}

impl Request {
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::History { days } => {
                let since = super::history::first_day(*days, chrono::Utc::now().date_naive());
                let since = format!("{since}T00:00:00.000Z");
                backend
                    .call(methods::ANALYTICS_SUMMARY, json!({"since": since}))
                    .await
            }
        }
    }
}
