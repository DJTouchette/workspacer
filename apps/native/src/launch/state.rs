//! The Launch slice of the published view: the model catalog, installed
//! provider CLIs, and spawns and handoffs in flight or just finished.
use std::collections::BTreeMap;

use crate::kernel::SessionId;
use crate::launch::{Catalog, handoff};
use crate::requests::{LaunchRequest, Slot};

#[derive(Clone, Debug, Default)]
pub struct LaunchState {
    pub catalog: Catalog,
    /// Every catalog this connection has loaded, by
    /// [`crate::launch::catalog_slot`]: the model menu lists them all, not
    /// only the one `catalog` shows.
    pub known: BTreeMap<String, Vec<crate::launch::ModelChoice>>,
    /// Whether each provider's CLI is installed on the hub's host, from
    /// `launch.providers`. A provider missing here is unknown.
    pub installed: BTreeMap<String, bool>,
    /// The Codex access levels the hub starts sessions at, from the same
    /// answer. Empty from an older hub, which knows only Ask and Full access.
    pub codex_access: Vec<String>,
    /// The ACP agents configured on the hub (`acp.agents`), from the same
    /// answer; empty until it arrives or when none are configured.
    pub acp_agents: Vec<crate::launch::AcpAgentChoice>,
    pub creating: bool,
    /// The new session shown ahead of the launch's receipt, under the id
    /// this client proposed: selected, but not yet known to exist. Cleared
    /// by the receipt, which confirms it, renames it or takes it back.
    pub shown: Option<crate::kernel::SessionId>,
    /// The number of the launch `shown` is (its receipt's `number`): the
    /// same when its id is proposed again, another for the next launch.
    pub shown_number: u64,
    /// The session the launch on its way resumes, if it is a resume.
    pub resuming: Option<crate::kernel::SessionId>,
    /// New sessions whose worktree the hub is still setting up. They run in
    /// the background: `creating` and `shown` are free for the next launch,
    /// and [`Self::late`] says how each one ended.
    pub setting_up: BTreeMap<SessionId, SetupStep>,
    /// How the launches of [`Self::setting_up`] ended, newest last.
    pub late: Vec<LateLaunch>,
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
    /// The newest release of each provider CLI installed on this machine.
    pub cli_releases: Slot<CliReleases, LaunchRequest>,
    /// One Update per provider family, so updating Codex never supersedes
    /// a Claude update still running; see [`Self::cli_update`].
    pub update_claude: Slot<CliUpdated, LaunchRequest>,
    pub update_codex: Slot<CliUpdated, LaunchRequest>,
    pub update_antigravity: Slot<CliUpdated, LaunchRequest>,
    pub update_other: Slot<CliUpdated, LaunchRequest>,
    /// A fork of a session; the controller opens it.
    pub fork: Slot<Forked, LaunchRequest>,
    /// A conversation from a terminal continued in a copy; the controller
    /// opens it.
    pub continue_outside: Slot<Forked, LaunchRequest>,
}

crate::typed_slots!(LaunchState {
    "setup" => setup,
    "provider-clis" => provider_clis,
    "cli-releases" => cli_releases,
    "provider-cli-update-claude" => update_claude,
    "provider-cli-update-codex" => update_codex,
    "provider-cli-update-antigravity" => update_antigravity,
    "provider-cli-update-other" => update_other,
    "fork" => fork,
    "continue-outside" => continue_outside,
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
    /// How each provider's CLI is installed on the hub's host. Empty from a
    /// hub that does not say.
    pub install: Vec<(String, Install)>,
}

/// The vendor's own install command for one provider CLI, and its page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub command: String,
    pub url: String,
}

impl Setup {
    /// Whether `provider`'s CLI is installed; `None` when unknown.
    pub fn found(&self, provider: &str) -> Option<bool> {
        self.installed
            .iter()
            .find(|(p, _)| p == provider)
            .map(|(_, found)| *found)
    }

    pub fn install(&self, provider: &str) -> Option<&Install> {
        self.install
            .iter()
            .find(|(p, _)| p == provider)
            .map(|(_, install)| install)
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

/// The newest release of each provider CLI on this machine (see
/// [`crate::launch::provider_cli::releases`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliReleases(pub Vec<CliRelease>);

impl CliReleases {
    pub fn row(&self, provider: &str) -> Option<&CliRelease> {
        self.0.iter().find(|row| row.provider == provider)
    }

    /// The first provider CLI with a newer release, in Settings' order.
    pub fn first_behind(&self) -> Option<&CliRelease> {
        self.0.iter().find(|row| row.behind())
    }
}

/// One provider CLI's installed version beside its channel's newest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliRelease {
    pub provider: String,
    pub installed: Option<String>,
    pub latest: Option<String>,
    /// `latest` or `stable` (Claude Code's `autoUpdatesChannel`).
    pub channel: String,
    /// Why the newest release couldn't be read.
    pub error: Option<String>,
}

impl CliRelease {
    /// A newer release exists than the one installed.
    pub fn behind(&self) -> bool {
        match (&self.installed, &self.latest) {
            (Some(installed), Some(latest)) => {
                crate::launch::provider_cli::newer(installed, latest)
            }
            _ => false,
        }
    }
}

/// A finished provider CLI update: the version before and after.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliUpdated {
    pub before: Option<String>,
    pub after: Option<String>,
}

/// The session a fork made, or a conversation continued in a copy.
#[derive(Clone, Debug, PartialEq)]
pub struct Forked {
    pub session: SessionId,
}

/// The setup command a new session's worktree is running (`launch.progress`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SetupStep {
    pub command: String,
    /// Its place among them, from 1; 0 when the hub did not say.
    pub index: u64,
    pub total: u64,
}

impl SetupStep {
    pub fn label(&self) -> String {
        let mut command: String = self
            .command
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if command.chars().count() > 60 {
            command = command.chars().take(59).chain(['…']).collect();
        }
        let place = if self.total > 1 {
            format!(" ({} of {})", self.index, self.total)
        } else {
            String::new()
        };
        format!("Setting up the worktree{place}: {command}")
    }
}

/// How a launch that was left to run in the background ended. The window
/// that sent it (it holds the number) takes back what the hub did not.
#[derive(Clone, Debug)]
pub struct LateLaunch {
    pub number: u64,
    /// The id it was shown under.
    pub session: SessionId,
    /// Why it did not start; `None` when it did.
    pub error: Option<String>,
    /// The first message, when the hub did not deliver it.
    pub unsent_message: Option<String>,
    /// What the form held, to hold again if it did not start.
    pub cwd: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct SpawnReceipt {
    pub number: u64,
    pub session: Option<SessionId>,
    pub error: Option<String>,
    pub unsent_message: Option<String>,
}
