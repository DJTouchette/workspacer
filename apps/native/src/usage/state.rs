//! The Usage slice of the published view: the latest Account usage report.
use std::sync::Arc;

use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct UsageState {
    /// The last `usage.report` read; kept across failed refreshes.
    pub report: Option<Arc<Value>>,
    /// Why the latest `usage.report` read failed; cleared by the next success.
    pub error: Option<String>,
}
