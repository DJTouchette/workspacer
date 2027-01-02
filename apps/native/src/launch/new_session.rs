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
    /// What that branch starts from (`launch.spawn {worktreeBase}`); `None`
    /// leaves it to the hub.
    pub worktree_base: Option<String>,
    /// The hub launch profile (`profiles.*`) a fresh Claude launch starts
    /// with: the default one, edited in Settings. A resume sends none; the
    /// hub restarts a session with the profile it was launched with.
    pub profile_id: Option<String>,
    /// The session this one carries on in another provider (a provider
    /// switch): `launch.spawn {continuesFrom}`, so clients show the two as
    /// one conversation.
    pub continues_from: Option<String>,
    /// The session a handoff goes on from: `launch.spawn {accountFrom}`, so
    /// the hub starts the new one on the same account.
    pub account_from: Option<String>,
    /// The tickets and links a fresh session starts about: `launch.spawn
    /// {references}`, which the hub attaches as the user's before it starts.
    pub references: Vec<crate::sessions::session_references::Attach>,
    /// The pull request a fresh session reviews: `launch.spawn
    /// {reviewPullRequest}`, which checks its head out in a worktree of its
    /// own and starts the agent without the settings found there.
    pub review: Option<crate::workspace::pull_requests::Target>,
}

/// Providers the hub can start on somebody else's code without loading what
/// that code configures.
pub fn reviews(provider: &Provider) -> bool {
    matches!(provider, Provider::Claude | Provider::Codex)
}

impl NewSession {
    pub fn params(&self) -> Result<Value> {
        let acp = self.provider == Provider::Acp;
        anyhow::ensure!(
            // The agent was chosen when the session was started.
            self.provider.launchable()
                || acp
                || (self.resume_session_id.is_some() && self.provider.resumable()),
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
            if let Some(base) = &self.worktree_base {
                params["worktreeBase"] = json!(base);
            }
        }
        if let Some(pr) = &self.review {
            anyhow::ensure!(
                self.resume_session_id.is_none() && reviews(&self.provider),
                "Reviews run in a new Claude or Codex session"
            );
            params["reviewPullRequest"] = pr.params(json!({}));
            // It has a worktree of its own already.
            if let Some(map) = params.as_object_mut() {
                map.remove("worktree");
                map.remove("worktreeBase");
            }
        }
        if self.resume_session_id.is_none() && !self.references.is_empty() {
            params["references"] = self.references.iter().map(|r| r.fields()).collect();
        }
        if !agent.is_empty() {
            params["acpAgent"] = json!(agent);
        }
        if let Some(profile) = self
            .profile_id
            .as_deref()
            .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
            .filter(|_| self.provider == Provider::Claude && self.resume_session_id.is_none())
        {
            params["profileId"] = json!(profile);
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
        if let Some(source) = self
            .continues_from
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            params["continuesFrom"] = json!(source);
        }
        if let Some(source) = self
            .account_from
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            params["accountFrom"] = json!(source);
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
        assert!(launch.params().unwrap().get("worktreeBase").is_none());
        launch.worktree_base = Some("release/2".into());
        assert_eq!(launch.params().unwrap()["worktreeBase"], "release/2");
        // A resume continues in the folder the session already runs in.
        launch.resume_session_id = Some("s1".into());
        assert!(launch.params().unwrap().get("worktree").is_none());
    }

    #[test]
    fn a_fresh_launch_carries_what_it_is_about() {
        let mut launch = NewSession {
            provider: "codex".into(),
            cwd: "/work/project".into(),
            ..Default::default()
        };
        assert!(launch.params().unwrap().get("references").is_none());
        launch.references = vec![crate::sessions::session_references::Attach {
            key: Some("PROJ-7".into()),
            title: Some("Fix login".into()),
            ..Default::default()
        }];
        assert_eq!(
            launch.params().unwrap()["references"],
            json!([{"key": "PROJ-7", "title": "Fix login"}])
        );
        launch.resume_session_id = Some("s1".into());
        assert!(launch.params().unwrap().get("references").is_none());
    }

    #[test]
    fn a_review_names_its_pull_request_and_brings_its_own_worktree() {
        let mut launch = NewSession {
            provider: "claude".into(),
            cwd: "/work/project".into(),
            worktree: true,
            review: Some(crate::workspace::pull_requests::Target {
                url: "https://github.com/o/r/pull/7".into(),
                provider: "github".into(),
            }),
            ..Default::default()
        };
        let params = launch.params().unwrap();
        assert_eq!(
            params["reviewPullRequest"],
            json!({"url": "https://github.com/o/r/pull/7", "provider": "github"})
        );
        assert!(params.get("worktree").is_none());
        assert_eq!(params["skipPermissions"], false);
        launch.provider = Provider::Antigravity;
        assert!(launch.params().is_err(), "the hub cannot isolate it");
        launch.provider = Provider::Claude;
        launch.resume_session_id = Some("s1".into());
        assert!(launch.params().is_err());
    }

    #[test]
    fn fresh_claude_launches_name_their_profile_resumes_and_others_do_not() {
        let mut launch = NewSession {
            provider: Provider::Claude,
            cwd: "/work/project".into(),
            profile_id: Some("p-1".into()),
            ..Default::default()
        };
        assert_eq!(launch.params().unwrap()["profileId"], "p-1");
        // The hub restores a resumed session's own profile.
        launch.resume_session_id = Some("s1".into());
        assert!(launch.params().unwrap().get("profileId").is_none());
        launch.resume_session_id = None;
        launch.provider = "codex".into();
        assert!(launch.params().unwrap().get("profileId").is_none());
    }
}
