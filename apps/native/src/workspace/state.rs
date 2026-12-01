//! The Workspace slice of the published view: the project registry and
//! recency updates.
use std::{collections::VecDeque, sync::Arc};

use crate::workspace::projects::Registry;

#[derive(Clone, Debug, Default)]
pub struct WorkspaceState {
    /// Latest successful snapshot survives replacement/loading of request slots.
    registry: Option<Arc<Registry>>,
    /// Last 128 completed touches; pending touches are never evicted or coalesced.
    pub touch_receipts: VecDeque<ProjectTouchReceipt>,
}

crate::typed_slots!(WorkspaceState {});

impl WorkspaceState {
    /// The newest registry snapshot any read or write returned.
    pub fn registry(&self) -> Option<&Arc<Registry>> {
        self.registry.as_ref()
    }

    /// Hold `registry` if it is newer (by revision) than the one held;
    /// returns whether it was.
    pub fn adopt_registry(&mut self, registry: Registry) -> bool {
        if registry.revision <= self.registry.as_ref().map_or(0, |r| r.revision) {
            return false;
        }
        self.registry = Some(Arc::new(registry));
        true
    }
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
