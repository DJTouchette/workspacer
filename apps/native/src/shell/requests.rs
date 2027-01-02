//! The App shell's requests: the hub's shared settings, Diagnose and
//! updates.
use crate::shell::boards::Change;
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
    /// Start a configured ACP agent and say whether it answers.
    TestAcpAgent { id: String },
    /// The hub's Claude launch profiles (`profiles.*`): read (`None`) or make
    /// one change, then read the list back (see
    /// [`crate::shell::launch_profiles`]).
    ClaudeProfiles {
        change: Option<crate::shell::launch_profiles::ProfileChange>,
    },
    /// Ask the hub's diagnose harness to explain an error on screen
    /// (`app.diagnose`, see `crate::shell::diagnose`).
    Diagnose(crate::shell::diagnose::Subject),
    /// Where the hub serves a board page, once it has the theme on screen.
    OpenBoard {
        page: crate::shell::boards::Page,
        theme: crate::shell::boards::Theme,
    },
    /// How boards look: read, or make one change.
    BoardDesign(Change),
    /// How long the hub keeps chats: read, change, back up or import (see
    /// [`crate::shell::chat_retention`]).
    ChatRetention(crate::shell::chat_retention::Ask),
    /// How many chats would go with these periods (`chats.retentionPreview`).
    ChatRetentionPreview(crate::shell::chat_retention::Wish),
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
            | Self::TestAcpAgent { .. }
            | Self::ClaudeProfiles { .. }
            | Self::Diagnose(_)
            | Self::OpenBoard { .. }
            | Self::BoardDesign(_)
            | Self::ChatRetention(_)
            | Self::ChatRetentionPreview(_)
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
            Self::TestAcpAgent { .. } => "acp-test",
            Self::ClaudeProfiles { .. } => "claude-profiles",
            Self::Diagnose(_) => "diagnose",
            Self::OpenBoard { .. } => "board-open",
            Self::BoardDesign(Change::Edit(_)) => "board-file",
            Self::BoardDesign(Change::Theme(_)) => "board-theme",
            Self::BoardDesign(_) => "board-design",
            Self::ChatRetention(_) => "chat-retention",
            Self::ChatRetentionPreview(_) => "chat-retention-preview",
            Self::Updates => "updates",
            Self::DownloadUpdate { .. } => "update-download",
        }
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            Self::Diagnose(_) => Some(methods::APP_DIAGNOSE),
            Self::OpenBoard { .. } => Some(methods::BOARDS_OPEN),
            Self::BoardDesign(_) => Some(methods::BOARDS_DESIGN),
            Self::TestAcpAgent { .. } => Some(methods::LAUNCH_MODELS),
            Self::ClaudeProfiles { change: None } => Some(methods::PROFILES_LIST),
            Self::ClaudeProfiles {
                change: Some(change),
            } => Some(change.call().0),
            Self::ChatRetention(ask) => Some(ask.method()),
            Self::ChatRetentionPreview(_) => Some(methods::CHATS_RETENTION_PREVIEW),
            _ => None,
        }
    }

    /// The hub may still apply a change it was asked for.
    fn never_superseded(&self) -> bool {
        matches!(self, Self::ChatRetention(ask) if ask.is_change())
    }

    /// A second change to the design does not call off the first.
    fn queued(&self) -> bool {
        matches!(self, Self::BoardDesign(_))
    }

    fn keeps(&self, before: &Self, before_failed: bool) -> bool {
        !before_failed && matches!((self, before), (Self::BoardDesign(_), Self::BoardDesign(_)))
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
                        let change = if change.acp.is_some() {
                            let now = backend.call(methods::CONFIG_GET, json!({})).await?;
                            &change.made_on(&now)?
                        } else {
                            change
                        };
                        let saved = backend.call(methods::CONFIG_SAVE, change.patch()).await?;
                        ensure!(
                            change.kept(&saved),
                            "The hub did not save the setting. Its config may be busy, or only the hub's owner can change this"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(crate::shell::hub_settings::hub_settings(&config))
            }
            Self::TestAcpAgent { id } => backend.test_acp_agent(id).await,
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
            Self::OpenBoard { page, theme } => {
                // In the last theme it had, a page still opens.
                let _ = backend
                    .call(methods::BOARDS_DESIGN, json!({"theme": theme.0}))
                    .await;
                let mut opened = backend.call(methods::BOARDS_OPEN, page.params()).await?;
                // As it is now: the app may not have listed browsers yet.
                let browsers = backend.call(methods::BROWSER_LIST, json!({})).await;
                let chromium = browsers.is_ok_and(|list| list["available"] == true);
                opened["chromium"] = json!(chromium);
                if !chromium {
                    opened["here"] = json!(backend.on_this_machine().await);
                }
                Ok(opened)
            }
            Self::BoardDesign(change) => {
                let mut design = backend
                    .call(methods::BOARDS_DESIGN, change.params())
                    .await?;
                if matches!(change, Change::Edit(_)) {
                    design["here"] = json!(backend.on_this_machine().await);
                }
                Ok(design)
            }
            Self::ChatRetention(ask) => backend.call(ask.method(), ask.params()).await,
            Self::ChatRetentionPreview(wish) => {
                backend
                    .call(methods::CHATS_RETENTION_PREVIEW, wish.params())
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
