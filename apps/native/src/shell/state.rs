//! The App shell slice of the published view: the connection, machine
//! power pauses, the notice line, UI requests and the caller's access tier.
use std::sync::Arc;

use crate::requests::{ShellRequest, Slot};
use crate::shell::ui_requests;

#[derive(Clone, Debug, Default)]
pub struct ShellState {
    pub connected: bool,
    pub power_paused: bool,
    pub power_pause_generation: u64,
    pub can_resume_power_pause: bool,
    pub busy: bool,
    pub notice: String,
    pub ui_requests: Vec<ui_requests::Request>,
    pub ui_request_warning: String,
    /// The bus methods this connection may call, as the hub's hello listed
    /// them (`*` = all, the owner). `None` when the hub did not say (an
    /// in-process backend, older hubs): everything is offered and the hub
    /// still refuses what the caller may not do.
    pub methods: Option<Arc<Vec<String>>>,
    /// Whether child agents (and fleet workers) run with full access.
    pub child_access: Slot<ChildAccess, ShellRequest>,
    /// Whether scheduled jobs' agents run with full access.
    pub job_access: Slot<JobAccess, ShellRequest>,
    /// Whether agents ignore MCP servers configured outside Workspacer.
    pub external_mcp: Slot<ExternalMcp, ShellRequest>,
}

/// The hub's child-agent access setting (`childFullAccess`,
/// `fleetFullAccess`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChildAccess {
    pub child_full_access: bool,
    pub fleet_full_access: bool,
}

/// The hub's scheduled-job access setting (`jobFullAccess`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobAccess {
    pub full_access: bool,
}

/// The hub's external-MCP setting (`ignoreExternalMcp`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExternalMcp {
    pub ignore: bool,
}

crate::typed_slots!(ShellState {
    "child-access" => child_access,
    "job-access" => job_access,
    "external-mcp" => external_mcp,
});

impl ShellState {
    /// Whether this connection's access tier includes `method`: controls it
    /// cannot use are hidden rather than refused after a click.
    pub fn may_call(&self, method: &str) -> bool {
        self.methods.as_ref().is_none_or(|methods| {
            methods
                .iter()
                .any(|m| crate::controller::method_matches(m, method))
        })
    }
}
