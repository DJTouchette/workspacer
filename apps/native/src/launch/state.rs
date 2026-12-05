//! The Launch slice of the published view: the model catalog, installed
//! provider CLIs, and spawns and handoffs in flight or just finished.
use std::collections::BTreeMap;

use crate::kernel::SessionId;
use crate::launch::{Catalog, handoff};
use crate::requests::{LaunchRequest, Slot};

#[derive(Clone, Debug, Default)]
pub struct LaunchState {
    pub catalog: Catalog,
    /// Whether each provider's CLI is installed on the hub's host, from
    /// `launch.providers`. A provider missing here is unknown.
    pub installed: BTreeMap<String, bool>,
    /// The ACP agents configured on the hub (`acp.agents`), from the same
    /// answer; empty until it arrives or when none are configured.
    pub acp_agents: Vec<crate::launch::AcpAgentChoice>,
    pub creating: bool,
    pub spawn_receipt: Option<SpawnReceipt>,
    /// The handoff in flight (at most one per connection).
    pub handoff: Option<handoff::Progress>,
    /// The latest finished handoff, including refusals and failures.
    pub handoff_receipt: Option<handoff::HandoffReceipt>,
    /// A provider's install and readiness check (`Setup`); its request
    /// names the provider.
    pub setup: Slot<Setup, LaunchRequest>,
    /// Each provider CLI's binary, version and update plan.
    pub provider_clis: Slot<CliReport, LaunchRequest>,
    /// One Update per provider family, so updating Codex never supersedes
    /// a Claude update still running; see [`Self::cli_update`].
    pub update_claude: Slot<CliUpdated, LaunchRequest>,
    pub update_codex: Slot<CliUpdated, LaunchRequest>,
    pub update_antigravity: Slot<CliUpdated, LaunchRequest>,
    pub update_other: Slot<CliUpdated, LaunchRequest>,
    /// A fork of a session; the controller opens it.
    pub fork: Slot<Forked, LaunchRequest>,
    /// The hub's global routing mode (Usage modal).
    pub routing_mode: Slot<RoutingMode, LaunchRequest>,
    /// What "Auto (routing)" would launch, for New Agent.
    pub routing_preview: Slot<RoutePreview, LaunchRequest>,
}

crate::typed_slots!(LaunchState {
    "routing-mode" => routing_mode,
    "routing-preview" => routing_preview,
    "setup" => setup,
    "provider-clis" => provider_clis,
    "provider-cli-update-claude" => update_claude,
    "provider-cli-update-codex" => update_codex,
    "provider-cli-update-antigravity" => update_antigravity,
    "provider-cli-update-other" => update_other,
    "fork" => fork,
});

impl LaunchState {
    /// `provider`'s Update slot (see
    /// [`crate::launch::requests::provider_cli_update_key`]).
    pub fn cli_update(&self, provider: &str) -> &Slot<CliUpdated, LaunchRequest> {
        match crate::launch::requests::provider_cli_update_key(provider) {
            "provider-cli-update-claude" => &self.update_claude,
            "provider-cli-update-codex" => &self.update_codex,
            "provider-cli-update-antigravity" => &self.update_antigravity,
            _ => &self.update_other,
        }
    }
}

/// A provider's setup check: whether each provider CLI is installed, and
/// the checked provider's readiness.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Setup {
    /// `launch.providers`: (provider, found).
    pub installed: Vec<(String, bool)>,
    /// `launch.providerReadiness`'s state (`responding`, `unauthenticated`,
    /// ...); `None` when it was not answered.
    pub readiness: Option<String>,
    /// Why the readiness check failed.
    pub readiness_error: Option<String>,
}

impl Setup {
    /// Whether `provider`'s CLI is installed; `None` when unknown.
    pub fn found(&self, provider: &str) -> Option<bool> {
        self.installed
            .iter()
            .find(|(p, _)| p == provider)
            .map(|(_, found)| *found)
    }
}

/// Every provider CLI row Settings → Providers shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliReport(pub Vec<CliRow>);

impl CliReport {
    pub fn row(&self, provider: &str) -> Option<&CliRow> {
        self.0.iter().find(|row| row.provider == provider)
    }
}

/// One provider CLI: the hub's saved override, what it resolves to, and on
/// this machine its version and how it updates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliRow {
    pub provider: String,
    /// The saved `agents.binaries.<provider>` override ("" = auto-detect).
    pub custom_bin: String,
    /// The hub runs on this machine.
    pub local: bool,
    pub auto_path: Option<String>,
    pub resolved_path: Option<String>,
    /// `override`, `environment`, `detected`, ...
    pub source: Option<String>,
    pub env_var: Option<String>,
    pub error: Option<String>,
    pub version: Option<String>,
    pub version_error: Option<String>,
    pub update: UpdatePlan,
}

/// How a provider CLI updates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdatePlan {
    /// Settings can run it.
    pub runnable: bool,
    /// The command (or the instruction) to show.
    pub display: String,
    /// `display` is a command to copy, not prose.
    pub command: bool,
    /// How the CLI was installed.
    pub method: String,
}

/// A finished provider CLI update: the version before and after.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliUpdated {
    pub before: Option<String>,
    pub after: Option<String>,
}

/// The hub's global routing mode and whether this connection may change it
/// (`routing.preferences.get`'s `configurable`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoutingMode {
    /// One of [`crate::launch::ROUTING_MODES`].
    pub mode: String,
    pub configurable: bool,
}

/// A `routing.preview` answer: the route "Auto (routing)" would take.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoutePreview {
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub capability: String,
    pub mode: String,
    pub eligible: bool,
    pub reasons: Vec<String>,
}

/// The session a fork made.
#[derive(Clone, Debug, PartialEq)]
pub struct Forked {
    pub session: SessionId,
}

#[derive(Clone, Debug)]
pub struct SpawnReceipt {
    pub number: u64,
    pub session: Option<SessionId>,
    pub error: Option<String>,
    pub unsent_message: Option<String>,
}
