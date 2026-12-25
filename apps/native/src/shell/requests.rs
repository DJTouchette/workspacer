//! The App shell's requests: the hub's shared settings, Diagnose and
//! updates.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::kernel::methods;
use crate::requests::Policy;
use crate::wire::backend::Backend;
use crate::wire::dto::shell::AgentsConfig;

#[derive(Clone, Debug)]
pub enum Request {
    /// The hub's shared `agents.childFullAccess`: read (`None`) or set and
    /// verified on readback. Children are launched by the hub, so this is
    /// hub configuration, not a device preference.
    ChildAccess { set: Option<bool> },
    /// The hub's shared `agents.jobFullAccess`: read (`None`) or set and
    /// verified on readback. The hub's job runner launches those agents.
    JobAccess { set: Option<bool> },
    /// The hub's shared `agents.ignoreExternalMcp`: read (`None`) or set and
    /// verified on readback. New Claude sessions skip `.mcp.json`, project
    /// and user MCP servers while it is on.
    ExternalMcp { set: Option<bool> },
    /// The hub's shared background and fleet settings that had no control:
    /// keep-warm, worktree artifact cleanup, Fleet workers' access, the
    /// manager's provider and the startup checks. Read (`None`) or change one
    /// path and verify it on readback (see [`crate::shell::hub_settings`]).
    HubSettings {
        set: Option<crate::shell::hub_settings::HubChange>,
    },
    /// The hub's Claude launch profiles (`profiles.*`): read (`None`) or make
    /// one change, then read the list back (see
    /// [`crate::shell::launch_profiles`]).
    ClaudeProfiles {
        change: Option<crate::shell::launch_profiles::ProfileChange>,
    },
    /// Ask the hub's diagnose harness to explain an error on screen
    /// (`app.diagnose`, see `crate::shell::diagnose`).
    Diagnose(crate::shell::diagnose::Subject),
    /// Where the hub serves an artifact page, once it has the theme on screen.
    OpenArtifact {
        page: crate::shell::artifacts::Page,
        theme: crate::shell::artifacts::Theme,
    },
    /// How artifacts look: read, or make one change.
    ArtifactDesign(crate::shell::artifacts::Change),
    /// Whether a newer release is out (`crate::shell::updates::check`).
    Updates,
    /// Download and verify the installer from an `Updates` result's `asset`.
    DownloadUpdate { asset: Value },
}

impl Policy for Request {
    /// Hub settings, diagnosis and updates: none names a session.
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::ChildAccess { .. }
            | Self::JobAccess { .. }
            | Self::ExternalMcp { .. }
            | Self::HubSettings { .. }
            | Self::ClaudeProfiles { .. }
            | Self::Diagnose(_)
            | Self::OpenArtifact { .. }
            | Self::ArtifactDesign(_)
            | Self::Updates
            | Self::DownloadUpdate { .. } => Vec::new(),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::ChildAccess { .. } => "child-access",
            Self::JobAccess { .. } => "job-access",
            Self::ExternalMcp { .. } => "external-mcp",
            Self::HubSettings { .. } => "hub-settings",
            Self::ClaudeProfiles { .. } => "claude-profiles",
            Self::Diagnose(_) => "diagnose",
            Self::OpenArtifact { .. } => "artifact-open",
            Self::ArtifactDesign(_) => "artifact-design",
            Self::Updates => "updates",
            Self::DownloadUpdate { .. } => "update-download",
        }
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            Self::Diagnose(_) => Some(methods::APP_DIAGNOSE),
            Self::OpenArtifact { .. } => Some(methods::ARTIFACTS_OPEN),
            Self::ArtifactDesign(_) => Some(methods::ARTIFACTS_DESIGN),
            Self::ClaudeProfiles { change: None } => Some(methods::PROFILES_LIST),
            Self::ClaudeProfiles {
                change: Some(change),
            } => Some(change.call().0),
            _ => None,
        }
    }

    /// A second change to the design does not call off the first.
    fn queued(&self) -> bool {
        matches!(self, Self::ArtifactDesign(_))
    }

    fn keeps(&self, before: &Self, before_failed: bool) -> bool {
        !before_failed
            && matches!(
                (self, before),
                (Self::ArtifactDesign(_), Self::ArtifactDesign(_))
            )
    }
}

impl Request {
    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::ChildAccess { set } => {
                let config = match set {
                    // `agents` deep-merges on save, so only this key changes.
                    Some(enabled) => {
                        let saved = backend
                            .call(
                                methods::CONFIG_SAVE,
                                json!({"agents":{"childFullAccess":enabled}}),
                            )
                            .await?;
                        ensure!(
                            AgentsConfig::parse(&saved).child_full_access == *enabled,
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                let agents = AgentsConfig::parse(&config);
                Ok(json!({
                    "childFullAccess": agents.child_full_access,
                    "fleetFullAccess": agents.fleet_full_access,
                }))
            }
            Self::JobAccess { set } => {
                let config = match set {
                    // `agents` deep-merges on save, so only this key changes.
                    Some(enabled) => {
                        let saved = backend
                            .call(
                                methods::CONFIG_SAVE,
                                json!({"agents":{"jobFullAccess":enabled}}),
                            )
                            .await?;
                        ensure!(
                            AgentsConfig::parse(&saved).job_full_access == *enabled,
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(json!({"jobFullAccess": AgentsConfig::parse(&config).job_full_access}))
            }
            Self::ExternalMcp { set } => {
                let config = match set {
                    // `agents` deep-merges on save, so only this key changes.
                    Some(ignore) => {
                        let saved = backend
                            .call(
                                methods::CONFIG_SAVE,
                                json!({"agents":{"ignoreExternalMcp":ignore}}),
                            )
                            .await?;
                        ensure!(
                            AgentsConfig::parse(&saved).ignore_external_mcp == *ignore,
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(json!({"ignoreExternalMcp": AgentsConfig::parse(&config).ignore_external_mcp}))
            }
            Self::HubSettings { set } => {
                let config = match set {
                    // Objects deep-merge on save, so only this path changes.
                    Some(change) => {
                        let saved = backend.call(methods::CONFIG_SAVE, change.patch()).await?;
                        ensure!(
                            change.kept(&saved),
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(crate::shell::hub_settings::hub_settings(&config))
            }
            Self::ClaudeProfiles { change } => {
                let mut outcome = None;
                if let Some(change) = change {
                    let (method, params) = change.call();
                    let reply = backend.call(method, params).await?;
                    if matches!(
                        change,
                        crate::shell::launch_profiles::ProfileChange::Add {
                            share_assets: true,
                            ..
                        }
                    ) {
                        outcome = Some(crate::shell::launch_profiles::share_outcome(&reply));
                    }
                }
                let list = backend.call(methods::PROFILES_LIST, json!({})).await?;
                // How a shared add went rides with the list it answers.
                Ok(match outcome {
                    Some(outcome) => json!({"profiles": list, "shareOutcome": outcome}),
                    None => list,
                })
            }
            Self::Diagnose(subject) => backend.diagnose(subject.params()).await,
            Self::OpenArtifact { page, theme } => {
                // In the last theme it had, a page still opens.
                let _ = backend
                    .call(methods::ARTIFACTS_DESIGN, json!({"theme": theme.0}))
                    .await;
                backend.call(methods::ARTIFACTS_OPEN, page.params()).await
            }
            Self::ArtifactDesign(change) => {
                backend
                    .call(methods::ARTIFACTS_DESIGN, change.params())
                    .await
            }
            Self::Updates => {
                crate::shell::updates::check(&crate::shell::updates::installed_version()).await
            }
            Self::DownloadUpdate { asset } => {
                let path = crate::shell::updates::download(asset).await?;
                Ok(json!({"installer": path, "version": asset["version"]}))
            }
        }
    }
}
