//! A New session launch's settings as the user entered them, and the
//! `launch.spawn` params they become.
use anyhow::Result;
use serde_json::{Value, json};

use crate::kernel::Provider;
use crate::launch::{LaunchProvider, Permission, absolute_directory};

/// User-entered launch settings. Paths refer to the connected hub's machine.
#[derive(Clone, Debug, Default)]
pub struct NewSession {
    pub provider: Provider,
    pub cwd: String,
    pub label: String,
    pub model: String,
    pub message: String,
    pub context_window: Option<u64>,
    pub permission: Permission,
    /// Reasoning effort id; empty = the provider's default for the model.
    pub effort: String,
    pub resume_session_id: Option<String>,
    /// The configured ACP agent's id when `provider` is [`Provider::Acp`].
    pub acp_agent: String,
    /// Run the agent in an isolated git worktree of `cwd` on a branch of its
    /// own (`launch.spawn {worktree: true}`); the hub falls back to `cwd`
    /// itself, and says why, when it cannot make one.
    pub worktree: bool,
    /// The work role, when the launch asks the hub to route it ("Auto
    /// (routing)": no model, so the hub chooses one).
    pub role: Option<String>,
}

impl NewSession {
    pub fn params(&self) -> Result<Value> {
        let acp = self.provider == Provider::Acp;
        anyhow::ensure!(
            self.provider.launchable() || acp,
            "Choose Claude, Codex, Antigravity, or a configured ACP agent"
        );
        // A new ACP launch names its agent; a resume may leave it to the
        // hub, which relaunches the agent the session was started with.
        let agent = self.acp_agent.trim();
        anyhow::ensure!(
            if acp {
                !agent.is_empty() || self.resume_session_id.is_some()
            } else {
                agent.is_empty()
            },
            "Choose one of the ACP agents configured on the hub"
        );
        let cwd = self.cwd.trim();
        anyhow::ensure!(
            absolute_directory(cwd),
            "Enter an absolute project directory on the hub's machine"
        );
        anyhow::ensure!(
            self.message.len() <= 65536,
            "Initial message must be at most 64 KiB"
        );
        let mode = self.permission.wire(&self.provider)?;
        let mut params = json!({"provider":self.provider,"cwd":cwd,"transport":"stream",
            "skipPermissions":self.permission == Permission::FullAccess,"permissionMode":mode});
        if let Some(id) = &self.resume_session_id {
            params["resumeSessionId"] = json!(id);
        } else if self.worktree {
            // A resume continues where the session already runs.
            params["worktree"] = json!(true);
        }
        if !agent.is_empty() {
            params["acpAgent"] = json!(agent);
        }
        if let Some(role) = self
            .role
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            anyhow::ensure!(
                self.model.trim().is_empty() && self.context_window.is_none(),
                "A routed launch names no model"
            );
            params["role"] = json!(role);
        }
        if let Some(window) = self.context_window {
            anyhow::ensure!(
                window > 0 && !self.model.trim().is_empty(),
                "Choose a model for the context window"
            );
            params["contextWindow"] = json!(window);
        }
        let effort = self.effort.trim();
        if !effort.is_empty() {
            anyhow::ensure!(
                crate::launch::valid_effort(effort),
                "Choose an effort level from the list"
            );
            params["effort"] = json!(effort);
        }
        for (key, value) in [
            ("label", &self.label),
            ("model", &self.model),
            ("message", &self.message),
        ] {
            if !value.trim().is_empty() {
                params[key] = json!(value.trim());
            }
        }
        // No name given: ask the owning hub to name it after its first
        // exchange (`agents.autoTitle`). A typed label is never replaced.
        if self.label.trim().is_empty() {
            params["autoTitle"] = json!(true);
        }
        Ok(params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_isolated_worktree_is_asked_for_fresh_launches_only() {
        let mut launch = NewSession {
            provider: "codex".into(),
            cwd: "/work/project".into(),
            ..Default::default()
        };
        assert!(launch.params().unwrap().get("worktree").is_none());
        launch.worktree = true;
        assert_eq!(launch.params().unwrap()["worktree"], true);
        // A resume continues in the folder the session already runs in.
        launch.resume_session_id = Some("s1".into());
        assert!(launch.params().unwrap().get("worktree").is_none());
    }
}
