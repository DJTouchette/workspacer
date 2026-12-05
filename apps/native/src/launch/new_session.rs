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
    /// The work role, when the launch asks the hub to route it ("Auto
    /// (routing)": no model, so the hub chooses one).
    pub role: Option<String>,
}

impl NewSession {
    pub fn params(&self) -> Result<Value> {
        anyhow::ensure!(
            self.provider.launchable(),
            "Choose Claude, Codex, or Antigravity"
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
