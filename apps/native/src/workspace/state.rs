//! The Workspace slice of the published view: the project registry and
//! recency updates.
use std::{collections::VecDeque, sync::Arc};

use crate::requests::{Slot, WorkspaceRequest};
use crate::workspace::project_groups::Groups;
use crate::workspace::project_links;
use crate::workspace::projects::Registry;
use crate::workspace::pull_requests::Threads;

#[derive(Clone, Debug, Default)]
pub struct WorkspaceState {
    /// Latest successful snapshot survives replacement/loading of request slots.
    registry: Option<Arc<Registry>>,
    /// `projectGroups.list`.
    pub groups: Slot<Groups, WorkspaceRequest>,
    /// A project save, answered with the refreshed list.
    pub group_save: Slot<Groups, WorkspaceRequest>,
    /// A project removal, answered with the refreshed list.
    pub group_remove: Slot<Groups, WorkspaceRequest>,
    /// Project links and the matrix the Hosts page draws; kept on screen
    /// while a re-read runs.
    pub links: Slot<project_links::Snapshot, WorkspaceRequest>,
    /// A pull request's review threads; its request names the URL.
    pub pr_threads: Slot<Threads, WorkspaceRequest>,
    /// A reply, comment or resolution, answered with the refreshed threads.
    pub pr_action: Slot<Threads, WorkspaceRequest>,
    /// Last 128 completed touches; pending touches are never evicted or coalesced.
    pub touch_receipts: VecDeque<ProjectTouchReceipt>,
}

crate::typed_slots!(WorkspaceState {
    "project-groups" => groups,
    "project-group-save" => group_save,
    "project-group-remove" => group_remove,
    "project-links" => links,
    "pr-threads" => pr_threads,
    "pr-action" => pr_action,
});

impl WorkspaceState {
    /// The newest registry snapshot any read or write returned.
    pub fn registry(&self) -> Option<&Arc<Registry>> {
        self.registry.as_ref()
    }

    /// The newest project list the hub returned, from a read or from a
    /// write (which answers with the refreshed list).
    pub fn project_groups(&self) -> Option<&Groups> {
        [&self.groups, &self.group_save, &self.group_remove]
            .into_iter()
            .filter_map(|slot| Some((slot.number, slot.ready()?)))
            .max_by_key(|(number, _)| *number)
            .map(|(_, groups)| groups)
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
