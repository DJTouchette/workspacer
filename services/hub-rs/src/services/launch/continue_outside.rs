//! `launch.continueOutside {provider, id, …}`: a new session that carries on
//! a conversation a person started with plain `claude` or `codex`
//! (`sessions::outside`).
//!
//! It is a fork, never a resume: a resume has the CLI append to the original
//! transcript, which is the user's and stays as it is. The hub finds the
//! original itself, by provider and id; the launch then takes the ordinary
//! path (admission, journal, account), with the defaults of a new session in
//! that folder.
use super::{
    agent_lifecycle::LaunchRecord,
    agent_spawn::{ForkSource, Role, SpawnCoordinator, plain_id},
    spawn_plan::Plan,
};
use crate::services::sessions::outside::Outside;
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Params {
    provider: String,
    /// `sessions.outside`'s `id`.
    id: String,
    /// `launch.spawn`'s own, for a client with a choice of its own for new
    /// sessions. Left out, the hub's defaults apply.
    permission_mode: Option<String>,
    skip_permissions: Option<bool>,
}

impl SpawnCoordinator {
    pub(super) async fn continue_outside_for(
        self: &Arc<Self>,
        caller: crate::Caller,
        params: Params,
        outside: &Arc<Outside>,
    ) -> Result<Value> {
        ensure!(
            !caller.federated,
            "a conversation from outside Workspacer is continued on its own machine only"
        );
        ensure!(
            matches!(params.provider.as_str(), "claude" | "codex") && plain_id(&params.id),
            "launch.continueOutside requires {{ provider: claude or codex, id }}"
        );
        let found = outside.find(&params.provider, &params.id).await?;
        ensure!(
            Path::new(&found.cwd).is_dir(),
            "the folder {} no longer exists, so this conversation cannot be continued",
            found.cwd
        );
        let mut spawn = json!({
            "provider": found.provider,
            "cwd": found.cwd,
            "transport": "stream",
        });
        if !found.title.is_empty() {
            spawn["label"] = json!(found.title);
        }
        if let Some(profile) = &found.profile {
            spawn["profileId"] = json!(profile);
        }
        if let Some(mode) = &params.permission_mode {
            spawn["permissionMode"] = json!(mode);
        }
        if let Some(skip) = params.skip_permissions {
            spawn["skipPermissions"] = json!(skip);
        }
        let source = ForkSource {
            session: found.id,
            before: None,
            project: None,
            cwd: found.cwd.as_str().into(),
            outside: Some(found.path),
        };
        self.spawn_admitted(spawn, Some(caller), None, Some(source), Role::User)
            .await
    }
}

/// Name the original to the engine, and keep it on the launch record.
pub(super) fn mark(plan: &mut Plan, session: &str, transcript: &Path) {
    let transcript = transcript.to_string_lossy();
    plan.request["outside"] = json!({"session": session, "transcript": transcript});
    plan.metadata["forkedFrom"]["outside"] = json!({
        "transcript": transcript,
        "at": chrono::Utc::now().timestamp_millis(),
    });
}

/// A later launch of such a session names the original again: the engine
/// protects it at each of them.
pub(super) fn carry(plan: &mut Plan, previous: &LaunchRecord) {
    let from = &previous.metadata["forkedFrom"];
    let (Some(session), Some(transcript)) = (
        from["sessionId"].as_str(),
        from["outside"]["transcript"].as_str(),
    ) else {
        return;
    };
    plan.metadata["forkedFrom"] = from.clone();
    if plan.provider == previous.provider {
        plan.request["outside"] = json!({"session": session, "transcript": transcript});
    }
}
