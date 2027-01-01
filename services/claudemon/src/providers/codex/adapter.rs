//! Codex's [`ProviderAdapter`]: one driver over the app-server, either the
//! hybrid (native TUI in a PTY) or headless (`transport: "stream"`), picked
//! per spawn.

use std::path::{Path, PathBuf};

use workspacer_kernel::CodexAccess;

use super::{list_models, spawn_session, CodexFork};
use crate::daemon::spawn::{
    codex_fork_plan, managed_codex_context_window_for_spawn, ForkPlan, SpawnManagedPayload,
};
use crate::providers::adapter::{
    BoxFuture, ForkRefusal, ManagedLaunch, ProviderAdapter, SubagentReplay,
};
use crate::providers::{codex_rollout, ModelInfo, SpawnExtras};
use crate::session::conversation::ConversationItem;
use crate::session::images::ImageUse;
use crate::session::state::{Provider, SessionState, Transport};
use crate::session::store::PostSwitchContextConfirmation;
use crate::session::{ConversationStore, SessionStore};

/// See the module docs.
pub struct CodexAdapter;

/// The one Codex adapter, returned by
/// [`crate::providers::adapter::managed_adapter`].
pub static ADAPTER: CodexAdapter = CodexAdapter;

impl ProviderAdapter for CodexAdapter {
    fn provider(&self) -> Provider {
        Provider::Codex
    }

    /// Codex has no system-prompt channel wired: the app-server turn input
    /// (and the fallback TUI paste) carry them, once per driver life.
    fn prepends_instructions(&self) -> bool {
        true
    }

    fn spawn(&self, launch: ManagedLaunch<'_>) {
        let ManagedLaunch {
            store,
            conv,
            session_id,
            payload,
            bin,
            fork,
            facade,
            generation,
            // Codex keeps count of its thread.
            used: _,
        } = launch;
        // Resume: rejoin the prior life's app-server thread (persisted in the
        // codex-threads sidecar) and pre-seed the conversation from its
        // rollout, so the pane shows the history immediately. Resume is
        // headless-only — the TUI can't rejoin an arbitrary thread — so it
        // forces the stream transport.
        // A fork opens a NEW thread from the source's (`thread/fork`) instead
        // of rejoining it; the source thread is in the plan.
        let resume_thread = payload
            .resume
            .as_deref()
            .filter(|_| fork.is_none())
            .and_then(codex_rollout::thread_for);
        if payload.resume.is_some() && fork.is_none() && resume_thread.is_none() {
            tracing::warn!(session = %session_id, "codex resume requested but no thread recorded — starting fresh");
        }
        let codex_fork = fork.and_then(|plan| {
            Some(CodexFork {
                thread: plan.thread.clone()?,
                last_turn_id: plan.last_turn_id.clone(),
            })
        });
        let headless = payload.transport.as_deref() == Some("stream")
            || resume_thread.is_some()
            || codex_fork.is_some();
        if headless {
            // Stamped before the driver starts (like claude-stream) so every
            // snapshot/frame gates the pane GUI-only from the session's first
            // instant.
            store.set_transport(session_id, Transport::Stream);
        }
        let access = launch_access(payload);
        // A thread that was ever at another level keeps that sandbox when it is
        // resumed or forked, so `ask` has to be stated there. One from outside
        // Workspacer may have been at any level.
        let source = payload.resume.as_deref();
        let left_ask = access != CodexAccess::Ask
            || payload.outside.is_some()
            || source.is_some_and(|source| codex_rollout::access_for(source).is_some());
        codex_rollout::record_access(session_id, left_ask.then_some(access));
        if let Some(tid) = &resume_thread {
            seed_resumed_log(conv, session_id, tid);
        }
        spawn_session(
            store.clone(),
            conv.clone(),
            session_id.to_string(),
            generation.expect("Codex publication claims its generation"),
            payload.cwd.clone(),
            payload.model.clone(),
            payload.effort.clone(),
            managed_codex_context_window_for_spawn(
                payload.context_window,
                store
                    .requested_model_selection(session_id)
                    .and_then(|selection| selection.selection.context_window),
                payload.resume.is_some(),
            ),
            bin,
            access,
            headless,
            resume_thread,
            codex_fork,
            facade,
            SpawnExtras {
                env: payload.env.clone(),
                extra_args: payload.extra_args.clone(),
                skill_roots: payload.skill_roots.clone(),
                codex_experimental: payload.codex_experimental_api,
            },
        )
    }

    // Default before normalization/persistence so direct, model-less managed
    // Codex callers receive the same request as desktop and hub callers.
    // `normalize_model_input` permits this Codex-only model-less pair.
    fn prepare_spawn(&self, payload: &mut SpawnManagedPayload) {
        payload.context_window = managed_codex_context_window_for_spawn(
            payload.context_window,
            None,
            payload.resume.is_some(),
        );
    }

    fn claims_generation_at_spawn(&self) -> bool {
        true
    }

    /// `-c model=<toml string>`; the last one wins.
    fn pty_argv_model(&self, argv: &[String]) -> Option<String> {
        let mut model = None;
        for pair in argv.windows(2) {
            if pair[0] != "-c" {
                continue;
            }
            let Some(value) = pair[1].trim().strip_prefix("model=") else {
                continue;
            };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            model = serde_json::from_str::<String>(value)
                .ok()
                .or_else(|| Some(value.to_string()));
        }
        model
    }

    fn set_pty_argv_model(&self, argv: &mut Vec<String>, model: &str) {
        let mut out = Vec::with_capacity(argv.len() + 2);
        let mut index = 0;
        while index < argv.len() {
            if argv[index] == "-c"
                && argv
                    .get(index + 1)
                    .is_some_and(|value| value.trim().starts_with("model="))
            {
                index += 2;
                continue;
            }
            out.push(argv[index].clone());
            index += 1;
        }
        out.extend([
            "-c".to_string(),
            format!(
                "model={}",
                serde_json::to_string(model).expect("serializing a string cannot fail")
            ),
        ]);
        *argv = out;
    }

    /// Codex's documented spawn-time override, `-c model_context_window=N`.
    fn set_pty_argv_context_window(&self, argv: &mut Vec<String>, window: Option<u64>) {
        let mut out = Vec::with_capacity(argv.len() + usize::from(window.is_some()) * 2);
        let mut index = 0;
        while index < argv.len() {
            if argv[index] == "-c"
                && argv
                    .get(index + 1)
                    .is_some_and(|value| value.trim().starts_with("model_context_window="))
            {
                index += 2;
                continue;
            }
            out.push(argv[index].clone());
            index += 1;
        }
        if let Some(window) = window {
            out.extend(["-c".to_string(), format!("model_context_window={window}")]);
        }
        *argv = out;
    }

    /// The hybrid: the PTY is Codex's own TUI, the GUI tails its rollout.
    fn tails_pty_rollout(&self) -> bool {
        true
    }

    fn honours_spawn_env(&self) -> bool {
        true
    }

    fn lists_models(&self) -> bool {
        true
    }

    fn list_models<'a>(
        &self,
        bin: &'a str,
        cwd: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<Vec<ModelInfo>>> {
        Box::pin(list_models(bin, cwd))
    }

    fn fork_plan<'a>(
        &self,
        store: &'a SessionStore,
        conv: &'a ConversationStore,
        _payload: &'a SpawnManagedPayload,
        source: &'a str,
        before: Option<&'a str>,
    ) -> Option<BoxFuture<'a, Result<ForkPlan, ForkRefusal>>> {
        Some(Box::pin(codex_fork_plan(store, conv, source, before)))
    }

    /// A daemon-owned copy whose path the app-server reads.
    fn image_use(&self) -> ImageUse {
        ImageUse::Copy
    }

    /// The app-server marks a new `last` + runtime context-window update
    /// explicitly, so any fresh pair is successor evidence.
    fn post_switch_context_confirmation(&self) -> Option<PostSwitchContextConfirmation> {
        Some(PostSwitchContextConfirmation::AnyFreshPair)
    }

    fn stops_when_idle(&self) -> bool {
        true
    }

    /// The thread's rollout under `$CODEX_HOME/sessions`.
    fn source_transcript<'a>(&self, state: &'a SessionState) -> BoxFuture<'a, Option<PathBuf>> {
        let id = state.session_id.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let thread = codex_rollout::thread_for(&id)?;
                let path = codex_rollout::rollout_for_thread(&thread)?;
                let home = codex_rollout::codex_home()?;
                path.starts_with(home.join("sessions")).then_some(path)
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn replay_transcript<'a>(&self, path: &'a Path) -> BoxFuture<'a, Vec<ConversationItem>> {
        let path = path.to_path_buf();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || codex_rollout::replay_conversation(&path))
                .await
                .unwrap_or_default()
        })
    }

    /// A child agent's own rollout (its id is the child thread's). The reply
    /// has no `first_seq`.
    fn subagent_conversation<'a>(
        &self,
        _state: &'a SessionState,
        agent_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<SubagentReplay, String>>> {
        Some(Box::pin(async move {
            let items = codex_rollout::rollout_for_thread(agent_id)
                .map(|path| codex_rollout::replay_conversation(&path))
                .unwrap_or_default();
            Ok(SubagentReplay {
                seq: items.len(),
                first_seq: None,
                items,
            })
        }))
    }
}

/// The access level a launch runs at. A session comes back at the level it had,
/// and so does its fork: a caller that cannot read a sandboxed level must not
/// widen it.
fn launch_access(payload: &SpawnManagedPayload) -> CodexAccess {
    let requested = CodexAccess::requested(payload.permission_mode.as_deref(), payload.yolo);
    payload
        .resume
        .as_deref()
        .and_then(codex_rollout::access_for)
        .map_or(requested, |recorded| recorded.resumed(requested))
}

/// Give a resumed session its thread's whole rollout as its log, unless the
/// log is already resident (a resume in the same daemon life would otherwise
/// duplicate it). A stopped session's VIEW of a long rollout is only its tail
/// and is never stored, so it cannot be what "resident" means here.
pub(crate) fn seed_resumed_log(conv: &ConversationStore, session_id: &str, thread: &str) {
    let empty = conv
        .snapshot(session_id)
        .is_none_or(|(_, items)| items.is_empty());
    if !empty {
        return;
    }
    if let Some(path) = codex_rollout::rollout_for_thread(thread) {
        let items = codex_rollout::replay_conversation(&path);
        if !items.is_empty() {
            conv.push(session_id, items);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(body: serde_json::Value) -> CodexAccess {
        launch_access(&serde_json::from_value(body).unwrap())
    }

    #[test]
    fn an_older_caller_cannot_widen_a_sandboxed_session() {
        let sid = format!("codex-access-test-{}", uuid::Uuid::new_v4());
        let at = |body: serde_json::Value| {
            let mut launch = serde_json::json!({
                "provider": "codex", "cwd": "/", "resume": sid
            });
            launch
                .as_object_mut()
                .unwrap()
                .extend(body.as_object().unwrap().clone());
            launch
        };
        // Nothing recorded: as asked, as ever.
        assert_eq!(
            launch(at(serde_json::json!({"yolo": true}))),
            CodexAccess::Full
        );
        codex_rollout::record_access(&sid, Some(CodexAccess::Workspace));
        for body in [
            serde_json::json!({}),
            serde_json::json!({"yolo": true}),
            serde_json::json!({"permission_mode": "ask"}),
            serde_json::json!({"permission_mode": "yolo", "yolo": true}),
            serde_json::json!({"fork": true}),
        ] {
            assert_eq!(launch(at(body)), CodexAccess::Workspace);
        }
        assert_eq!(
            launch(at(serde_json::json!({"permission_mode": "read-only"}))),
            CodexAccess::ReadOnly
        );
        codex_rollout::forget_thread(&sid);
    }
}
