//! The Workspace slice of the published view: the project registry and
//! recency updates.
use std::{collections::VecDeque, sync::Arc};

use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct WorkspaceState {
    /// Latest successful snapshot survives replacement/loading of request slots.
    pub registry: Option<Arc<Value>>,
    /// Last 128 completed touches; pending touches are never evicted or coalesced.
    pub touch_receipts: VecDeque<ProjectTouchReceipt>,
}

/// Recent completed recency updates, including failures, attributed to the
/// accepted launch's project and timestamp (not a later request in the slot).
#[derive(Clone, Debug)]
pub struct ProjectTouchReceipt {
    pub number: u64,
    pub path: String,
    pub at: i64,
    pub error: Option<String>,
}
