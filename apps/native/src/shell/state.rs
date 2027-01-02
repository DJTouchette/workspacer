//! The App shell slice of the published view: the connection, machine
//! power pauses, the notice line, UI requests and the caller's access tier.
use std::sync::Arc;

use crate::requests::{ShellRequest, Slot};
use crate::shell::diagnose::Diagnosis;
use crate::shell::hub_settings::HubSettings;
use crate::shell::ui_requests;
use crate::shell::updates::{Downloaded, UpdateCheck};

#[derive(Clone, Debug, Default)]
pub struct ShellState {
    pub connected: bool,
    /// Which connection this is: a new number on every connect, so what
    /// was asked of one hub connection is never awaited on the next.
    pub connection: u64,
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
    /// The hub's background and fleet settings; a write's request names the
    /// changed path.
    pub hub_settings: Slot<HubSettings, ShellRequest>,
    /// What the ACP agent last tested answered; its request names the agent.
    pub acp_test: Slot<crate::shell::acp_agents::Tested, ShellRequest>,
    /// How many changes to the ACP agents were saved. The hub announces each,
    /// and the read that follows may replace the save's own state before a
    /// window sees it.
    pub acp_saves: u64,
    /// How many config changes the hub announced to this connection.
    pub config_changes: u64,
    /// The hub's Claude launch profiles; a write's request names the change.
    pub claude_profiles: Slot<crate::shell::launch_profiles::Profiles, ShellRequest>,
    /// An explanation of an error on screen; its request names the error.
    pub diagnose: Slot<Result<Diagnosis, String>, ShellRequest>,
    /// The address of the board page last asked for.
    pub board_open: Slot<crate::shell::boards::Opened, ShellRequest>,
    /// How boards look; its request names the change.
    pub board_design: Slot<crate::shell::boards::Design, ShellRequest>,
    /// The user's own file last asked for.
    pub board_file: Slot<crate::shell::boards::OwnFile, ShellRequest>,
    /// The theme boards were last given, apart from what Settings shows.
    pub board_theme: Slot<crate::requests::Done, ShellRequest>,
    /// How long the hub keeps chats; a change's request names it.
    pub chat_retention: Slot<crate::shell::chat_retention::Retention, ShellRequest>,
    /// How many chats would go with the periods its request names.
    pub chat_retention_preview: Slot<crate::shell::chat_retention::Preview, ShellRequest>,
    /// Whether a newer release is out.
    pub updates: Slot<UpdateCheck, ShellRequest>,
    /// The downloaded, verified installer.
    pub update_download: Slot<Downloaded, ShellRequest>,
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
    "hub-settings" => hub_settings,
    "acp-test" => acp_test,
    "claude-profiles" => claude_profiles,
    "diagnose" => diagnose,
    "board-open" => board_open,
    "board-design" => board_design,
    "board-file" => board_file,
    "board-theme" => board_theme,
    "chat-retention" => chat_retention,
    "chat-retention-preview" => chat_retention_preview,
    "updates" => updates,
    "update-download" => update_download,
});

impl ShellState {
    /// Whether this connection's access tier includes `method`: controls it
    /// cannot use are hidden rather than refused after a click.
    pub fn may_call(&self, method: &str) -> bool {
        self.methods.as_ref().is_none_or(|methods| {
            methods
                .iter()
                .any(|m| crate::wire::bus::method_matches(m, method))
        })
    }
}
