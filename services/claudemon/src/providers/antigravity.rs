//! Google Antigravity CLI (`agy`) adapter — drives `agy acp` (Agent Client
//! Protocol JSON-RPC 2.0 over stdio) through the shared ACP client
//! ([`super::acp`]) as a thin preset.
//!
//! # Transport: ACP (`agy acp`)
//!
//! `agy acp` speaks newline-delimited JSON-RPC 2.0 on stdin/stdout:
//!   - `initialize` → negotiates protocol v1 and advertises capabilities
//!     (`loadSession`, `promptCapabilities.image`, `_meta.antigravity.systemPrompt.append`).
//!   - `session/new` → creates a session with `cwd`, `mcpServers`, and optional
//!     `_meta.antigravity.systemPrompt.append`, returning `sessionId`, `models`,
//!     `modes` (`default`, `accept-edits`, `auto`, `plan`), and `configOptions`
//!     (`model`, `thought_level`, `mode`).
//!   - `session/load` → resumes a prior ACP session by ID and replays its history.
//!   - `session/prompt` → runs a turn (text + inline base64 image blocks); the
//!     response carries `stopReason` and per-turn `usage`.
//!   - `session/set_config_option` / `session/set_mode` → live model, thinking
//!     effort, and permission mode switches.
//!   - `session/cancel` → interrupts an active turn.
//!   - `session/request_permission` (agent → client request) → interactive tool
//!     approval parked in the session's pending approval card.
//!   - `session/update` (agent → client notification) → streaming text,
//!     thoughts/reasoning, tool calls & updates, plans, usage/context occupancy,
//!     and config/mode changes.
//!
//! All wire shapes below were captured live against Antigravity ACP Server
//! 1.5.13 (`agy.exe`).
//!
//! What is Antigravity's own: the `agy acp` argv (`--dangerously-skip-permissions`,
//! `--add-dir` for Workspacer's role skills), role instructions as
//! `_meta.antigravity.systemPrompt.append`, its fixed mode table (bypassing
//! approvals is `auto` plus Workspacer answering them, and an agent started
//! bypassing cannot ask again), compound `<model>-<effort>` ids, pricing-table
//! cost estimates, and the brain-directory subagent scan after each turn.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use directories::BaseDirs;
use serde_json::{json, Value};
use tokio::process::Command;

use super::acp::protocol::{AgentCaps, Channels, ModeCatalog, ModeTarget, ModelChannel};
use super::acp::{Preset, Run, Sidecar};
use super::antigravity_artifacts::{child_transcript, ChildFile};
use super::{Facade, ModelInfo};
use crate::agent_shim::EngineRecord;
use crate::session::conversation::FileReader;
use crate::session::{ConversationStore, SessionStore};

pub use super::acp::protocol::{
    extract_prompt_usage, parse_acp_models, split_compound_model, translate_update, TranslateState,
    UpdateMeta,
};
#[cfg(test)]
use super::acp::protocol::{parse_permission_request, permission_outcome};
#[cfg(test)]
use super::AgentUpdate;
#[cfg(test)]
use crate::session::state::PlanStatus;
#[cfg(test)]
use crate::session::store::ManagedDecision;

/// Spawn-time configuration for an Antigravity ACP session. Serialized beside
/// an agent shim so a later engine can drive the same `agy acp` again.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SpawnConfig {
    pub session_id: String,
    pub cwd: String,
    /// Resolved `agy` binary (falls back to `"agy"`).
    pub bin: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Initial permission mode (`default`, `acceptEdits`, `auto`, `plan`, `bypassPermissions`).
    pub permission_mode: Option<String>,
    /// Resume a prior Workspacer session via its persisted ACP session ID.
    pub resume: Option<String>,
    /// The resume must rejoin the recorded session or fail (never fresh).
    #[serde(default)]
    pub require_resume: bool,
    pub extra_args: Vec<String>,
    /// Extra skill directories (Workspacer role skills) exposed natively to
    /// `agy acp` via `--add-dir` + `.agents/skills.json`.
    pub skill_roots: Vec<String>,
    pub env: HashMap<String, String>,
    pub yolo: bool,
    pub facade: Facade,
    /// What the session used in its earlier lives.
    #[serde(default)]
    pub used: crate::session::state::Used,
}

// ── Session sidecar (Workspacer session_id → ACP sessionId) ──────────────────

/// Persist which ACP session ID backs a Workspacer session (for resume).
pub fn record_acp_session(session_id: &str, acp_session_id: &str) {
    Sidecar::antigravity().record(session_id, acp_session_id);
}

/// Look up the ACP session ID recorded for a prior Workspacer session.
pub fn acp_session_for(session_id: &str) -> Option<String> {
    Sidecar::antigravity().lookup(session_id)
}

/// Materialize an app-owned wrapper directory containing `.agents/skills.json`
/// pointing at `skill_roots`, so `agy acp --add-dir <wrapper>` natively loads
/// Workspacer's per-role skills (e.g. `spawn-agent`, `handoff`, `checkpoint`)
/// without writing anything into the user's project directory.
fn prepare_skill_add_dir(skill_roots: &[String]) -> Option<PathBuf> {
    let base = BaseDirs::new()?
        .home_dir()
        .join(".workspacer")
        .join("antigravity-skill-roots");
    prepare_skill_add_dir_in(&base, skill_roots)
}

fn prepare_skill_add_dir_in(base: &std::path::Path, skill_roots: &[String]) -> Option<PathBuf> {
    let mut normalized: Vec<String> = Vec::new();
    for root in skill_roots {
        let trimmed = root.trim();
        if trimmed.is_empty() {
            continue;
        }
        let slash = trimmed.replace('\\', "/");
        if !normalized.contains(&slash) {
            normalized.push(slash);
        }
    }
    if normalized.is_empty() {
        return None;
    }
    // Stable FNV-1a 64-bit hash over the ordered root list so repeated launches
    // reuse the same wrapper directory cleanly.
    let mut hash: u64 = 0xcbf29ce484222325;
    for root in &normalized {
        for b in root.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let wrapper = base.join(format!("{hash:016x}"));
    let agents_dir = wrapper.join(".agents");
    std::fs::create_dir_all(&agents_dir).ok()?;
    let manifest_path = agents_dir.join("skills.json");
    let entries: Vec<Value> = normalized
        .into_iter()
        .map(|p| json!({ "path": p }))
        .collect();
    let body = serde_json::to_string_pretty(&json!({ "entries": entries })).ok()?;
    if std::fs::read_to_string(&manifest_path).ok().as_deref() != Some(body.as_str()) {
        let tmp = agents_dir.join(format!("skills.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, &body).is_ok() && std::fs::rename(&tmp, &manifest_path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
    }
    Some(wrapper)
}

// ── Mode normalization ───────────────────────────────────────────────────────

/// Convert Workspacer's permission mode spelling to Antigravity ACP's `modeId`.
/// Returns `(acp_mode_id, yolo_flag, canonical_wire_mode)`.
pub fn map_permission_mode(mode: &str) -> Option<(&'static str, bool, &'static str)> {
    match mode.trim() {
        "default" | "ask" => Some(("default", false, "default")),
        "acceptEdits" | "accept-edits" => Some(("accept-edits", false, "acceptEdits")),
        "auto" => Some(("auto", false, "auto")),
        "plan" => Some(("plan", false, "plan")),
        "bypassPermissions" | "yolo" => Some(("auto", true, "bypassPermissions")),
        _ => None,
    }
}

/// Convert an ACP `modeId` back to Workspacer's canonical observed permission mode.
pub fn observed_mode_from_acp(mode_id: &str, yolo_live: bool) -> &'static str {
    if yolo_live && mode_id != "plan" {
        return "bypassPermissions";
    }
    match mode_id.trim() {
        "accept-edits" | "acceptEdits" => "acceptEdits",
        "auto" => "auto",
        "plan" => "plan",
        _ => "default",
    }
}

// ── Model catalog discovery ──────────────────────────────────────────────────

/// Live-query available Antigravity models via a short-lived `agy acp`
/// handshake (`initialize` → `session/new` → `session/close`), cached with the
/// shared provider model cache.
pub async fn list_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let key = format!("antigravity:{bin}");
    let bin = bin.to_owned();
    let cwd = cwd.to_owned();
    super::cached_or_refresh(key, async move {
        let mut cmd = Command::new(&bin);
        cmd.arg("acp");
        let result =
            super::acp::driver::probe_session(cmd, &cwd, "Antigravity", true, false).await?;
        Ok(parse_acp_models(&result))
    })
    .await
}

// ── Provider port ────────────────────────────────────────────────────────────

/// Antigravity's [`ProviderAdapter`](super::adapter::ProviderAdapter): a
/// headless ACP driver that takes inline images and exposes its brain
/// directory's child agents as subagent conversations.
pub struct AntigravityAdapter;

/// The one Antigravity adapter, returned by [`super::adapter::managed_adapter`].
pub static ADAPTER: AntigravityAdapter = AntigravityAdapter;

impl super::adapter::ProviderAdapter for AntigravityAdapter {
    fn provider(&self) -> crate::session::state::Provider {
        crate::session::state::Provider::Antigravity
    }

    fn spawn(&self, launch: super::adapter::ManagedLaunch<'_>) {
        let payload = launch.payload;
        // Headless from its first instant: stamped before the driver starts.
        launch
            .store
            .set_transport(launch.session_id, crate::session::state::Transport::Stream);
        spawn_session(
            launch.store.clone(),
            launch.conv.clone(),
            SpawnConfig {
                session_id: launch.session_id.to_string(),
                cwd: payload.cwd.clone(),
                bin: launch.bin,
                model: payload.model.clone(),
                effort: payload.effort.clone(),
                permission_mode: payload.permission_mode.clone(),
                resume: payload.resume.clone(),
                require_resume: payload.require_resume,
                extra_args: payload.extra_args.clone(),
                skill_roots: payload.skill_roots.clone(),
                env: payload.env.clone(),
                yolo: payload.yolo,
                facade: launch.facade,
                used: launch.used,
            },
        );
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
    ) -> super::adapter::BoxFuture<'a, anyhow::Result<Vec<ModelInfo>>> {
        Box::pin(list_models(bin, cwd))
    }

    fn image_use(&self) -> crate::session::images::ImageUse {
        crate::session::images::ImageUse::Inline
    }

    /// Its own file does not hold all of a chat (see the chat store's context
    /// doc, "Antigravity"); a subagent's does, and nothing else tells of it.
    fn chat_file(&self, child: bool) -> Option<Box<dyn FileReader>> {
        child.then(|| Box::<ChildFile>::default() as _)
    }

    fn is_shut(
        &self,
        state: &crate::session::SessionState,
        _mains: &[PathBuf],
        _others: &[String],
    ) -> bool {
        let Some(brain) = super::antigravity_artifacts::brain_root() else {
            return false;
        };
        let mut children = state.subagents.iter();
        children.any(|sub| {
            super::antigravity_artifacts::transcript_path_in(&brain, &sub.id)
                .is_some_and(|path| crate::session::transcript::cannot_be_read(&path))
        })
    }

    fn children_of<'a>(
        &'a self,
        state: &'a crate::session::SessionState,
    ) -> super::adapter::BoxFuture<'a, Vec<(String, PathBuf)>> {
        let brain = super::antigravity_artifacts::brain_root();
        let ids: Vec<String> = state.subagents.iter().map(|sub| sub.id.clone()).collect();
        Box::pin(async move {
            let find = move || {
                let file = |id: String| Some((child_transcript(brain.as_ref()?, &id)?, id));
                let found = ids.into_iter().filter_map(file);
                found.map(|(path, id)| (id, path)).collect()
            };
            tokio::task::spawn_blocking(find).await.unwrap_or_default()
        })
    }
}

// ── Preset ───────────────────────────────────────────────────────────────────

/// `agy acp` on the shared ACP driver.
struct AntigravityPreset {
    cfg: SpawnConfig,
    run: Run,
    /// The brain files last scanned for subagents, to skip unchanged ticks.
    stamps: tokio::sync::Mutex<Vec<(PathBuf, Option<super::antigravity_artifacts::FileStamp>)>>,
}

impl AntigravityPreset {
    fn new(cfg: SpawnConfig) -> Arc<Self> {
        let run = Run {
            session_id: cfg.session_id.clone(),
            cwd: cfg.cwd.clone(),
            model: cfg.model.clone(),
            effort: cfg.effort.clone(),
            permission_mode: cfg.permission_mode.clone(),
            resume: cfg.resume.clone(),
            require_resume: cfg.require_resume,
            yolo: cfg.yolo,
            facade: cfg.facade.clone(),
            used: cfg.used.clone(),
        };
        Arc::new(AntigravityPreset {
            cfg,
            run,
            stamps: tokio::sync::Mutex::new(Vec::new()),
        })
    }
}

impl Preset for AntigravityPreset {
    fn label(&self) -> &str {
        "Antigravity"
    }

    fn provider(&self) -> crate::session::state::Provider {
        crate::session::state::Provider::Antigravity
    }

    fn run(&self) -> &Run {
        &self.run
    }

    fn command(&self) -> Command {
        let cfg = &self.cfg;
        let mut cmd = Command::new(&cfg.bin);
        cmd.arg("acp");
        if cfg.yolo {
            cmd.arg("--dangerously-skip-permissions");
        }
        if let Some(add_dir) = prepare_skill_add_dir(&cfg.skill_roots) {
            cmd.arg("--add-dir").arg(add_dir);
        }
        cmd.args(&cfg.extra_args)
            .current_dir(&cfg.cwd)
            .envs(&cfg.env);
        cmd
    }

    fn shim_record(&self) -> EngineRecord {
        EngineRecord {
            session_id: self.cfg.session_id.clone(),
            provider: "antigravity".into(),
            transport: "acp".into(),
            config: serde_json::to_value(&self.cfg).unwrap_or_default(),
        }
    }

    fn sidecar(&self) -> Sidecar {
        Sidecar::antigravity()
    }

    /// Only the Workspacer facade: Antigravity has its own question tool.
    fn mcp_servers(&self, _caps: &AgentCaps) -> Value {
        build_mcp_servers(&self.cfg.facade)
    }

    /// `agy acp` was always driven without a version check.
    fn checks_protocol_version(&self) -> bool {
        false
    }

    /// A recorded session is always loaded (`session/load`), advertised or
    /// not, as Antigravity's own client always did; a refusal starts fresh.
    fn resume_method(&self, _caps: &AgentCaps) -> Option<&'static str> {
        Some("session/load")
    }

    /// Model and thinking level always go through `session/set_config_option`
    /// (`model`, `thought_level`), as before the shared driver.
    fn pinned_channels(&self) -> Option<Channels> {
        Some(Channels {
            model: ModelChannel::ConfigOption,
            effort: true,
        })
    }

    fn session_new_meta(&self) -> Option<Value> {
        let instructions = self
            .cfg
            .facade
            .instructions
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        Some(json!({ "antigravity": { "systemPrompt": { "append": instructions } } }))
    }

    /// The requested mode as given; bypassing when started so.
    fn launch_mode(&self) -> String {
        self.cfg
            .permission_mode
            .clone()
            .filter(|m| map_permission_mode(m).is_some())
            .unwrap_or_else(|| {
                if self.cfg.yolo {
                    "bypassPermissions".into()
                } else {
                    "default".into()
                }
            })
    }

    /// As before the shared driver: a launch mode applies as given (an
    /// agent started bypassing keeps answering approvals itself), and no
    /// launch mode leaves the agent's own.
    fn launch_target(&self, _modes: &ModeCatalog) -> Result<ModeTarget, String> {
        Ok(
            match self
                .cfg
                .permission_mode
                .as_deref()
                .and_then(map_permission_mode)
            {
                Some((acp_mode, yolo, canonical)) => ModeTarget {
                    acp_mode: Some(acp_mode.to_owned()),
                    yolo: yolo || self.cfg.yolo,
                    canonical: canonical.to_owned(),
                },
                None => ModeTarget {
                    acp_mode: None,
                    yolo: self.cfg.yolo,
                    canonical: if self.cfg.yolo {
                        "bypassPermissions"
                    } else {
                        "default"
                    }
                    .to_owned(),
                },
            },
        )
    }

    fn resolve_mode(&self, requested: &str, _modes: &ModeCatalog) -> Result<ModeTarget, String> {
        let Some((acp_mode, yolo, canonical)) = map_permission_mode(requested) else {
            return Err(format!(
                "unsupported Antigravity permission mode '{requested}'"
            ));
        };
        // `agy acp --dangerously-skip-permissions` never asks again.
        if self.cfg.yolo && !yolo && acp_mode != "plan" {
            return Err(
                "Antigravity was started with approvals bypassed; restart the session to re-enable them"
                    .into(),
            );
        }
        Ok(ModeTarget {
            acp_mode: Some(acp_mode.to_owned()),
            yolo: yolo || (self.cfg.yolo && acp_mode != "plan"),
            canonical: canonical.to_owned(),
        })
    }

    fn observed_mode(&self, mode_id: &str, yolo: bool, _modes: &ModeCatalog) -> String {
        observed_mode_from_acp(mode_id, yolo).to_owned()
    }

    fn splits_compound_models(&self) -> bool {
        true
    }

    fn estimates_costs(&self) -> bool {
        true
    }

    fn closes_sessions(&self) -> bool {
        true
    }

    fn inline_images(&self, _caps: &AgentCaps) -> bool {
        true
    }

    fn thought_prefix(&self) -> &'static str {
        "agy-thought"
    }

    fn ticks(&self) -> bool {
        true
    }

    fn after_turn<'a>(
        &'a self,
        store: &'a SessionStore,
        session_id: &'a str,
        acp_session: &'a str,
        subagent_tool_ids: &'a [String],
        force: bool,
    ) -> super::adapter::BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut stamps = self.stamps.lock().await;
            sync_brain_artifacts(
                store,
                session_id,
                acp_session,
                subagent_tool_ids,
                &mut stamps,
                force,
            )
            .await;
        })
    }
}

fn build_mcp_servers(facade: &Facade) -> Value {
    let Some(url) = facade
        .mcp_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return json!([]);
    };
    json!([{
        "name": "workspacer",
        "type": "http",
        "url": url,
        "headers": [],
    }])
}

/// Spawn a managed Antigravity ACP session and drive it until termination.
pub fn spawn_session(store: SessionStore, conv: ConversationStore, cfg: SpawnConfig) {
    super::acp::driver::spawn(store, conv, AntigravityPreset::new(cfg));
}

/// Pick up an `agy acp` a previous engine left running under an agent shim
/// (see [`super::acp::driver::reattach`]).
pub fn reattach_session(
    store: SessionStore,
    conv: ConversationStore,
    found: crate::agent_shim::Found,
) -> tokio::sync::oneshot::Receiver<()> {
    let cfg: SpawnConfig = match serde_json::from_value(found.record.config.clone()) {
        Ok(cfg) => cfg,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "agent shim record unreadable; leaving it");
            return tokio::sync::oneshot::channel().1;
        }
    };
    super::acp::driver::reattach(store, conv, AntigravityPreset::new(cfg), found)
}

async fn sync_brain_artifacts(
    store: &SessionStore,
    session_id: &str,
    acp_sid: &str,
    subagent_tool_ids: &[String],
    last_stamps: &mut Vec<(PathBuf, Option<super::antigravity_artifacts::FileStamp>)>,
    force: bool,
) {
    let Some(brain) = super::antigravity_artifacts::brain_root() else {
        return;
    };
    if !force && !last_stamps.is_empty() {
        let unchanged = last_stamps
            .iter()
            .all(|(path, prev)| super::antigravity_artifacts::file_stamp(path) == *prev);
        if unchanged {
            return;
        }
    }
    let acp_sid = acp_sid.to_owned();
    let anchors = subagent_tool_ids.to_vec();
    let Ok(snap) = tokio::task::spawn_blocking(move || {
        super::antigravity_artifacts::scan_session_in(&brain, &acp_sid, &anchors)
    })
    .await
    else {
        return;
    };
    *last_stamps = snap.stamps.clone();
    store.record_subagent_artifacts(session_id, snap.subagents, snap.tasks);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_acp_models_extracts_base_families_and_per_model_efforts() {
        let result = json!({
            "sessionId": "s1",
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    {"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"},
                    {"modelId": "gemini-4-neon-xhigh", "name": "Gemini 4 Neon (XHigh)"},
                    {"modelId": "gemini-4-neon-medium", "name": "Gemini 4 Neon (Medium)"},
                    {"modelId": "gemini-4-neon-low", "name": "Gemini 4 Neon (Low)"},
                    {"modelId": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
                    {"modelId": "gemini-3.8-flash-high", "name": "Gemini 3.8 Flash (High)"},
                    {"modelId": "gemini-3.8-flash-medium", "name": "Gemini 3.8 Flash (Medium)"},
                    {"modelId": "gemini-3.8-flash-low", "name": "Gemini 3.8 Flash (Low)"}
                ]
            },
            "configOptions": [
                {
                    "id": "model",
                    "currentValue": "gemini-4-neon",
                    "options": [
                        {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                        {"value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
                        {"value": "gemini-3.8-flash", "name": "Gemini 3.8 Flash"}
                    ]
                },
                {
                    "id": "thought_level",
                    "currentValue": "high",
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "medium", "name": "Medium"},
                        {"value": "high", "name": "High"},
                        {"value": "xhigh", "name": "Extra"}
                    ]
                }
            ]
        });

        let models = parse_acp_models(&result);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert_eq!(models[0].label, "Gemini 4 Neon");
        assert!(models[0].default);
        assert_eq!(
            models[0].effort_levels,
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(models[0].default_effort.as_deref(), Some("high"));

        assert_eq!(models[1].id, "gemini-pro-orchestrator-neon");
        assert!(!models[1].default);
        assert!(models[1].effort_levels.is_empty());

        assert_eq!(models[2].id, "gemini-3.8-flash");
        assert_eq!(models[2].effort_levels, vec!["low", "medium", "high"]);
        assert_eq!(models[2].default_effort, None);
    }

    #[test]
    fn translate_update_maps_text_thoughts_tools_usage_and_plans() {
        let mut st = TranslateState {
            current_model: Some("gemini-3.8-flash".into()),
            ..Default::default()
        };

        let (u1, _) = translate_update(
            &json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking"}}),
            &mut st,
            false,
        );
        assert!(matches!(
            u1.as_slice(),
            [AgentUpdate::Busy, AgentUpdate::Reasoning { text, .. }] if text == "thinking"
        ));

        let (u2, _) = translate_update(
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call_1",
                "name": "run_command",
                "status": "in_progress",
                "rawInput": {"CommandLine": "echo hi"}
            }),
            &mut st,
            false,
        );
        assert!(matches!(
            u2.as_slice(),
            [AgentUpdate::Busy, AgentUpdate::ToolUse { id, name, .. }] if id == "call_1" && name == "run_command"
        ));

        // Duplicate `pending` update does not re-emit ToolUse.
        let (u3, _) = translate_update(
            &json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call_1",
                "name": "run_command",
                "status": "pending",
                "rawInput": {"CommandLine": "echo hi"}
            }),
            &mut st,
            false,
        );
        assert_eq!(u3, vec![AgentUpdate::Busy]);

        let (u4, _) = translate_update(
            &json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call_1",
                "status": "completed",
                "rawOutput": {"output": "hi\n"}
            }),
            &mut st,
            false,
        );
        assert!(matches!(
            u4.as_slice(),
            [AgentUpdate::Busy, AgentUpdate::ToolResult { tool_use_id, content, is_error: false }]
            if tool_use_id == "call_1" && content == "hi\n"
        ));

        let (u5, _) = translate_update(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Done!"}}),
            &mut st,
            false,
        );
        assert_eq!(
            u5,
            vec![
                AgentUpdate::Busy,
                AgentUpdate::AssistantText("Done!".into())
            ]
        );

        let (u6, _) = translate_update(
            &json!({"sessionUpdate": "usage_update", "used": 14352, "size": 1048576}),
            &mut st,
            false,
        );
        assert!(matches!(
            u6.as_slice(),
            [AgentUpdate::Usage {
                context_tokens: Some(14352),
                context_window: Some(1048576),
                ..
            }]
        ));

        let (u7, _) = translate_update(
            &json!({"sessionUpdate": "plan", "entries": [
                {"content": "Step 1", "status": "completed"},
                {"content": "Step 2", "status": "in_progress"}
            ]}),
            &mut st,
            false,
        );
        assert!(matches!(
            u7.as_slice(),
            [AgentUpdate::Plan(plan)] if plan.steps.len() == 2 && plan.steps[0].status == PlanStatus::Completed
        ));
    }

    #[test]
    fn replay_completed_tool_call_emits_both_use_and_result() {
        let mut st = TranslateState::default();
        let (u, _) = translate_update(
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call_replay",
                "name": "run_command",
                "status": "completed",
                "rawInput": {"CommandLine": "ls"},
                "rawOutput": {"output": "a.rs"}
            }),
            &mut st,
            true,
        );
        assert!(matches!(
            u.as_slice(),
            [
                AgentUpdate::ToolUse { id, .. },
                AgentUpdate::ToolResult { tool_use_id, content, is_error: false }
            ] if id == "call_replay" && tool_use_id == "call_replay" && content == "a.rs"
        ));
    }

    #[test]
    fn permission_request_maps_allow_always_and_outcomes() {
        let perm = parse_permission_request(
            json!("1"),
            &json!({
                "sessionId": "s1",
                "toolCall": {
                    "toolCallId": "c1",
                    "name": "run_command",
                    "title": "echo hi",
                    "rawInput": {"CommandLine": "echo hi"}
                },
                "options": [
                    {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "always", "name": "Always allow echo", "kind": "allow_always"},
                    {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
                ]
            }),
        );
        assert_eq!(perm.pending_id, "1");
        assert_eq!(perm.tool.as_deref(), Some("run_command"));
        assert_eq!(perm.raw["always_options"][0]["id"], "1:0");
        assert_eq!(perm.raw["always_options"][0]["label"], "Always allow echo");

        assert_eq!(
            permission_outcome(&perm, &ManagedDecision::from(true)),
            json!({"outcome": "selected", "optionId": "allow"})
        );
        assert_eq!(
            permission_outcome(
                &perm,
                &ManagedDecision {
                    approve: true,
                    always_option: Some("1:0".into()),
                    ..Default::default()
                }
            ),
            json!({"outcome": "selected", "optionId": "always"})
        );
        assert_eq!(
            permission_outcome(&perm, &ManagedDecision::from(false)),
            json!({"outcome": "selected", "optionId": "deny"})
        );
    }

    #[test]
    fn prompt_usage_folds_thought_tokens_into_output() {
        let upd = extract_prompt_usage(
            &json!({
                "stopReason": "end_turn",
                "usage": {
                    "inputTokens": 15893,
                    "outputTokens": 207,
                    "cachedReadTokens": 11500,
                    "thoughtTokens": 150
                }
            }),
            Some("gemini-3.8-flash"),
        )
        .unwrap();
        assert_eq!(
            upd,
            AgentUpdate::Usage {
                model: Some("gemini-3.8-flash".into()),
                input_tokens: Some(15893),
                output_tokens: Some(357),
                cached_input_tokens: Some(11500),
                cost_usd: None,
                context_tokens: None,
                context_window: None,
            }
        );
    }

    #[test]
    fn permission_mode_mappings_and_compound_split() {
        assert_eq!(
            map_permission_mode("default"),
            Some(("default", false, "default"))
        );
        assert_eq!(
            map_permission_mode("acceptEdits"),
            Some(("accept-edits", false, "acceptEdits"))
        );
        assert_eq!(
            map_permission_mode("accept-edits"),
            Some(("accept-edits", false, "acceptEdits"))
        );
        assert_eq!(map_permission_mode("auto"), Some(("auto", false, "auto")));
        assert_eq!(map_permission_mode("plan"), Some(("plan", false, "plan")));
        assert_eq!(
            map_permission_mode("bypassPermissions"),
            Some(("auto", true, "bypassPermissions"))
        );
        assert_eq!(observed_mode_from_acp("accept-edits", false), "acceptEdits");
        assert_eq!(observed_mode_from_acp("auto", true), "bypassPermissions");
        assert_eq!(observed_mode_from_acp("plan", true), "plan");
        assert_eq!(
            split_compound_model("gemini-4-neon-xhigh"),
            Some(("gemini-4-neon", "xhigh"))
        );
        assert_eq!(split_compound_model("gemini-pro-orchestrator-neon"), None);
    }

    #[test]
    fn translate_update_extracts_slash_commands_title_and_tracks_context_tokens() {
        let mut st = TranslateState::default();
        let (u1, m1) = translate_update(
            &json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    {"name": "compact", "description": "Compact context"},
                    {"name": "goal", "description": "Run until done"}
                ]
            }),
            &mut st,
            false,
        );
        assert!(u1.is_empty());
        let cmds = m1.slash_commands.expect("slash commands");
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].insert, "/compact");

        let (u2, m2) = translate_update(
            &json!({"sessionUpdate": "session_info_update", "title": "Fix Parity Gaps"}),
            &mut st,
            false,
        );
        assert!(u2.is_empty());
        assert_eq!(m2.title.as_deref(), Some("Fix Parity Gaps"));

        let (_, _) = translate_update(
            &json!({"sessionUpdate": "usage_update", "used": 24500, "size": 1048576}),
            &mut st,
            false,
        );
        assert_eq!(st.last_context_tokens, Some(24500));
    }

    #[test]
    fn prepare_skill_add_dir_writes_valid_agents_skills_json() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(prepare_skill_add_dir_in(tmp.path(), &[]).is_none());
        let dir = prepare_skill_add_dir_in(
            tmp.path(),
            &[
                r"C:\Users\test\.workspacer\agent-skills\v1\workspacer\skills".into(),
                r"C:\Users\test\.workspacer\agent-skills\v1\workspacer\skills".into(),
            ],
        )
        .unwrap();
        let raw = std::fs::read_to_string(dir.join(".agents").join("skills.json")).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            v,
            json!({
                "entries": [
                    { "path": "C:/Users/test/.workspacer/agent-skills/v1/workspacer/skills" }
                ]
            })
        );
    }
}
