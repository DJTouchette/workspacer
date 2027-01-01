//! The live driver: argv and settings, the `run_session` loop, live
//! controls and switches, elicitation parking and `handle_line`.

use crate::agent_shim::{AgentProcess, EngineRecord, Record, Stream};
use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use super::*;
use crate::providers::elicitation::{self, FormError};
use crate::providers::{apply_updates, note_user_send, AgentUpdate, UsageAcc};
use crate::session::background_tasks;
use crate::session::conversation::{
    record_id, ApiErrorMarking, ClaudeFile, ConversationItem, FileReader, Step, TaskFold,
};
use crate::session::evidence::SessionUse;
use crate::session::inventory::enrich_inventory;
use crate::session::state::{Pending, SessionMode};
use crate::session::store::{
    ConfirmedModelSwitch, Delivery, ManagedAnswer, ManagedPermissionSwitch, ManagedPrompt,
    ManagedSessionControl, ManagedTaskControl, ManagedTaskStop, MessageSender,
    SessionControlAction,
};
use crate::session::unsent;
use crate::session::{ConversationStore, SessionStore};

/// One caller waiting on a live switch that may take more than one control
/// request (model AND effort): resolves once every request answered, with
/// the first refusal if any.
#[derive(Debug, Clone)]
pub(super) struct SwitchAck(Arc<std::sync::Mutex<SwitchAckState>>);

#[derive(Debug)]
pub(super) struct SwitchAckState {
    pub(super) remaining: usize,
    pub(super) error: Option<String>,
    pub(super) reply: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
}

impl SwitchAck {
    pub(super) fn new(
        requests: usize,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    ) -> Self {
        let ack = Self(Arc::new(std::sync::Mutex::new(SwitchAckState {
            remaining: requests,
            error: None,
            reply: Some(reply),
        })));
        if requests == 0 {
            ack.settle(None);
        }
        ack
    }

    pub(super) fn settle(&self, error: Option<String>) {
        let mut state = self.0.lock().unwrap();
        state.remaining = state.remaining.saturating_sub(1);
        if state.error.is_none() {
            state.error = error;
        }
        if state.remaining == 0 {
            if let Some(reply) = state.reply.take() {
                let _ = reply.send(state.error.take().map_or(Ok(()), Err));
            }
        }
    }
}

/// Tests only: hold one session's resume seed until released, so a test can
/// look at a CLI that is up while its history is still being read.
#[cfg(test)]
pub(super) mod seed_hold {
    use std::collections::HashMap;
    use std::sync::{Arc, LazyLock, Mutex};
    use tokio::sync::Semaphore;

    static HELD: LazyLock<Mutex<HashMap<String, Arc<Semaphore>>>> = LazyLock::new(Default::default);

    /// Hold `session`'s seed; add a permit to the returned gate to let it run.
    pub fn hold(session: &str) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        HELD.lock()
            .unwrap()
            .insert(session.to_owned(), gate.clone());
        gate
    }

    pub(super) async fn wait(session: &str) {
        let gate = HELD.lock().unwrap().remove(session);
        if let Some(gate) = gate {
            let _ = gate.acquire().await;
        }
    }
}

// ── Live driver ──────────────────────────────────────────────────────────────

/// Spawn and drive a stream-transport Claude session in the background.
/// Returns immediately; the session id is already registered in `store` (with
/// `transport: Stream`) by the caller.
pub fn spawn_session(store: SessionStore, conv: ConversationStore, cfg: SpawnConfig) {
    let generation = store.claim_generation(&cfg.session_id);
    tokio::spawn(async move {
        let session_id = cfg.session_id.clone();
        // A resume's task state is read, by a walk of the whole transcript,
        // while its CLI boots: the process start is the long pole. The driver
        // still starts only once both are done, so the task fold is whole
        // before the first frame is read.
        let seed = cfg.resume.is_some().then(|| {
            let (store, conv, session_id) = (store.clone(), conv.clone(), session_id.clone());
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                #[cfg(test)]
                seed_hold::wait(&session_id).await;
                let tasks = resumed_tasks(&store, &conv, &session_id).await;
                tracing::info!(session = %session_id, provider = "claude", stage = "tasks_seeded",
                    elapsed_ms = started.elapsed().as_millis() as u64, "spawn-timing");
                tasks
            })
        });
        // Recorded beside the shim: a later engine adds the journal's count of
        // this life to it (see `count_use`).
        let before = store.session_use(&session_id);
        let startup_started = std::time::Instant::now();
        // A CLI pre-warmed for exactly this launch is already running; it
        // was claimed by the spawn request that led here (see `warm`).
        let (spawned, startup) = match store.warm.adopt(&cfg, &before).await {
            Some(adopted) => {
                tracing::info!(session = %session_id, provider = "claude", stage = "prewarm_adopted",
                    warm_age_ms = adopted.started.elapsed().as_millis() as u64, "spawn-timing");
                (
                    Ok(adopted.process),
                    Startup {
                        started: adopted.started,
                        prewarmed: true,
                    },
                )
            }
            None => (spawn_cli(&cfg, &before).await, startup_started.into()),
        };
        let tasks = match seed {
            Some(seed) => seed.await.unwrap_or_default(),
            None => TaskFold::default(),
        };
        let result = match spawned {
            Ok(group) => drive(&store, &conv, &cfg, group, tasks, None, startup).await,
            Err(err) => Err(err),
        };
        if let Err(err) = &result {
            tracing::warn!(?err, session = %session_id, "claude stream session ended with error");
        }
        if let Some(how) = result.as_ref().ok().and_then(|ended| ended.how.clone()) {
            store.note_exit(&session_id, generation, how);
        }
        note_failed_start(&store, &cfg, generation, result).await;
        if store.owns_generation(&session_id, generation) {
            unsent::settle(&store, &conv, &session_id).await;
        }
        // Child gone → a Stopped, resumable row (same lifecycle as PTY spawns).
        // Both drops belong to this lifetime or to neither. Forgetting the
        // conversation unconditionally was the hole left beside the guarded
        // teardown: for a driver-fed provider there is no transcript to rebuild
        // from, so a superseded exit erased the successor's visible history for
        // good.
        if store.deregister_managed(&session_id, generation) {
            conv.forget(&session_id);
        }
    });
}

/// How a CLI's life ended.
#[derive(Debug, Default)]
pub(super) struct Ended {
    /// It wrote a frame: it got as far as running.
    spoke: bool,
    /// It was sent messages, and called no tool.
    only_prompted: bool,
    /// It exited by itself, and why: its last words, or how it exited.
    /// `None` when it was stopped.
    by_itself: Option<String>,
    /// The same without the CLI's words, for one that was running.
    how: Option<String>,
}

/// Say of a new conversation's CLI that exited by itself (or could not be
/// run) before writing any of it that the session never started. Only that:
/// one whose transcript is there, or may be somewhere not known, began.
async fn note_failed_start(
    store: &SessionStore,
    cfg: &SpawnConfig,
    generation: u64,
    result: anyhow::Result<Ended>,
) {
    use crate::session::evidence::{look, Trace};
    // A copy from outside is new, whatever it resumes: what failed is making
    // it. Any other fork must not start anew, without its history.
    if cfg.resume.is_some() && !(cfg.fork_session && cfg.outside.is_some()) {
        return;
    }
    let (spoke, why) = match result {
        Err(err) => (
            false,
            crate::session::provider_status::clip(&format!("{err:#}")),
        ),
        // Up, and never sent anything: it ended unused, as any other.
        Ok(ended) if ended.spoke && !ended.only_prompted => return,
        Ok(Ended {
            spoke,
            by_itself: Some(why),
            ..
        }) => (spoke, why),
        Ok(_) => return,
    };
    let Some(state) = store.native_get(&cfg.session_id) else {
        return;
    };
    let trace = tokio::task::spawn_blocking(move || look(&[state]).pop()).await;
    match trace {
        Ok(Some(Trace::Absent)) => {}
        Ok(Some(Trace::Unsure)) if !spoke => {}
        _ => return,
    }
    tracing::warn!(session = %cfg.session_id, %why, "claude stream session never started");
    let why = if cfg.outside.is_some() && cannot_copy(&why) {
        "This version of Claude Code cannot continue a copy of a conversation. \
         Update Claude Code, then try again. The original was not changed."
            .into()
    } else {
        why
    };
    store.note_start_failed(&cfg.session_id, generation, why);
}

/// Whether a CLI's refusal names an option only a copy needs: it is too old.
fn cannot_copy(why: &str) -> bool {
    ["--fork-session", "--session-id"]
        .iter()
        .any(|flag| why.contains(flag))
}

/// Most stderr lines kept to explain a CLI that fails to start.
const LAST_WORDS: usize = 20;

/// What `lines`, the end of a CLI's stderr, say of why it exited: the last
/// that names an error, else the last.
fn last_words(lines: &VecDeque<String>) -> Option<String> {
    let error = |line: &&String| line.to_ascii_lowercase().contains("error");
    let line = lines.iter().rev().find(error).or(lines.back())?;
    Some(crate::session::provider_status::clip(line))
}

/// The task-tool state of the lives before this one, from the transcript, for
/// the live fold to continue (see
/// [`crate::session::conversation::replay_transcript_plan`]), with the row's
/// plan restored from it: each driver life starts its fold empty. What was said
/// then is in the session's saved chat already.
pub(super) async fn resumed_tasks(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
) -> TaskFold {
    let Some(state) = store.get(session_id) else {
        return TaskFold::default();
    };
    let path = match state.transcript_path.clone() {
        Some(path) => Some(path),
        None => crate::session::claude_subagents::discover_parent(&state).await,
    };
    let Some(path) = path else {
        return TaskFold::default();
    };
    match crate::session::conversation::replay_transcript_plan(&path).await {
        Ok((tasks, plan)) => {
            if let Some(plan) = plan {
                let current = store.get(session_id).and_then(|s| s.plan);
                if current.as_ref().map(|p| &p.steps) != Some(&plan.steps) {
                    // The chat has it from when it was made.
                    store.set_plan(&conv.silent(session_id), session_id, plan);
                }
            }
            tasks
        }
        Err(err) => {
            tracing::debug!(?err, session = %session_id, "resume task seed skipped");
            TaskFold::default()
        }
    }
}

/// The exact headless argv, per the verified contract. `--verbose` is required
/// for stream-json output in print mode; `--permission-prompt-tool stdio`
/// routes approvals to us as `can_use_tool` control requests.
/// The first CLI known to accept `--thinking-display <summarized|omitted>`
/// (a hidden option; present in the 2.1.221 bundle, the oldest checked).
pub(super) const THINKING_DISPLAY_MIN_VERSION: (u32, u32, u32) = (2, 1, 221);

/// `--thinking-display summarized` when the CLI is known to take it and no one
/// already chose: not the spawn's own extra args (`--thinking-display`, or
/// `--thinking disabled`), not a `showThinkingSummaries` setting. Current
/// models default to an OMITTED display, whose thinking blocks carry no text
/// (observed live on 2.1.299), so without this reasoning items never fill;
/// with it, the same CLI streams summarized `thinking_delta` text (verified
/// live, Haiku 5.5). An unknown or older version gets nothing: an unknown
/// flag would stop the CLI from starting.
pub(super) fn thinking_display_args(
    version: Option<(u32, u32, u32)>,
    extra_args: &[String],
    settings_choose: bool,
) -> Vec<String> {
    let chosen = extra_args.iter().any(|a| {
        a == "--thinking-display"
            || a.starts_with("--thinking-display=")
            || a.starts_with("--thinking=disabled")
    }) || extra_args
        .windows(2)
        .any(|w| w[0] == "--thinking" && w[1] == "disabled");
    if chosen || settings_choose || version.is_none_or(|v| v < THINKING_DISPLAY_MIN_VERSION) {
        return Vec::new();
    }
    vec!["--thinking-display".into(), "summarized".into()]
}

/// Where the OS keeps Claude Code's managed (policy) settings.
pub(crate) fn managed_settings_path() -> std::path::PathBuf {
    if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode/managed-settings.json".into()
    } else if cfg!(windows) {
        r"C:\Program Files\ClaudeCode\managed-settings.json".into()
    } else {
        "/etc/claude-code/managed-settings.json".into()
    }
}

/// Whether any settings source the CLI reads for this session sets
/// `showThinkingSummaries` (either way): the user's config root
/// (`CLAUDE_CONFIG_DIR` from the spawn env or the daemon's, else
/// `~/.claude`), the project's `.claude/settings{,.local}.json`, a
/// `--settings <file | json>` in the spawn's extra args (a profile), and the
/// OS managed-settings file.
pub(super) fn settings_choose_thinking_display(
    cwd: &str,
    spawn_env: &HashMap<String, String>,
    extra_args: &[String],
) -> bool {
    let names = |v: &Value| v.get("showThinkingSummaries").is_some();
    let file_names = |path: &std::path::Path| {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|v| names(&v))
    };
    let inline = extra_args
        .iter()
        .enumerate()
        .filter_map(|(i, arg)| match arg.strip_prefix("--settings=") {
            Some(value) => Some(value),
            None => (arg == "--settings")
                .then(|| extra_args.get(i + 1).map(String::as_str))
                .flatten(),
        })
        .any(|value| match serde_json::from_str::<Value>(value) {
            Ok(json) => names(&json),
            Err(_) => file_names(&std::path::Path::new(cwd).join(value)),
        });
    let root = spawn_env
        .get("CLAUDE_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from))
        .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join(".claude")));
    let project = std::path::Path::new(cwd).join(".claude");
    inline
        || root
            .map(|r| r.join("settings.json"))
            .into_iter()
            .chain([
                project.join("settings.json"),
                project.join("settings.local.json"),
                managed_settings_path(),
            ])
            .any(|path| file_names(&path))
}

pub(super) fn build_argv(cfg: &SpawnConfig) -> Vec<String> {
    let mut argv: Vec<String> = [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        // Re-emit our user messages on stdout (`isReplay: true`, carrying the
        // uuid we stamped). The `user` arm of `translate` only reads tool
        // results, so a replayed text frame renders nothing twice; what it
        // buys is the CLI's acknowledgement of each message's uuid, the id
        // `rewind_files` takes.
        "--replay-user-messages",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match &cfg.resume {
        // A fork resumes the prior conversation into a NEW session, which we
        // pin to our row id (`--session-id` with `--resume --fork-session`,
        // CLI ≥ 2.0.x) so hooks and the transcript filename agree with the
        // row. `--resume-session-at` keeps only the source's chain up to and
        // including that entry (print mode only, which this is).
        Some(prior) if cfg.fork_session => {
            argv.extend([
                "--resume".into(),
                prior.clone(),
                "--fork-session".into(),
                "--session-id".into(),
                cfg.session_id.clone(),
            ]);
            if let Some(at) = &cfg.resume_at {
                argv.extend(["--resume-session-at".into(), at.clone()]);
            }
        }
        // Resuming reopens the prior conversation; the CLI keeps its id.
        Some(prior) => argv.extend(["--resume".into(), prior.clone()]),
        // Fresh session: pin our row id as claude's own session id, so the
        // hook ids and the transcript filename all agree with no aliasing.
        None => argv.extend(["--session-id".into(), cfg.session_id.clone()]),
    }
    if let Some(model) = &cfg.model {
        argv.extend(["--model".into(), model.clone()]);
    }
    if let Some(effort) = &cfg.effort {
        argv.extend(["--effort".into(), effort.clone()]);
    }
    if let Some(mode) = &cfg.permission_mode {
        argv.extend(["--permission-mode".into(), mode.clone()]);
    }
    if cfg.yolo {
        argv.push("--dangerously-skip-permissions".into());
    }
    // Register the workspacer MCP facade (supervisors) as an inline config.
    if let Some(mcp_url) = &cfg.facade.mcp_url {
        let config = json!({ "mcpServers": { "workspacer": { "type": "http", "url": mcp_url } } });
        argv.extend(["--mcp-config".into(), config.to_string()]);
    }
    argv.extend(with_system_prompt(
        &cfg.extra_args,
        cfg.facade.instructions.as_deref(),
    ));
    argv
}

/// The caller's extra args with the launch's role instructions folded into
/// Claude's system prompt (`--append-system-prompt`).
///
/// Claude has a system-prompt channel, so its instructions never ride the
/// first user message the way the providers without one need (see
/// [`crate::providers::adapter::ProviderAdapter::prepends_instructions`]).
/// Prepending them put Workspacer's private preamble into the CLI's own
/// transcript as the user's first message, which is what a restored
/// conversation then showed, and the hub already delivers the same text
/// through this flag, so the agent read it twice.
///
/// The CLI keeps one `--append-system-prompt`, so every fragment the args
/// already carry is kept, in order, and the instructions join them last
/// (unless a fragment already holds them, as it does when an older hub sent
/// the same text both ways). Without instructions the args pass verbatim.
pub(super) fn with_system_prompt(extra_args: &[String], instructions: Option<&str>) -> Vec<String> {
    let Some(instructions) = instructions.filter(|text| !text.trim().is_empty()) else {
        return extra_args.to_vec();
    };
    let mut args = Vec::with_capacity(extra_args.len() + 2);
    let mut prompts: Vec<&str> = Vec::new();
    let mut rest = extra_args.iter().peekable();
    while let Some(arg) = rest.next() {
        if arg == "--append-system-prompt" {
            // A valueless flag must not swallow the next one (the hub's
            // `compose_instructions` drops it the same way).
            if let Some(value) = rest.next_if(|next| !next.starts_with("--")) {
                prompts.push(value);
            }
        } else if let Some(value) = arg.strip_prefix("--append-system-prompt=") {
            if !value.is_empty() {
                prompts.push(value);
            }
        } else {
            args.push(arg.clone());
        }
    }
    if !prompts.iter().any(|prompt| prompt.contains(instructions)) {
        prompts.push(instructions);
    }
    args.extend(["--append-system-prompt".into(), prompts.join("\n\n")]);
    args
}

/// The flag a launch carries when the hub's `sessions.promptSuggestions` is on
/// (`--prompt-suggestions true`, always as two arguments).
pub(super) const PROMPT_SUGGESTIONS: &str = "--prompt-suggestions";

/// The first CLI whose suggestions cost what they should: before it, one
/// answered with a tool call made extra API requests (CLI changelog).
const PROMPT_SUGGESTIONS_MIN_VERSION: (u32, u32, u32) = (2, 1, 321);

/// Take [`PROMPT_SUGGESTIONS`] out of `argv` for a CLI that is too old for it,
/// or whose version is unknown: one that does not know the flag would refuse
/// to start.
pub(super) fn drop_unsupported_suggestions(
    version: Option<(u32, u32, u32)>,
    argv: &mut Vec<String>,
) {
    if version.is_none_or(|v| v < PROMPT_SUGGESTIONS_MIN_VERSION) {
        *argv = without_suggestions(argv);
    }
}

/// `argv` without [`PROMPT_SUGGESTIONS`] and its value.
pub(super) fn without_suggestions(argv: &[String]) -> Vec<String> {
    let mut kept = Vec::with_capacity(argv.len());
    let mut args = argv.iter().peekable();
    while let Some(arg) = args.next() {
        if arg == PROMPT_SUGGESTIONS {
            let _ = args.next_if(|value| !value.starts_with("--"));
        } else {
            kept.push(arg.clone());
        }
    }
    kept
}

/// Splice version-gated flags in right after `build_argv`'s fixed head (it
/// ends with `--replay-user-messages`), ahead of `--resume`, the model flags
/// and the caller's extra args.
pub(super) fn insert_after_fixed_head(argv: &mut Vec<String>, flags: Vec<String>) {
    let at = argv
        .iter()
        .position(|a| a == "--replay-user-messages")
        .map_or(argv.len(), |i| i + 1);
    argv.splice(at..at, flags);
}

/// The `first_reply` spawn-timing span of one driver life: from the first
/// message written to the CLI to the first assistant output it draws.
#[derive(Default)]
pub(super) struct FirstReply {
    sent: Option<std::time::Instant>,
    done: bool,
}

impl FirstReply {
    pub(super) fn sent(&mut self) {
        if !self.done && self.sent.is_none() {
            self.sent = Some(std::time::Instant::now());
        }
    }

    /// Logs once, at the first `stream_event` or `assistant` frame after the
    /// first message. Returns whether this frame closed the span.
    pub(super) fn observe(&mut self, frame: &Value, session_id: &str, prewarmed: bool) -> bool {
        let Some(sent) = self.sent else {
            return false;
        };
        if !matches!(
            frame.get("type").and_then(Value::as_str),
            Some("stream_event" | "assistant")
        ) {
            return false;
        }
        self.sent = None;
        self.done = true;
        tracing::info!(session = %session_id, provider = "claude", stage = "first_reply",
            elapsed_ms = sent.elapsed().as_millis() as u64, prewarmed, "spawn-timing");
        true
    }
}

/// Start the CLI for `cfg`: version-gated flags, environment, and its own
/// process group (under an agent shim when shims are on).
async fn spawn_cli(cfg: &SpawnConfig, before: &SessionUse) -> anyhow::Result<AgentProcess> {
    spawn_cli_as(cfg, Some(shim_record(cfg, before))).await
}

/// [`spawn_cli`] under a shim recording `record` (when shims are on), or
/// with `None` never under a shim. A pre-warm (see [`super::warm`]) passes
/// its own record ([`prewarm_record`]), so it runs under a shim exactly as
/// the cold resume it stands in for would, but marked as not yet adopted.
pub(super) async fn spawn_cli_as(
    cfg: &SpawnConfig,
    record: Option<EngineRecord>,
) -> anyhow::Result<AgentProcess> {
    let mut argv = build_argv(cfg);
    // ONE `--version` probe per spawn (`cli_version`: cached per resolved
    // binary, negative-cached, single-flight) decides every version-gated
    // flag. Gated flags go right after the fixed head, found by name, so
    // they never land after a variadic option in the caller's extra args.
    let version = cli_version(&cfg.bin, &cfg.cwd, &cfg.env).await;
    // Hooks an earlier version merged into this account's settings would fire
    // for this session too, a process per hook; the stream needs none of them.
    let env = cfg.env.clone();
    let _ = tokio::task::spawn_blocking(move || crate::daemon::init::strip_legacy_for(&env)).await;
    drop_unsupported_suggestions(version, &mut argv);
    let settings_choose = settings_choose_thinking_display(&cfg.cwd, &cfg.env, &cfg.extra_args);
    let mut gated = thinking_display_args(version, &cfg.extra_args, settings_choose);
    // Hook lifecycle frames feed the row's `active_hooks` (see
    // `claude_status`); an older CLI would refuse the unknown flag.
    gated.extend(crate::providers::claude_status::hook_events_args(
        version, &argv,
    ));
    insert_after_fixed_head(&mut argv, gated);
    // The CLI leads its own process group (see `ProviderGroup`): its MCP
    // servers and background shells go down with it instead of being
    // orphaned, and it cannot outlive the app.
    let mut command = Command::new(&cfg.bin);
    command.args(&argv).envs(&cfg.env);
    if let Some((key, value)) = todo_tools_env(&cfg.env, std::env::var_os(TODO_TOOLS_ENV)) {
        command.env(key, value);
    }
    if let Some((key, value)) =
        file_checkpointing_env(&cfg.env, std::env::var_os(FILE_CHECKPOINTING_ENV))
    {
        command.env(key, value);
    }
    command
        .current_dir(&cfg.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window();
    // Under an agent shim when shims are on, so the CLI survives this engine
    // restarting (see `crate::agent_shim`); otherwise directly.
    AgentProcess::spawn(&mut command, record.as_ref())
        .await
        .with_context(|| format!("spawning `{} {}`", cfg.bin, argv.join(" ")))
}

/// What a later engine needs to drive this session's CLI again: its launch
/// configuration, recorded beside the shim (see [`reattach_session`]), and
/// what the session had been used for `before` this life.
pub(super) fn shim_record(cfg: &SpawnConfig, before: &SessionUse) -> EngineRecord {
    let mut config = serde_json::to_value(cfg).unwrap_or(Value::Null);
    if let Some(config) = config.as_object_mut() {
        config.insert(
            USE_BEFORE.into(),
            json!([before.prompts, before.tool_calls]),
        );
    }
    EngineRecord {
        session_id: cfg.session_id.clone(),
        provider: "claude".into(),
        transport: "stream".into(),
        config,
    }
}

/// The key of a shim record's `[prompts, tool calls]` before its life.
const USE_BEFORE: &str = "use_before";

/// The use a shim record says came before its life; nothing for a record an
/// older engine wrote (it counted nothing, so its row's count is no lower
/// than the journal's).
pub(super) fn recorded_use(config: &Value) -> SessionUse {
    let count = |i: usize| config[USE_BEFORE][i].as_u64().unwrap_or(0);
    SessionUse {
        prompts: count(0),
        tool_calls: count(1),
        first_prompt: None,
    }
}

/// [`shim_record`] for a pre-warm no spawn has adopted yet: a later engine
/// kills it rather than reattaching it, and its shim kills it if its engine
/// goes (see [`crate::agent_shim::PREWARM_SUFFIX`]).
pub(super) fn prewarm_record(cfg: &SpawnConfig) -> EngineRecord {
    let mut record = shim_record(cfg, &SessionUse::default());
    record.transport.push_str(crate::agent_shim::PREWARM_SUFFIX);
    record
}

/// A reattached shim's journal, and who waits for it to be replayed.
pub(super) struct Reattach {
    pub(super) records: Vec<Record>,
    pub(super) replayed: Option<tokio::sync::oneshot::Sender<()>>,
    /// The shim reported a write to the CLI's stdin missing from `records`
    /// (see [`crate::agent_shim::AgentProcess::stdin_unjournaled`]): a
    /// journal without the handshake then does not prove it was never sent.
    pub(super) stdin_unjournaled: bool,
    /// What the session was used for before this CLI's life.
    pub(super) before: SessionUse,
}

/// The driver loop, for a CLI this engine just spawned or one it reattached
/// to (`reattach`: rebuild the loop's state from the journal first).
pub(super) async fn drive(
    store: &SessionStore,
    conv: &ConversationStore,
    cfg: &SpawnConfig,
    mut group: AgentProcess,
    seeded_tasks: TaskFold,
    reattach: Option<Reattach>,
    startup: Startup,
) -> anyhow::Result<Ended> {
    let session_id = cfg.session_id.clone();
    let conv = &conv.from_source(&session_id, &group.life());
    let mut ended = Ended {
        // A CLI taken back spoke to the engine before this one.
        spoke: reattach.is_some(),
        ..Ended::default()
    };
    let mut by_itself = false;
    let io = group.take_io().context("claude stream: no pipes")?;
    let mut stdin = io.stdin;
    let mut lines = BufReader::new(io.stdout).lines();

    // Surface the CLI's stderr in the daemon log — it's the only place launch
    // failures (bad flag, auth) explain themselves. The end of it is kept for
    // a CLI that fails to start.
    let said = Arc::new(std::sync::Mutex::new(VecDeque::new()));
    let stderr_read = io.stderr.map(|stderr| {
        let (sid, said) = (session_id.clone(), said.clone());
        tokio::spawn(async move {
            let mut err_lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = err_lines.next_line().await {
                tracing::debug!(session = %sid, line = %line, "claude stream stderr");
                let line: String = line.chars().filter(|c| !c.is_control()).collect();
                if !line.trim().is_empty() {
                    let mut said = said.lock().unwrap();
                    said.push_back(line.trim().to_owned());
                    if said.len() > LAST_WORDS {
                        said.pop_front();
                    }
                }
            }
        })
    });

    // Serialize all stdin writes through one task that owns the pipe, so the
    // several send sites (prompts, control responses, control requests) never
    // contend for the writer. Dropping `out_tx` (on return) closes stdin,
    // which is also how the CLI is told to wind down.
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        while let Some(v) = out_rx.recv().await {
            let mut line = v.to_string();
            line.push('\n');
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = stdin.flush().await;
        }
        let _ = stdin.shutdown().await;
    });

    let generation = store.spawn_generation(&session_id);
    let way = store.unsent().of(&session_id);
    let (stint, stint_before) = (group.stint(), group.stint_before());
    if reattach.is_none() {
        way.runs_as(stint.clone());
    }
    // What an earlier engine still had to send goes before what comes now.
    let mut left: VecDeque<ManagedPrompt> = VecDeque::new();
    // Store-facing channels: prompts, approvals, answers, model switches,
    // permission modes, interrupts.
    let (tx, mut rx) = mpsc::unbounded_channel::<ManagedPrompt>();
    store.register_managed_prompt(&session_id, tx);
    let (dtx, mut drx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
    store.register_managed_decision(&session_id, dtx);
    let (atx, mut arx) = mpsc::unbounded_channel::<ManagedAnswer>();
    store.register_managed_answer(&session_id, atx);
    let (mtx, mut mrx) = mpsc::unbounded_channel::<crate::session::ModelSwitch>();
    store.register_managed_model_switch(&session_id, mtx);
    // `/model` prefers this one: it answers only once the CLI confirmed.
    let (cmtx, mut cmrx) = mpsc::unbounded_channel::<ConfirmedModelSwitch>();
    store.register_managed_confirmed_model_switch(&session_id, cmtx);
    let (ptx, mut prx) = mpsc::unbounded_channel::<ManagedPermissionSwitch>();
    store.register_managed_permission_mode(&session_id, ptx);
    let (itx, mut irx) = mpsc::unbounded_channel::<()>();
    store.register_managed_interrupt(&session_id, itx);
    // Background-task control: the claude pid anchors every task-process
    // proof, and stops ride the CLI's own `stop_task` request — never a signal.
    let (sttx, mut strx) = mpsc::unbounded_channel::<ManagedTaskStop>();
    store.register_managed_task_control(
        &session_id,
        ManagedTaskControl {
            provider_pid: Some(group.id()),
            stop: sttx,
        },
    );
    // Conversation-history controls: `/compact` and `rewind_files`.
    let (sctx, mut scrx) = mpsc::unbounded_channel::<ManagedSessionControl>();
    store.register_managed_session_control(&session_id, sctx);
    // Auto-approve flag, live-switchable via the yolo half of
    // `/permission-mode`'s managed vocabulary as well as the structural
    // switch. A yolo *spawn* also bypasses at the source, but flipping this on
    // later auto-answers whatever `can_use_tool` still arrives.
    let yolo_live = Arc::new(AtomicBool::new(cfg.yolo));
    store.register_managed_yolo(&session_id, yolo_live.clone(), cfg.yolo);
    // Live status: MCP status/reconnect, fast mode, the receipt interrupt.
    let (status_tx, mut status_rx) =
        mpsc::unbounded_channel::<crate::session::provider_status::StatusControl>();
    store.register_managed_status_control(&session_id, status_tx);
    let mut live_status = crate::providers::claude_status::ClaudeStatus::default();
    let mut status_open = true;
    crate::providers::claude_status::reset(store, &session_id);

    // The SDK-parity handshake. The CLI tolerates traffic before the response
    // lands, so nothing blocks on it.
    let mut next_ctl: u64 = 0;
    let mut pending_controls: HashMap<String, PendingControl> = HashMap::new();
    // A reattached CLI was initialized by the engine that spawned it, if
    // that engine got as far as this loop: its journal says (below).
    if reattach.is_none() {
        send_control(
            &out_tx,
            &mut next_ctl,
            &mut pending_controls,
            json!({ "subtype": "initialize", "hooks": null }),
            PendingControl::Initialize(startup),
        );
    }

    let mut cur_mode = SessionMode::Input;
    // spawn-timing: this life's first message to the first assistant output
    // it draws, pre-warmed or cold (`startup.prewarmed`).
    let mut first_reply = FirstReply::default();
    let mut acc = UsageAcc::new();
    acc.seed_model(cfg.model.as_deref());
    // This life's use counts on from the lives before it. A reattached one's
    // journal holds the whole life, so its row's count, which has some of
    // that life in it already, is not the place to start.
    let before = reattach.as_ref().map(|r| r.before.clone());
    let mut totals = StreamTotals {
        tasks: seeded_tasks,
        used: UseTally::from(before.unwrap_or_else(|| store.session_use(&session_id)))
            .first_of(cfg.resume.is_none()),
        ..StreamTotals::default()
    };
    // Control requests awaiting the user — approvals, questions and MCP
    // elicitations — in ONE FIFO whose head is the card (see ParkedCanUse).
    let mut parked: VecDeque<ParkedCanUse> = VecDeque::new();
    // Whether an async Agent/Task SUBAGENT is running in the background. While
    // true, the parent's dispatch-turn `result` is held busy instead of idling
    // the session (the subagent is still working). Ambient background tasks
    // (`local_bash` shells etc.) never set this — they only feed the session's
    // wire-visible `background_tasks` count.
    let mut bg_tasks_active = false;
    // Whether a turn-closing `result`'s Idle was swallowed because a subagent
    // was still running — the drain frame owes it back (see handle_line).
    let mut idle_suppressed = false;
    // A resumed session reuses its row; a previous life's task count must not
    // survive into this one, and nothing that life launched is still running.
    store.set_background_tasks(&session_id, 0);
    store.update_background_task_list(&session_id, |tasks| {
        background_tasks::end_all(tasks, unix_ms())
    });

    if let Some(Reattach {
        records,
        replayed,
        stdin_unjournaled,
        before: _,
    }) = reattach
    {
        let started = std::time::Instant::now();
        let count = records.len();
        let mut held = HashSet::new();
        if !conv.goes_on() {
            let (conv, id) = (conv.clone(), session_id.clone());
            let reader = || -> Box<dyn FileReader> {
                Box::new(ClaudeFile::new(false, ApiErrorMarking::Driver))
            };
            let read = tokio::task::spawn_blocking(move || conv.records_held(&id, reader));
            held = read.await.unwrap_or_default();
        }
        let initialized = replay_journal(
            records,
            &held,
            store,
            conv,
            &session_id,
            &out_tx,
            &mut live_status,
            &mut cur_mode,
            &mut acc,
            &mut totals,
            &yolo_live,
            &mut parked,
            &mut pending_controls,
            &mut next_ctl,
            &mut bg_tasks_active,
            &mut idle_suppressed,
        );
        totals.used.catch_up(store.session_use(&session_id));
        crate::memory::release_soon();
        tracing::info!(
            session = %session_id,
            records = count,
            elapsed_ms = started.elapsed().as_millis() as u64,
            mode = ?cur_mode,
            parked = parked.len(),
            "claude stream: reattached and replayed the shim journal"
        );
        if !initialized && stdin_unjournaled {
            // The journal lost a write to the CLI, which may have been the
            // handshake: a second one could start a second session in it.
            tracing::warn!(session = %session_id, "claude stream: the reattached CLI's journal is missing a write to it; not initializing it again");
        } else if !initialized {
            // The engine that started this CLI stopped before its driver
            // sent the handshake: a resume starts its CLI while the history
            // is still being read, and an engine can shut down in between,
            // leaving the CLI under its shim having been told nothing.
            tracing::info!(session = %session_id, "claude stream: reattached to a CLI that was never initialized; initializing it");
            send_control(
                &out_tx,
                &mut next_ctl,
                &mut pending_controls,
                json!({ "subtype": "initialize", "hooks": null }),
                PendingControl::Initialize(startup),
            );
        }
        let mut doubted = Vec::new();
        for message in way.goes_on(stint, stint_before) {
            let id = &message.id;
            if totals.protocol.sent_by_us(id) {
                // The CLI may still have it queued.
                way.hand_over(id);
            } else if message.step == unsent::Step::Waiting || !stdin_unjournaled {
                left.push_back(ManagedPrompt {
                    text: message.text,
                    delivery: crate::session::Delivery::Steer,
                    sender: crate::session::MessageSender::Human,
                    uuid: Some(message.id),
                    images: Vec::new(),
                });
            } else {
                doubted.push(message);
            }
        }
        unsent::doubt(conv, &way, "Claude", &doubted).await;
        if let Some(replayed) = replayed {
            let _ = replayed.send(());
        }
    }

    let mut turns = crate::providers::yielding::Yielding::new();
    loop {
        turns.let_others().await;
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    conv.begin(Step::Said);
                    if let Some(value) = parsed(&line, &session_id) {
                        ended.spoke = true;
                        store.note_sign(&session_id);
                        first_reply.observe(&value, &session_id, startup.prewarmed);
                        if !live_status.observe(&value, store, conv, &session_id, &totals.protocol, &out_tx) {
                            handle_line(
                                &value, store, conv, &session_id, &out_tx,
                                &mut cur_mode, &mut acc, &mut totals,
                                &yolo_live, &mut parked,
                                &mut pending_controls, &mut bg_tasks_active, &mut idle_suppressed,
                            );
                        }
                    }
                    conv.end();
                }
                Ok(None) => {
                    // stdout EOF — child is exiting
                    by_itself = true;
                    break;
                }
                Err(err) => return Err(err.into()),
            },
            msg = next_prompt(&mut left, &mut rx) => match msg {
                Some(ManagedPrompt { text, delivery, sender, uuid, images }) => {
                    // The caller's uuid when it named one (so it can match
                    // this message's receipts), else a fresh one: the frame,
                    // the echo (when it carries one) and the uuid reported
                    // back to the hub are always this same value.
                    let uuid = uuid.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    let steering = mid_turn(cur_mode);
                    // One that an earlier engine had may be there already.
                    let is_shown = way.is_shown(conv, &uuid);
                    way.hand_over(&uuid);
                    conv.begin(Step::Sent);
                    if !is_shown {
                        conv.push(&session_id, vec![echo_of(&text, &uuid, steering, &acc)]);
                    }
                    conv.end();
                    // Busy only decides the older-CLI fallback (interrupt, then
                    // send). Every send of ours flips the mode to Responding
                    // (`note_user_send`) until a `result` idles it, and the
                    // aborted turn of our own fallback interrupt does not idle
                    // it (`fallback_interrupt_owed`). Known gap: when a turn
                    // ends while an earlier steer of ours is still queued, the
                    // gap before that queued turn's first frame reads idle, so
                    // a `now` there is sent plain — the CLI may already have
                    // folded the steer into the finished turn, and nothing on
                    // a pre-2.1.286 wire says which.
                    let busy = steering;
                    let (interrupt_first, mut frame) =
                        user_frame(&text, &uuid, delivery, sender, &totals.protocol, busy);
                    // Attached uploads ride ahead of the text as image blocks.
                    crate::session::images::prepend_claude_blocks(&mut frame, &images);
                    if interrupt_first {
                        totals.protocol.fallback_interrupt_owed = true;
                        // An older CLI can't be told "now": stop the turn, and
                        // the message (written right after, so the CLI reads it
                        // second) starts the next one.
                        send_control(
                            &out_tx,
                            &mut next_ctl,
                            &mut pending_controls,
                            json!({ "subtype": "interrupt" }),
                            PendingControl::Interrupt,
                        );
                    }
                    totals.protocol.remember_sent(uuid, steering);
                    let _ = out_tx.send(frame);
                    first_reply.sent();
                    // The mode first: a row that is counted up but still at
                    // its prompt reads as a turn that came and went.
                    note_user_send(store, &session_id, &mut cur_mode);
                    if totals.refusals.told(&text) {
                        store.note_turn_blocked(&session_id, None);
                    }
                    totals.used.prompt(&text);
                    totals.used.publish(store, &session_id);
                }
                None => break, // managed input dropped → terminated
            },
            decision = drx.recv() => match decision {
                Some(decision) => {
                    resolve_approval(store, &session_id, &out_tx, &mut cur_mode, &mut parked, &decision);
                }
                None => break,
            },
            answer = arx.recv() => match answer {
                Some(ans) => {
                    resolve_question(store, conv, &session_id, &out_tx, &mut cur_mode, &mut acc, &mut parked, &ans);
                }
                None => break,
            },
            switch = mrx.recv() => match switch {
                Some(sw) => {
                    // `set_model` is real on this transport (verified: the next
                    // turn runs the new model). Effort rides the general
                    // `apply_flag_settings` control with `effortLevel`, which
                    // the CLI applies from the next turn (verified on CLI
                    // 2.1.299: spawned `--effort high`, switched to `low`, and
                    // the next assistant row recorded `effort: "low"`).
                    send_switch(&out_tx, &mut next_ctl, &mut pending_controls, sw, None);
                }
                None => break,
            },
            confirmed = cmrx.recv() => match confirmed {
                Some(ConfirmedModelSwitch { switch, reply }) => {
                    let requests =
                        usize::from(switch.model.is_some()) + usize::from(switch.effort.is_some());
                    let ack = SwitchAck::new(requests, reply);
                    send_switch(&out_tx, &mut next_ctl, &mut pending_controls, switch, Some(ack));
                }
                None => break,
            },
            psw = prx.recv() => match psw {
                Some(psw) => {
                    let request = json!({ "subtype": "set_permission_mode", "mode": psw.mode });
                    send_control(
                        &out_tx,
                        &mut next_ctl,
                        &mut pending_controls,
                        request,
                        PendingControl::SetPermissionMode(psw),
                    );
                }
                None => break,
            },
            control = status_rx.recv(), if status_open => match control {
                Some(control) => live_status.request(&out_tx, control),
                // Deregistered (terminating): the input channel ends the loop.
                None => status_open = false,
            },
            _ = irx.recv() => {
                send_control(
                    &out_tx,
                    &mut next_ctl,
                    &mut pending_controls,
                    json!({ "subtype": "interrupt" }),
                    PendingControl::Interrupt,
                );
            },
            stop = strx.recv() => {
                if let Some(stop) = stop {
                    let running = store.get(&session_id).is_some_and(|s| {
                        s.background_task_list
                            .iter()
                            .any(|t| t.id == stop.task_id && t.is_running())
                    });
                    if running {
                        let request = json!({ "subtype": "stop_task", "task_id": stop.task_id });
                        send_control(
                            &out_tx,
                            &mut next_ctl,
                            &mut pending_controls,
                            request,
                            PendingControl::StopTask(stop),
                        );
                    } else {
                        let _ = stop.reply.send(Err("no running background task with that id".into()));
                    }
                }
            },
            control = scrx.recv() => {
                if let Some(control) = control {
                    session_control(
                        control, cfg, store, conv, &session_id, &out_tx, &mut next_ctl,
                        &mut pending_controls, &mut totals.protocol, &mut cur_mode,
                    );
                }
            },
            // Observed without reaping: the group teardown below still needs
            // the unreaped CLI to pin its process-group id.
            _ = group.exited() => {
                tracing::info!(session = %session_id, "claude stream child exited");
                // The unbiased select! can pick this arm while the CLI's final
                // lines (the `result` carrying the error/usage/Idle) still sit
                // buffered in the reader — drain them before winding down so
                // they aren't silently dropped. The child is gone, so its
                // stdout hits EOF instead of blocking.
                while let Ok(Some(line)) = lines.next_line().await {
                    conv.begin(Step::Said);
                    if let Some(value) = parsed(&line, &session_id) {
                        ended.spoke = true;
                        if !live_status.observe(&value, store, conv, &session_id, &totals.protocol, &out_tx) {
                            handle_line(
                                &value, store, conv, &session_id, &out_tx,
                                &mut cur_mode, &mut acc, &mut totals,
                                &yolo_live, &mut parked,
                                &mut pending_controls, &mut bg_tasks_active, &mut idle_suppressed,
                            );
                        }
                    }
                    conv.end();
                }
                by_itself = true;
                break;
            }
        }
    }

    // What comes now is refused, and what came is told about.
    rx.close();
    if store.owns_generation(&session_id, generation) {
        unsent::settle(store, conv, &session_id).await;
    }
    // Closing stdin is the CLI's own wind-down signal: it flushes its
    // transcript (what a later resume reads) and stops its MCP servers. Then
    // the group goes, so nothing it started outlives the session. What it says
    // meanwhile is in its transcript.
    if !by_itself {
        store.said_last_words(&session_id);
    }
    drop(out_tx);
    let teardown = group.shutdown(STREAM_EXIT_GRACE).await;
    tracing::info!(session = %session_id, ?teardown, "claude stream provider torn down");
    ended.only_prompted = totals.used.only_prompted();
    if let Some(how) = group.exit_words().filter(|_| by_itself) {
        // Its last lines may still be on their way; nothing it left running
        // holds the pipe, but a wait is never open-ended.
        if let Some(read) = stderr_read {
            let _ = tokio::time::timeout(STREAM_EXIT_GRACE, read).await;
        }
        ended.how = Some(how.clone());
        ended.by_itself = Some(last_words(&said.lock().unwrap()).unwrap_or(how));
    }
    Ok(ended)
}

/// Pick up a CLI a previous engine left running under an agent shim.
///
/// Revives the session row as a live stream session, reconnects to the shim and
/// replays its journal into a fresh driver before going live; what of it the
/// saved chat lacks goes into the chat. The receiver
/// resolves once the replay is done, or is dropped if reattaching failed (the
/// shim then stops its CLI once its orphan timeout passes).
pub fn reattach_session(
    store: SessionStore,
    conv: ConversationStore,
    found: crate::agent_shim::Found,
) -> tokio::sync::oneshot::Receiver<()> {
    let (replayed, done) = tokio::sync::oneshot::channel();
    let cfg: SpawnConfig = match serde_json::from_value(found.record.config.clone()) {
        Ok(cfg) => cfg,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "agent shim record unreadable; leaving it");
            return done;
        }
    };
    store.unsent().of(&cfg.session_id).begins(false);
    tokio::spawn(async move {
        let session_id = cfg.session_id.clone();
        store.register_managed_as(
            &session_id,
            &cfg.cwd,
            crate::session::state::Provider::Claude,
            Some(crate::session::state::Transport::Stream),
            Some(&crate::session::account_usage::root_from_spawn_env(
                &cfg.env,
            )),
        );
        let generation = store.claim_generation(&session_id);
        let _ = resumed_tasks(&store, &conv, &session_id).await;
        let attached = crate::agent_shim::attach_condensed::<WithoutSpentDeltas>(&found).await;
        let result = match attached {
            Ok((group, records)) => {
                let reattach = Reattach {
                    records,
                    replayed: Some(replayed),
                    stdin_unjournaled: group.stdin_unjournaled(),
                    before: recorded_use(&found.record.config),
                };
                // The fold starts empty: the replay rebuilds this life's tasks.
                drive(
                    &store,
                    &conv,
                    &cfg,
                    group,
                    TaskFold::default(),
                    Some(reattach),
                    std::time::Instant::now().into(),
                )
                .await
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(ended) => note_failed_start(&store, &cfg, generation, Ok(ended)).await,
            Err(err) => {
                tracing::warn!(?err, session = %session_id, "claude stream reattach ended with error")
            }
        }
        if store.owns_generation(&session_id, generation) {
            unsent::settle(&store, &conv, &session_id).await;
        }
        if store.deregister_managed(&session_id, generation) {
            conv.forget(&session_id);
        }
    });
    done
}

const DELTA: &[u8] = br#"{"type":"stream_event","event":{"type":"content_block_delta""#;
const MESSAGE_START: &[u8] = br#"{"type":"stream_event","event":{"type":"message_start""#;

/// A journal without the streamed deltas [`replay_journal`] has no use for:
/// they are most of its bytes, and the text in them is in their message's
/// `assistant` frames too. One record per stdout line, each where its line
/// ended; a blank one for each that is left out, since a chat counts them.
///
/// The deltas of the message still streaming are kept. That a message's text
/// has begun to stream is state the live driver goes on from
/// ([`StreamTotals::message_began`]); the next message's start replaces it. Lines are told apart by how the CLI
/// begins them, unparsed: one written any other way is simply kept.
#[derive(Default)]
pub(super) struct WithoutSpentDeltas {
    kept: Vec<Record>,
    /// The stdout line not ended yet.
    line: Vec<u8>,
    /// Where in `kept` the current message's deltas are.
    deltas: Vec<usize>,
    message: Option<String>,
}

impl WithoutSpentDeltas {
    fn stdout_line(&mut self, line: Vec<u8>) {
        if line.starts_with(DELTA) {
            self.deltas.push(self.kept.len());
        } else if line.starts_with(MESSAGE_START) {
            self.message_start(&line);
        }
        self.kept.push(Record {
            stream: Stream::Stdout,
            data: line,
        });
    }

    /// Only a start that replaces all the state a delta sets spends the ones
    /// before it: the main thread's, naming another message.
    fn message_start(&mut self, line: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let Some(id) = value["event"]["message"]["id"].as_str() else {
            return;
        };
        if !value["parent_tool_use_id"].is_null() || self.message.as_deref() == Some(id) {
            return;
        }
        self.message = Some(id.to_owned());
        for spent in self.deltas.drain(..) {
            self.kept[spent].data = b"\n".to_vec();
        }
    }
}

impl crate::agent_shim::Condense for WithoutSpentDeltas {
    fn push(&mut self, record: Record) {
        if record.stream != Stream::Stdout {
            self.kept.push(record);
            return;
        }
        for part in record.data.split_inclusive(|b| *b == b'\n') {
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                let line = std::mem::take(&mut self.line);
                self.stdout_line(line);
            }
        }
    }

    fn finish(mut self) -> Vec<Record> {
        self.kept.dedup_by(|record, before| {
            let blank = |record: &Record| {
                record.stream == Stream::Stdout && record.data.iter().all(|b| *b == b'\n')
            };
            let spent = blank(record) && blank(before);
            if spent {
                before.data.append(&mut record.data);
            }
            spent
        });
        if !self.line.is_empty() {
            self.kept.push(Record {
                stream: Stream::Stdout,
                data: self.line,
            });
        }
        self.kept
    }
}

/// How many of the CLI's lines after a message are looked at for its time.
const REPLY_WITHIN: usize = 50;

/// How many of a journal's lines from and to the CLI the chat holds, for a life
/// it never heard: an engine from before chats were saved drove it, or one that
/// died at once. Then the chat was read from the transcript, and has `records`
/// of it: the CLI writes most of them on its output too, in that order. What it
/// was sent it repeats later, or puts into a record of its own, so that is told
/// apart by the messages.
pub(super) fn in_transcript(
    lines: &[(Stream, Vec<u8>)],
    records: &HashSet<u64>,
    conv: &ConversationStore,
    session_id: &str,
) -> (u64, u64) {
    let (mut said, mut sent, mut found) = (0, 0, (0, 0));
    for (stream, line) in lines {
        let uuid = || -> Option<String> {
            let value: Value = serde_json::from_slice(line).ok()?;
            let own = value["parent_tool_use_id"].is_null();
            own.then(|| value["uuid"].as_str().map(str::to_owned))?
        };
        let uuid = uuid();
        match stream {
            Stream::Stdin => {
                let user = serde_json::from_slice::<Value>(line)
                    .is_ok_and(|value| value["type"] == "user");
                sent += u64::from(user);
                if uuid.is_some_and(|uuid| conv.has_message(session_id, &uuid)) {
                    found.1 = sent;
                }
            }
            _ => {
                said += 1;
                if uuid.is_some_and(|uuid| records.contains(&record_id(&uuid))) {
                    found.0 = said;
                }
            }
        }
    }
    found
}

/// What the chat lacks of the message block an `assistant` frame brings whole.
/// Its text has streamed before it, and is only left out of a journal
/// ([`WithoutSpentDeltas`]), or where the CLI did not stream it. Also: this
/// record is in the transcript, so the chat holds that up to it.
fn complete_message(
    value: &Value,
    totals: &mut StreamTotals,
    conv: &ConversationStore,
    session_id: &str,
    updates: &mut Vec<AgentUpdate>,
) {
    if !value["parent_tool_use_id"].is_null() {
        return;
    }
    let kind = value["type"].as_str().unwrap_or_default();
    let boundary = kind == "system" && value["subtype"] == "compact_boundary";
    if let Some(uuid) = value["uuid"].as_str() {
        if boundary || matches!(kind, "assistant" | "user") {
            if let Some(conversation) = value["session_id"].as_str() {
                conv.is_in(conversation);
            }
            conv.heard(uuid);
        }
    }
    // An error the CLI worded comes with the `result`.
    let message = &value["message"];
    if kind != "assistant" || message["model"] == "<synthetic>" {
        return;
    }
    let (Some(id), Some(blocks)) = (message["id"].as_str(), message["content"].as_array()) else {
        return;
    };
    if totals.blocks_done.message != id {
        totals.blocks_done = BlocksDone {
            message: id.to_owned(),
            ..BlocksDone::default()
        };
    }
    let done = &mut totals.blocks_done;
    let mut missing = Vec::new();
    for block in blocks {
        let index = done.blocks;
        done.blocks += 1;
        let (text, thinking) = (block["text"].as_str(), block["thinking"].as_str());
        let Some(whole) = text.or(thinking).filter(|text| !text.trim().is_empty()) else {
            continue;
        };
        let count = if text.is_some() {
            &mut done.text
        } else {
            &mut done.thinking
        };
        let (rest, begun) = conv.rest_of_message(session_id, id, text.is_some(), *count, whole);
        *count += whole.chars().filter(|c| !c.is_whitespace()).count();
        if begun {
            totals.message_began = false;
        }
        if rest.trim().is_empty() {
            continue;
        }
        if text.is_none() {
            missing.push(AgentUpdate::Reasoning {
                // As it is named while it streams.
                item_id: format!("{id}:{index}"),
                text: rest,
            });
            continue;
        }
        if totals.text_message.as_deref() != Some(id) {
            missing.push(AgentUpdate::Message(id.to_owned()));
            totals.text_message = Some(id.to_owned());
        }
        missing.push(AgentUpdate::AssistantText(rest));
    }
    updates.splice(0..0, missing);
}

/// Rebuild the driver's in-memory state from a reattached shim's journal:
/// the session's mode and card, parked requests, usage, background tasks,
/// and the control requests still owed an answer.
///
/// Stdout lines go through the same [`handle_line`] the live loop uses (`conv`
/// is the driver's own handle, which adds only what the saved chat lacks), but
/// against a scratch outbox (the CLI already got every answer the previous
/// engine sent). Stdin lines are what that engine sent: a user message marks the
/// session busy; a `control_response` unparks the request it answered; a
/// `control_request` of ours is remembered so its response is understood.
/// `held`: the records of its transcript that a chat has which never heard this
/// life. Finally, any answer the replay produced that never reached the CLI (the
/// engine stopped between deciding and writing) is sent now.
///
/// Returns whether the journal holds the `initialize` handshake: whether
/// the previous engine's driver ever spoke to this CLI.
#[allow(clippy::too_many_arguments)]
pub(super) fn replay_journal(
    records: Vec<Record>,
    held: &HashSet<u64>,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    live_status: &mut crate::providers::claude_status::ClaudeStatus,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    totals: &mut StreamTotals,
    yolo_live: &Arc<AtomicBool>,
    parked: &mut VecDeque<ParkedCanUse>,
    pending_controls: &mut HashMap<String, PendingControl>,
    next_ctl: &mut u64,
    bg_tasks_active: &mut bool,
    idle_suppressed: &mut bool,
) -> bool {
    let mut initialized = false;
    let (scratch_tx, mut scratch_rx) = mpsc::unbounded_channel::<Value>();
    let mut answered = std::collections::HashSet::new();
    let lines = crate::agent_shim::journal_lines(records);
    if !conv.goes_on() {
        let (said, sent) = in_transcript(&lines, held, conv, session_id);
        conv.holds_already(said, sent);
    }
    let time = |line: &[u8]| -> Option<String> {
        let value: Value = serde_json::from_slice(line).ok()?;
        Some(value["timestamp"].as_str()?.to_owned())
    };
    for (ix, (stream, line)) in lines.iter().enumerate() {
        let value = serde_json::from_slice::<Value>(line);
        if *stream == Stream::Stdin {
            let Ok(value) = value else { continue };
            initialized |=
                value["type"] == "control_request" && value["request"]["subtype"] == "initialize";
            if value["type"] == "user" {
                conv.begin(Step::Sent);
                let later = lines[ix..].iter().filter(|(s, _)| *s == Stream::Stdout);
                conv.happened_at(later.take(REPLY_WITHIN).find_map(|(_, line)| time(line)));
                let uuid = value["uuid"].as_str().unwrap_or_default();
                let echo = echo_of(&sent_text(&value), uuid, mid_turn(*cur_mode), acc);
                conv.push(session_id, vec![echo]);
                conv.end();
            }
            replay_sent(
                &value,
                store,
                session_id,
                cur_mode,
                totals,
                parked,
                pending_controls,
                next_ctl,
                &mut answered,
            );
            continue;
        }
        conv.begin(Step::Said);
        if let Ok(value) = value {
            conv.happened_at(value["timestamp"].as_str().map(str::to_owned));
            let protocol = &totals.protocol;
            if !live_status.observe(&value, store, conv, session_id, protocol, &scratch_tx) {
                handle_line(
                    &value,
                    store,
                    conv,
                    session_id,
                    &scratch_tx,
                    cur_mode,
                    acc,
                    totals,
                    yolo_live,
                    parked,
                    pending_controls,
                    bg_tasks_active,
                    idle_suppressed,
                );
            }
        }
        conv.end();
    }
    conv.caught_up();
    while let Ok(owed) = scratch_rx.try_recv() {
        if owed["type"] == "control_response" {
            let id = pending_id(&owed["response"]["request_id"]);
            if !answered.contains(&id) {
                tracing::info!(session = %session_id, request = %id, "claude stream: sending an answer the previous engine never sent");
                let _ = out_tx.send(owed);
            }
        }
    }
    initialized
}

async fn next_prompt(
    left: &mut VecDeque<ManagedPrompt>,
    rx: &mut mpsc::UnboundedReceiver<ManagedPrompt>,
) -> Option<ManagedPrompt> {
    match left.pop_front() {
        Some(prompt) => Some(prompt),
        None => rx.recv().await,
    }
}

/// A line of the CLI's output, if it is one of its frames.
fn parsed(line: &str, session_id: &str) -> Option<Value> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    serde_json::from_str(line)
        .inspect_err(
            |_| tracing::debug!(session = %session_id, %line, "claude stream: unparsed stdout line"),
        )
        .ok()
}

/// The user's message as it is shown when it is sent; it is also exactly what
/// is sent (the role instructions ride the system prompt, see
/// `with_system_prompt`). A message invoking a known slash command echoes as the
/// same SlashCommand item the transcript has for it, so the GUI shows a command
/// card immediately instead of a raw "/foo" bubble.
///
/// The echo carries the uuid the frame is sent with: the id `rewind_files` and a
/// fork point name this message by. NOT for a message sent while a turn runs:
/// the CLI folds a steer into the running turn under a uuid of its own (observed
/// live on 2.1.299: our stamped uuid never reached the transcript), so no rewind
/// or fork can name it, and an echo without a uuid offers neither.
fn echo_of(text: &str, uuid: &str, steering: bool, acc: &UsageAcc) -> ConversationItem {
    slash_command_send_item(text, acc).unwrap_or_else(|| ConversationItem::UserMessage {
        text: text.to_owned(),
        uuid: (!steering).then(|| uuid.to_owned()),
        // It still has receipts, under the uuid sent.
        receipt_uuid: steering.then(|| uuid.to_owned()),
        message_id: None,
        timestamp: crate::providers::updates::now_rfc3339(),
    })
}

/// A turn is under way, whether at work or holding a card.
fn mid_turn(mode: SessionMode) -> bool {
    matches!(
        mode,
        SessionMode::Responding | SessionMode::Approval | SessionMode::Question
    )
}

/// One line the previous engine wrote to the CLI (see [`replay_journal`]).
#[allow(clippy::too_many_arguments)]
fn replay_sent(
    value: &Value,
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    totals: &mut StreamTotals,
    parked: &mut VecDeque<ParkedCanUse>,
    pending_controls: &mut HashMap<String, PendingControl>,
    next_ctl: &mut u64,
    answered: &mut std::collections::HashSet<String>,
) {
    match value["type"].as_str() {
        Some("user") => {
            if let Some(uuid) = value["uuid"].as_str() {
                let mid_turn = mid_turn(*cur_mode);
                totals.protocol.remember_sent(uuid.to_string(), mid_turn);
            }
            note_user_send(store, session_id, cur_mode);
            let text = sent_text(value);
            if totals.refusals.told(&text) {
                store.note_turn_blocked(session_id, None);
            }
            totals.used.prompt(&text);
            totals.used.publish(store, session_id);
        }
        Some("control_response") => {
            let id = pending_id(&value["response"]["request_id"]);
            let was_head = parked
                .front()
                .is_some_and(|head| pending_id(&head.request_id) == id);
            parked.retain(|request| pending_id(&request.request_id) != id);
            if was_head {
                surface_head(store, session_id, cur_mode, parked);
            }
            answered.insert(id);
        }
        Some("control_request") => {
            let Some(id) = value["request_id"].as_str() else {
                return;
            };
            // Ours are `wks-<n>`: continue the numbering past them.
            if let Some(n) = id.strip_prefix("wks-").and_then(|n| n.parse::<u64>().ok()) {
                *next_ctl = (*next_ctl).max(n);
            }
            // Requests whose callers are gone with the previous engine are
            // still understood when their response arrives.
            let pending = match value["request"]["subtype"].as_str() {
                Some("initialize") => PendingControl::Initialize(std::time::Instant::now().into()),
                Some("interrupt") => PendingControl::Interrupt,
                _ => return,
            };
            pending_controls.insert(id.to_string(), pending);
        }
        _ => {}
    }
}

/// The text of a user frame we wrote (see [`user_frame`]), without the
/// image blocks ahead of it.
fn sent_text(frame: &Value) -> String {
    match &frame["message"]["content"] {
        Value::String(text) => text.clone(),
        content => content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// How long a Claude CLI gets to exit on its own after stdin closes before
/// its process group is terminated.
pub(super) const STREAM_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

pub(super) fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The CLI reports its permission mode on `system/init` and on every
/// `system/status` (including a change the CLI made itself — a
/// `setMode` session grant, or the user's own Shift+Tab in an attached TUI).
/// Mirror it onto the session so clients see the mode actually in force.
pub(super) fn observe_permission_mode(store: &SessionStore, session_id: &str, value: &Value) {
    if value.get("type").and_then(Value::as_str) != Some("system") {
        return;
    }
    if !matches!(
        value.get("subtype").and_then(Value::as_str),
        Some("init" | "status")
    ) {
        return;
    }
    if let Some(mode) = value
        .get("permissionMode")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    {
        store.set_observed_permission_mode(session_id, mode);
    }
}

/// The conversation the CLI is in now, as each of its frames names it: one with
/// a new id after a `/clear`.
fn observe_conversation(store: &SessionStore, session_id: &str, value: &Value) {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let says = match text("type") {
        Some("system") => text("subtype") == Some("init"),
        Some("result") => true,
        _ => false,
    };
    if let Some(conversation) = text("session_id").filter(|_| says) {
        store.goes_on_as(session_id, conversation);
    }
}

/// An agent that is gone said `records` while no engine listened. Its words are
/// in its transcripts, and only it told which those are.
pub(crate) fn observe_conversations(store: &SessionStore, session_id: &str, records: Vec<Record>) {
    for (stream, line) in crate::agent_shim::journal_lines(records) {
        let value: Value = serde_json::from_slice(&line).unwrap_or_default();
        if stream == Stream::Stdout {
            observe_conversation(store, session_id, &value);
        }
    }
}

/// Fold a frame's `task_*` / live-set / launch-result facts into the session's
/// background-task list, then try to PROVE the process behind any running
/// shell that has none yet (see [`background_tasks::discover_process`]).
pub(super) fn observe_background_tasks(store: &SessionStore, session_id: &str, value: &Value) {
    let events = background_tasks::parse_frame(value);
    if events.is_empty() {
        return;
    }
    let now = unix_ms();
    let provider_pid = store
        .managed_task_control(session_id)
        .and_then(|c| c.provider_pid);
    let claude_session = value
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut unproven = false;
    store.update_background_task_list(session_id, |tasks| {
        let mut changed = false;
        for event in events {
            changed |= background_tasks::apply(tasks, event, now);
        }
        background_tasks::stamp_session(tasks, claude_session);
        if let Some(pid) = provider_pid {
            changed |= prove_task_processes(pid, tasks);
            unproven = awaiting_proof(tasks);
        }
        changed
    });
    if unproven {
        retry_task_proofs(store, session_id);
    }
}

/// A running shell whose output file is named but whose process is not yet
/// proven. The CLI announces a task right after it forks the shell, and the
/// shell points its stdout at the file only once it runs: under load the
/// frame is read first, and with no later frame for that task the pid would
/// never land (until someone reads its log).
fn awaiting_proof(tasks: &[background_tasks::BackgroundTask]) -> bool {
    cfg!(target_os = "linux")
        && tasks.iter().any(|t| {
            t.is_running()
                && t.process.is_none()
                && t.task_type == "local_bash"
                && t.output_file.is_some()
        })
}

/// How long after a task frame its shell's process keeps being looked for.
const PROOF_RETRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// Re-run the proof with a short backoff until every running shell is proven,
/// the session or task goes, or [`PROOF_RETRY_WINDOW`] has passed since the
/// last task frame that left a shell unproven. A burst of frames runs one
/// retry per session (held by the store); each later frame moves its
/// deadline out. The proof itself is unchanged: this only gives the shell
/// time to reach its redirect.
fn retry_task_proofs(store: &SessionStore, session_id: &str) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let deadline = tokio::time::Instant::now() + PROOF_RETRY_WINDOW;
    if !store.proof_retries().begin_or_extend(session_id, deadline) {
        return;
    }
    // Released however the task ends, a runtime shutdown included, unless
    // the loop already finished it (a later retry may own the slot then).
    struct InFlight {
        store: SessionStore,
        session_id: String,
        finished: bool,
    }
    impl InFlight {
        fn finished(mut self) {
            self.finished = true;
        }
    }
    impl Drop for InFlight {
        fn drop(&mut self) {
            if !self.finished {
                self.store.proof_retries().abandon(&self.session_id);
            }
        }
    }
    let in_flight = InFlight {
        store: store.clone(),
        session_id: session_id.to_owned(),
        finished: false,
    };
    runtime.spawn(async move {
        let store = in_flight.store.clone();
        let session_id = in_flight.session_id.clone();
        let mut delay = std::time::Duration::from_millis(20);
        loop {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(std::time::Duration::from_millis(500));
            let Some(deadline) = store.proof_retries().deadline(&session_id) else {
                break;
            };
            let Some(pid) = store
                .managed_task_control(&session_id)
                .and_then(|c| c.provider_pid)
            else {
                break;
            };
            let mut unproven = false;
            store.update_background_task_list(&session_id, |tasks| {
                let changed = prove_task_processes(pid, tasks);
                unproven = awaiting_proof(tasks);
                changed
            });
            if (!unproven || tokio::time::Instant::now() >= deadline)
                && store.proof_retries().finish(&session_id, deadline)
            {
                in_flight.finished();
                return;
            }
        }
    });
}

/// Attach a verified pid to running shell tasks that lack one.
pub(crate) fn prove_task_processes(
    provider_pid: u32,
    tasks: &mut [background_tasks::BackgroundTask],
) -> bool {
    let mut changed = false;
    for task in tasks
        .iter_mut()
        .filter(|t| t.is_running() && t.process.is_none() && t.task_type == "local_bash")
    {
        if let Some(vp) = background_tasks::discover_process(provider_pid, task) {
            task.pid = Some(vp.pid);
            task.process = Some(vp);
            changed = true;
        }
    }
    changed
}

/// Write the control request(s) a live model/effort switch needs, each
/// parked with the caller's `ack` (if it waits for the CLI's verdict).
pub(super) fn send_switch(
    out_tx: &mpsc::UnboundedSender<Value>,
    next_ctl: &mut u64,
    pending_controls: &mut HashMap<String, PendingControl>,
    switch: crate::session::ModelSwitch,
    ack: Option<SwitchAck>,
) {
    if let Some(model) = switch.model {
        send_control(
            out_tx,
            next_ctl,
            pending_controls,
            json!({ "subtype": "set_model", "model": model }),
            PendingControl::SetModel {
                model,
                ack: ack.clone(),
            },
        );
    }
    if let Some(effort) = switch.effort {
        send_control(
            out_tx,
            next_ctl,
            pending_controls,
            effort_request(&effort),
            PendingControl::SetEffort { effort, ack },
        );
    }
}

/// Carry out one conversation-history control.
///
/// * `Compact` sends `/compact [instructions]` as an ordinary user message:
///   the documented headless path ("Send `/compact` as a prompt string",
///   Agent SDK agent-loop docs), verified live on CLI 2.1.299 — the CLI
///   answers with `status: compacting`, `status: null`, a
///   `compact_boundary {trigger: "manual"}` and a zero-turn `result`. Never
///   prefixed with the role instructions (the CLI would no longer read it as
///   a command). Replies once the message is written; the boundary itself
///   arrives on the conversation.
/// * `RewindFiles` is the CLI's `rewind_files {user_message_id, dry_run}`
///   control request; its result object (`canRewind`, `error`,
///   `filesChanged`, `insertions`, `deletions`, `skippedLinks`) is the reply.
/// * `LaunchConfig` answers with this session's live [`SpawnConfig`].
/// * `Revert` is Codex's; Claude rewinds files, not turns.
#[allow(clippy::too_many_arguments)]
pub(super) fn session_control(
    control: ManagedSessionControl,
    cfg: &SpawnConfig,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    next_ctl: &mut u64,
    pending_controls: &mut HashMap<String, PendingControl>,
    protocol: &mut CliProtocol,
    cur_mode: &mut SessionMode,
) {
    let ManagedSessionControl { action, reply } = control;
    match action {
        SessionControlAction::Compact { instructions } => {
            let args = instructions
                .map(|i| i.trim().to_string())
                .filter(|i| !i.is_empty());
            let text = match &args {
                Some(args) => format!("/compact {args}"),
                None => "/compact".to_string(),
            };
            conv.begin(Step::Sent);
            conv.push(
                session_id,
                vec![ConversationItem::SlashCommand {
                    name: "compact".into(),
                    args,
                    timestamp: crate::providers::updates::now_rfc3339(),
                }],
            );
            conv.end();
            let uuid = uuid::Uuid::new_v4().to_string();
            let busy = mid_turn(*cur_mode);
            let (_, frame) = user_frame(
                &text,
                &uuid,
                Delivery::Steer,
                MessageSender::Human,
                protocol,
                busy,
            );
            protocol.remember_sent(uuid, busy);
            let sent = out_tx.send(frame).is_ok();
            note_user_send(store, session_id, cur_mode);
            let _ = reply.send(if sent {
                Ok(json!({ "queued": true }))
            } else {
                Err("session driver is gone".into())
            });
        }
        SessionControlAction::RewindFiles {
            user_message_id,
            dry_run,
        } => {
            let mut request =
                json!({ "subtype": "rewind_files", "user_message_id": user_message_id });
            if dry_run {
                request["dry_run"] = json!(true);
            }
            send_control(
                out_tx,
                next_ctl,
                pending_controls,
                request,
                PendingControl::RewindFiles(reply),
            );
        }
        // A Claude fork point is read from the transcript, not the driver.
        SessionControlAction::ForkPoint { .. } => {
            let _ = reply.send(Err(
                "a Claude fork point is resolved from the session transcript".into(),
            ));
        }
        SessionControlAction::LaunchConfig => {
            let _ = reply.send(
                serde_json::to_value(ask::live_config(cfg, protocol)).map_err(|e| e.to_string()),
            );
        }
        SessionControlAction::Revert { .. } => {
            let _ = reply.send(Err(
                "Claude does not revert conversation turns in place; use sessions.rewindFiles to restore files, or launch.fork with atMessageId to continue from an earlier point".into(),
            ));
        }
    }
}

/// The live effort switch: `apply_flag_settings` merges `effortLevel` into the
/// session's flag-settings layer, applied from the next turn. The CLI takes a
/// level name (and `ultracode`), so the value passes through verbatim and a
/// level it refuses comes back as a control error.
pub(super) fn effort_request(effort: &str) -> Value {
    json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": effort } })
}

/// Queue a control request to the CLI, parking what the eventual
/// `control_response` should resolve. Request ids are `wks-<n>` so they can't
/// collide with the CLI's own (UUIDs).
pub(super) fn send_control(
    out_tx: &mpsc::UnboundedSender<Value>,
    next_ctl: &mut u64,
    pending_controls: &mut HashMap<String, PendingControl>,
    request: Value,
    pending: PendingControl,
) {
    *next_ctl += 1;
    let request_id = format!("wks-{next_ctl}");
    pending_controls.insert(request_id.clone(), pending);
    let _ = out_tx.send(json!({
        "type": "control_request", "request_id": request_id, "request": request
    }));
}

/// The CLI relays an MCP server's elicitation (`elicitation/create`) as
/// `control_request {subtype:"elicitation", mcp_server_name, message,
/// mode?:"form"|"url", url?, elicitation_id?, requested_schema?,
/// property_order?, title?, display_name?, description?}` and waits for
/// `{action:"accept"|"decline"|"cancel", content?}` (CLI 2.1.299's own
/// control schema; with no answer — or an error reply — it cancels).
///
/// It queues as a question card (see [`crate::providers::elicitation`]) behind whatever
/// is already parked — even under yolo, since it asks for the user's data,
/// not permission. A schema the card cannot express, or a url that is not
/// http(s), is declined with a visible notice.
#[allow(clippy::too_many_arguments)]
pub(super) fn park_elicitation(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    parked: &mut VecDeque<ParkedCanUse>,
    request_id: Value,
    request: &Value,
) {
    let (server, card) = elicitation::claude_card(request);
    let message = request.get("message").and_then(Value::as_str).unwrap_or("");
    let (form, questions) = match card {
        Ok(card) => card,
        Err(FormError::Unsupported(why)) => {
            tracing::warn!(session = %session_id, server = %server, why = %why, "claude stream: MCP elicitation declined — unsupported form");
            let _ = out_tx.send(control_success(&request_id, json!({ "action": "decline" })));
            let asked = Some(message.trim())
                .filter(|m| !m.is_empty())
                .map(|m| format!(" It asked: “{m}”"))
                .unwrap_or_default();
            apply_updates(
                store,
                conv,
                session_id,
                vec![AgentUpdate::Notice(format!(
                    "⚠️ The MCP server `{server}` asked for input Workspacer can't show ({why}), so the request was declined.{asked}"
                ))],
                cur_mode,
                acc,
            );
            return;
        }
    };
    let mut raw = request.clone();
    if let Some(obj) = raw.as_object_mut() {
        obj.insert("pending_id".into(), json!(pending_id(&request_id)));
    }
    park(
        store,
        session_id,
        cur_mode,
        parked,
        ParkedCanUse {
            request_id,
            input: Value::Null,
            card: Pending::Question { questions, raw },
            kind: ParkedKind::Elicitation(form),
        },
    );
}

/// Handle one stdout line: our control responses, the CLI's control requests
/// (approvals / questions), and plain events via [`translate`].
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_line(
    value: &Value,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    totals: &mut StreamTotals,
    yolo: &AtomicBool,
    parked: &mut VecDeque<ParkedCanUse>,
    pending_controls: &mut HashMap<String, PendingControl>,
    bg_tasks_active: &mut bool,
    idle_suppressed: &mut bool,
) {
    // Background-task enrichment rides beside, never inside, the state
    // machine below: it reads the same frames and owns only the task list.
    observe_background_tasks(store, session_id, value);
    observe_permission_mode(store, session_id, value);
    observe_conversation(store, session_id, value);
    // Subagent rows from the same task frames, so children show without
    // depending on hook delivery (see claude_subagents::stream_frame).
    store.observe_claude_stream_subagents(session_id, value);
    if totals.used.tool_calls(value) {
        totals.used.publish(store, session_id);
    }
    match value.get("type").and_then(Value::as_str).unwrap_or("") {
        // The CLI answered one of our control requests.
        "control_response" => {
            let response = value.get("response").unwrap_or(&Value::Null);
            let Some(request_id) = response.get("request_id").and_then(Value::as_str) else {
                return;
            };
            let Some(pending) = pending_controls.remove(request_id) else {
                return;
            };
            let error =
                (response.get("subtype").and_then(Value::as_str) != Some("success")).then(|| {
                    response
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("control request failed")
                        .to_string()
                });
            match (pending, error) {
                (PendingControl::Initialize(startup), None) => {
                    tracing::info!(session = %session_id, provider = "claude", stage = "provider_initialized",
                        elapsed_ms = startup.started.elapsed().as_millis() as u64, prewarmed = startup.prewarmed, outcome = "ok", "spawn-timing");
                    // The same catalog `commands_changed` carries (see translate).
                    if let Some(commands) = response
                        .pointer("/response/commands")
                        .filter(|c| c.is_array())
                    {
                        apply_updates(
                            store,
                            conv,
                            session_id,
                            vec![AgentUpdate::CommandCatalog(commands.clone())],
                            cur_mode,
                            acc,
                        );
                    }
                    // The models this login may run, as `/model` lists them:
                    // the launch pickers' catalog for this config root.
                    if let Some(models) = response
                        .get("response")
                        .and_then(crate::session::claude_models::from_initialize)
                    {
                        let root = store.config_root(session_id).unwrap_or_default();
                        store.set_claude_models(&root, models);
                    }
                }
                (PendingControl::Initialize(startup), Some(err)) => {
                    tracing::info!(session = %session_id, provider = "claude", stage = "provider_initialized",
                        elapsed_ms = startup.started.elapsed().as_millis() as u64, prewarmed = startup.prewarmed, outcome = "error", "spawn-timing");
                    tracing::warn!(session = %session_id, error = %err, "claude stream: initialize failed");
                }
                (PendingControl::StopTask(stop), err) => {
                    if let Some(err) = &err {
                        tracing::warn!(session = %session_id, task = %stop.task_id, error = %err, "claude stream: stop_task refused");
                    }
                    let _ = stop.reply.send(err.map_or(Ok(()), Err));
                }
                (PendingControl::RewindFiles(reply), err) => {
                    let result = match err {
                        Some(err) => Err(err),
                        None => Ok(response
                            .get("response")
                            .cloned()
                            .unwrap_or_else(|| json!({}))),
                    };
                    let _ = reply.send(result);
                }
                (PendingControl::Interrupt, Some(err)) => {
                    tracing::warn!(session = %session_id, error = %err, "claude stream: interrupt failed");
                }
                (PendingControl::Interrupt, None) => {
                    // The receipt (`interrupt_receipt_v1`) names the queued
                    // user messages by uuid. Ours still queued will run after
                    // the interrupt — resending them would deliver twice.
                    let receipt = response.get("response");
                    let still_queued = totals
                        .protocol
                        .ours(receipt.and_then(|r| r.get("still_queued")));
                    let cancelled = totals
                        .protocol
                        .ours(receipt.and_then(|r| r.get("cancelled")));
                    if !still_queued.is_empty() || !cancelled.is_empty() {
                        tracing::info!(session = %session_id, ?still_queued, ?cancelled, "claude stream: interrupt receipt");
                    }
                }
                (PendingControl::SetEffort { effort, ack }, None) => {
                    tracing::info!(session = %session_id, effort = %effort, "claude stream: effort switched (next turn)");
                    totals.protocol.live_effort = Some(effort);
                    if let Some(ack) = ack {
                        ack.settle(None);
                    }
                }
                // A refused switch is reported to its caller (the `/model`
                // answer), never as an `AgentUpdate::Error`: that becomes a
                // "⚠️ Error:" assistant item, which clients read as the
                // worker having died and which runs into a streaming reply.
                (PendingControl::SetEffort { effort, ack }, Some(err)) => {
                    tracing::warn!(session = %session_id, effort = %effort, error = %err, "claude stream: effort switch rejected");
                    if let Some(ack) = ack {
                        ack.settle(Some(format!("effort switch to '{effort}' failed: {err}")));
                    }
                }
                (PendingControl::SetModel { model, ack }, None) => {
                    if let Some(ack) = ack {
                        ack.settle(None);
                    }
                    tracing::info!(session = %session_id, model = %model, "claude stream: model switched");
                    apply_updates(
                        store,
                        conv,
                        session_id,
                        vec![usage_model(&model)],
                        cur_mode,
                        acc,
                    );
                    totals.protocol.live_model = Some(model);
                }
                (PendingControl::SetModel { model, ack }, Some(err)) => {
                    // Same reporting rule as a refused effort switch above.
                    tracing::warn!(session = %session_id, model = %model, error = %err, "claude stream: model switch rejected");
                    if let Some(ack) = ack {
                        ack.settle(Some(format!("model switch to '{model}' failed: {err}")));
                    }
                }
                (PendingControl::SetPermissionMode(psw), None) => {
                    // Success may confirm the mode back (verified: `{"mode":
                    // "acceptEdits"}`); fall back to what we asked for.
                    let confirmed = response
                        .get("response")
                        .and_then(|r| r.get("mode"))
                        .and_then(Value::as_str)
                        .unwrap_or(&psw.mode)
                        .to_string();
                    store.set_observed_permission_mode(session_id, &confirmed);
                    let _ = psw.reply.send(Ok(confirmed));
                }
                (PendingControl::SetPermissionMode(psw), Some(err)) => {
                    let _ = psw.reply.send(Err(err));
                }
            }
        }
        // The CLI is asking us something. `can_use_tool` is the one request
        // we answer meaningfully — approvals and AskUserQuestion both arrive
        // here. Anything else gets an explicit error so the CLI never blocks
        // on a response we'll never send.
        "control_request" => {
            let request_id = value.get("request_id").cloned().unwrap_or(Value::Null);
            let request = value.get("request").unwrap_or(&Value::Null);
            let subtype = request.get("subtype").and_then(Value::as_str).unwrap_or("");
            if subtype == "elicitation" {
                park_elicitation(
                    store, conv, session_id, out_tx, cur_mode, acc, parked, request_id, request,
                );
                return;
            }
            if subtype != "can_use_tool" {
                tracing::debug!(session = %session_id, subtype = %subtype, "claude stream: unsupported control request — declining");
                let _ = out_tx.send(control_error(
                    &request_id,
                    &format!("workspacer does not support '{subtype}'"),
                ));
                return;
            }
            let tool = request
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let input = request.get("input").cloned().unwrap_or(Value::Null);
            if tool == "AskUserQuestion" {
                // A question for the human — queued as `Question` even under
                // yolo (auto-approving it without answers would be nonsense).
                let pid = pending_id(&request_id);
                let mut raw = input.clone();
                if let Some(obj) = raw.as_object_mut() {
                    obj.insert("pending_id".into(), json!(pid));
                }
                let questions = questions_from(&input);
                park(
                    store,
                    session_id,
                    cur_mode,
                    parked,
                    ParkedCanUse {
                        request_id,
                        input,
                        card: Pending::Question { questions, raw },
                        kind: ParkedKind::Question,
                    },
                );
                return;
            }
            if yolo.load(Ordering::Relaxed) {
                let _ = out_tx.send(control_success(
                    &request_id,
                    json!({ "behavior": "allow", "updatedInput": input }),
                ));
                return;
            }
            // Queued behind whatever is parked; shown when it is the head.
            let pid = pending_id(&request_id);
            park(
                store,
                session_id,
                cur_mode,
                parked,
                ParkedCanUse {
                    request_id,
                    input,
                    card: Pending::Approval {
                        tool: Some(tool.to_string()),
                        summary: approval_summary(request),
                        raw: approval_raw(request, &pid),
                    },
                    kind: ParkedKind::Approval,
                },
            );
        }
        _ => {
            // The async Agent/Task tool runs as a *background task*: the parent's
            // dispatch turn ends (emitting a `result`) while the subagent keeps
            // working, and a fresh turn resumes only once it drains. Track the
            // live task set so that turn-closing `result` doesn't flip the parent
            // idle mid-subagent — the real idle rides the trailing `result` after
            // the task set empties. (Verified against a CLI 2.1.204 capture.)
            // Only agent tasks hold busy; ambient tasks (background shells, …)
            // update the wire count and nothing else — see
            // [`background_tasks_changed`] for why.
            if let Some((agent_tasks, live_tasks)) = background_tasks_changed(value) {
                let was_holding = *bg_tasks_active;
                *bg_tasks_active = agent_tasks;
                store.set_background_tasks(session_id, live_tasks);
                if agent_tasks && *cur_mode == SessionMode::Input {
                    // A subagent is running while the parent looks idle (its own
                    // turn already closed) — reassert working. Guarded to Input so
                    // a parked approval/question is never clobbered.
                    apply_updates(
                        store,
                        conv,
                        session_id,
                        vec![AgentUpdate::Busy],
                        cur_mode,
                        acc,
                    );
                } else if was_holding && !agent_tasks && *idle_suppressed {
                    // The last busy-holding subagent drained and the parent's own
                    // `result` already had its Idle suppressed — pay the idle debt
                    // NOW. The trailing `result` usually does this, but when other
                    // ambient tasks (a background shell) keep the set non-empty
                    // the CLI never closes the set, and waiting latched the
                    // session busy. Guarded to Responding so a parked
                    // approval/question survives.
                    *idle_suppressed = false;
                    if *cur_mode == SessionMode::Responding {
                        apply_updates(
                            store,
                            conv,
                            session_id,
                            vec![AgentUpdate::Idle],
                            cur_mode,
                            acc,
                        );
                    }
                }
                return;
            }

            let is_result = value.get("type").and_then(Value::as_str) == Some("result");
            let abort_or_error = result_is_abort_or_error(value);
            // The turn our fallback interrupt aborted: our `now` message is
            // already queued behind it, so this is not the end of work.
            let owed_interrupt = is_result
                && std::mem::take(&mut totals.protocol.fallback_interrupt_owed)
                && value.get("terminal_reason").and_then(Value::as_str)
                    == Some("aborted_streaming");
            // Hold the turn-closing `result` busy iff a background SUBAGENT is
            // still running and this isn't an interrupt/error.
            let suppress_idle = is_result && *bg_tasks_active && !abort_or_error;
            if abort_or_error {
                *bg_tasks_active = false;
            }

            // A real turn-closing `result` drops any dead parked `can_use_tool`
            // requests so a later `/approve` or `/answer` can't answer a canceled
            // one. A mid-subagent dispatch `result` is NOT the end — keep the
            // parked cards.
            //
            // AskUserQuestion and approvals are dropped silently, as before the
            // queues merged: the CLI has already abandoned them. A parked MCP
            // elicitation is answered `cancel` — the CLI's own "nobody
            // answered" (what it returns itself on abort or closed input) — so
            // the MCP server is never left waiting on a dialog that is gone.
            if is_result && !suppress_idle {
                for dead in parked.drain(..) {
                    if matches!(dead.kind, ParkedKind::Elicitation(_)) {
                        let _ = out_tx.send(control_success(
                            &dead.request_id,
                            json!({ "action": "cancel" }),
                        ));
                    }
                }
            }
            let mut updates = translate(value, totals);
            complete_message(value, totals, conv, session_id, &mut updates);
            // The calls a Code Mode script made are main-thread work too, and
            // only `translate` knows which progress frames are theirs.
            let mut scripted = false;
            for update in &updates {
                if let AgentUpdate::ToolUse { id, .. } = update {
                    scripted |= totals.used.tool_call(id);
                }
            }
            if scripted {
                totals.used.publish(store, session_id);
            }
            // Text runs fold into one item here and in every client reading
            // the stream, so a reply that directly follows another starts a
            // paragraph of its own. Nothing stands between them when the
            // second answers a message steered into the first: that one was
            // echoed when it was sent.
            if totals.message_began {
                let text = updates.iter_mut().find_map(|update| match update {
                    AgentUpdate::AssistantText(text) => Some(text),
                    _ => None,
                });
                if let Some(text) = text {
                    totals.message_began = false;
                    if conv.ends_in_assistant_text(session_id) {
                        text.insert_str(0, "\n\n");
                    }
                }
            }
            if owed_interrupt {
                updates.retain(|u| !matches!(u, AgentUpdate::Idle | AgentUpdate::Interrupted));
            } else if suppress_idle {
                let before = updates.len();
                updates.retain(|u| !matches!(u, AgentUpdate::Idle));
                // Remember the swallowed Idle: the drain branch above owes it
                // back if the subagent finishes without a trailing `result`.
                if updates.len() < before {
                    *idle_suppressed = true;
                }
            } else if updates
                .iter()
                .any(|u| matches!(u, AgentUpdate::Busy | AgentUpdate::Idle))
            {
                // Fresh activity (a new turn's Busy) or a delivered Idle settles
                // the debt — a later subagent drain must not flip a LIVE turn
                // back to Input.
                *idle_suppressed = false;
            }
            // The init frame's inventory is names-only (translate is pure);
            // stamp file sizes on it here, where disk access is fine.
            for update in &mut updates {
                if let AgentUpdate::Capabilities(caps) = update {
                    enrich_inventory(caps, value.get("cwd").and_then(Value::as_str));
                }
            }
            if !updates.is_empty() {
                apply_updates(store, conv, session_id, updates, cur_mode, acc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    use crate::providers::Facade;

    /// Summarized thinking is requested only from a CLI known to take the
    /// flag, and never over a choice the user already made.
    #[test]
    fn thinking_display_is_summarized_unless_unknown_or_chosen() {
        let summarized = vec!["--thinking-display".to_string(), "summarized".to_string()];
        assert_eq!(
            thinking_display_args(Some((2, 1, 299)), &[], false),
            summarized
        );
        assert_eq!(
            thinking_display_args(Some((2, 1, 221)), &[], false),
            summarized
        );
        assert!(thinking_display_args(Some((2, 1, 220)), &[], false).is_empty());
        assert!(
            thinking_display_args(None, &[], false).is_empty(),
            "unknown CLI"
        );
        assert!(
            thinking_display_args(Some((2, 1, 299)), &[], true).is_empty(),
            "settings chose"
        );
        for chosen in [
            vec!["--thinking-display".to_string(), "omitted".to_string()],
            vec!["--thinking-display=omitted".to_string()],
            vec!["--thinking".to_string(), "disabled".to_string()],
            vec!["--thinking=disabled".to_string()],
        ] {
            assert!(
                thinking_display_args(Some((2, 1, 299)), &chosen, false).is_empty(),
                "{chosen:?}"
            );
        }
    }

    #[test]
    fn a_settings_file_naming_show_thinking_summaries_is_a_choice() {
        let dir = std::env::temp_dir().join(format!("claudemon-thinking-{}", uuid::Uuid::new_v4()));
        let project = dir.join("project");
        let root = dir.join("config");
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let env = HashMap::from([(
            "CLAUDE_CONFIG_DIR".to_string(),
            root.to_string_lossy().into_owned(),
        )]);
        let cwd = project.to_string_lossy().into_owned();
        assert!(!settings_choose_thinking_display(&cwd, &env, &[]));
        std::fs::write(root.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        assert!(!settings_choose_thinking_display(&cwd, &env, &[]));
        std::fs::write(
            project.join(".claude/settings.local.json"),
            r#"{"showThinkingSummaries":false}"#,
        )
        .unwrap();
        assert!(settings_choose_thinking_display(&cwd, &env, &[]));
        std::fs::remove_file(project.join(".claude/settings.local.json")).unwrap();
        std::fs::write(
            root.join("settings.json"),
            r#"{"showThinkingSummaries":true}"#,
        )
        .unwrap();
        assert!(settings_choose_thinking_display(&cwd, &env, &[]));
        std::fs::write(root.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        // A profile's `--settings`: inline JSON or a file.
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(settings_choose_thinking_display(
            &cwd,
            &env,
            &args(&["--settings", r#"{"showThinkingSummaries":false}"#])
        ));
        assert!(!settings_choose_thinking_display(
            &cwd,
            &env,
            &args(&["--settings", r#"{"model":"opus"}"#])
        ));
        let profile = dir.join("profile.json");
        std::fs::write(&profile, r#"{"showThinkingSummaries":true}"#).unwrap();
        assert!(settings_choose_thinking_display(
            &cwd,
            &env,
            &args(&[&format!("--settings={}", profile.display())])
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn live_effort_is_an_apply_flag_settings_request() {
        assert_eq!(
            effort_request("low"),
            json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "low" } })
        );
    }

    #[test]
    fn build_argv_pins_or_resumes() {
        let cfg = SpawnConfig {
            session_id: "sid-1".into(),
            cwd: "/w".into(),
            bin: "claude".into(),
            model: Some("haiku".into()),
            effort: Some("xhigh".into()),
            permission_mode: Some("plan".into()),
            resume: None,
            fork_session: false,
            resume_at: None,
            extra_args: vec!["--fallback-model".into(), "sonnet".into()],
            env: HashMap::new(),
            yolo: true,
            facade: Facade::default(),
            outside: None,
        };
        let argv = build_argv(&cfg);
        let joined = argv.join(" ");
        assert!(joined.contains("--print --input-format stream-json --output-format stream-json"));
        assert!(joined.contains("--permission-prompt-tool stdio"));
        assert!(joined.contains("--session-id sid-1"));
        assert!(joined.contains("--model haiku"));
        assert!(joined.contains("--effort xhigh"));
        assert!(joined.contains("--permission-mode plan"));
        assert!(joined.contains("--dangerously-skip-permissions"));
        assert!(joined.ends_with("--fallback-model sonnet"));

        let resumed = build_argv(&SpawnConfig {
            resume: Some("old-id".into()),
            yolo: false,
            model: None,
            permission_mode: None,
            extra_args: vec![],
            ..cfg
        });
        let joined = resumed.join(" ");
        assert!(joined.contains("--resume old-id"));
        assert!(!joined.contains("--session-id"));
        assert!(!joined.contains("--dangerously-skip-permissions"));
        assert!(!joined.contains("--fork-session"));
    }

    /// Every stream session asks the CLI to acknowledge its user messages
    /// (their uuids are what `rewind_files` takes), and a fork resumes the
    /// source into a NEW session pinned to the row id.
    #[test]
    fn argv_replays_user_messages_and_forks_into_the_row_id() {
        let cfg = SpawnConfig {
            session_id: "new-row".into(),
            cwd: "/w".into(),
            bin: "claude".into(),
            model: None,
            effort: None,
            permission_mode: None,
            resume: None,
            fork_session: false,
            resume_at: None,
            extra_args: vec![],
            env: HashMap::new(),
            yolo: false,
            facade: Facade::default(),
            outside: None,
        };
        assert!(build_argv(&cfg).contains(&"--replay-user-messages".to_string()));
        let joined = build_argv(&SpawnConfig {
            resume: Some("source".into()),
            fork_session: true,
            resume_at: Some("entry-before".into()),
            ..cfg.clone()
        })
        .join(" ");
        assert!(joined.contains(
            "--resume source --fork-session --session-id new-row --resume-session-at entry-before"
        ));
        // A whole-conversation fork has no cut point.
        let joined = build_argv(&SpawnConfig {
            resume: Some("source".into()),
            fork_session: true,
            ..cfg
        })
        .join(" ");
        assert!(joined.contains("--resume source --fork-session --session-id new-row"));
        assert!(!joined.contains("--resume-session-at"));
    }

    /// The role instructions ride Claude's system prompt exactly once,
    /// joined after any fragment the caller's args already carry.
    #[test]
    fn instructions_join_the_system_prompt_exactly_once() {
        let preamble = "You are running inside Workspacer session s1.\nDOCTRINE\n\nRULES";
        let count = |argv: &[String]| {
            argv.iter()
                .filter(|a| *a == "--append-system-prompt")
                .count()
        };
        let cfg = SpawnConfig {
            session_id: "s1".into(),
            cwd: "/w".into(),
            bin: "claude".into(),
            model: None,
            effort: None,
            permission_mode: None,
            resume: None,
            fork_session: false,
            resume_at: None,
            extra_args: vec!["--plugin-dir".into(), "/skills".into()],
            env: HashMap::new(),
            yolo: false,
            facade: Facade {
                mcp_url: None,
                instructions: Some(preamble.into()),
            },
            outside: None,
        };
        let argv = build_argv(&cfg);
        assert_eq!(count(&argv), 1);
        assert!(argv.ends_with(&[
            "--plugin-dir".into(),
            "/skills".into(),
            "--append-system-prompt".into(),
            preamble.into()
        ]));

        // A profile's prompt (both spellings) is kept, in order, ahead of it.
        let args =
            |extra: &[&str]| -> Vec<String> { extra.iter().map(|a| a.to_string()).collect() };
        let argv = with_system_prompt(
            &args(&[
                "--append-system-prompt",
                "PROFILE",
                "--append-system-prompt=MORE",
                "--x",
            ]),
            Some(preamble),
        );
        assert_eq!(
            argv,
            args(&[
                "--x",
                "--append-system-prompt",
                &format!("PROFILE\n\nMORE\n\n{preamble}")
            ])
        );
        // The hub already put the same text in the args: not a second copy.
        let argv = with_system_prompt(
            &args(&["--append-system-prompt", &format!("PROFILE\n\n{preamble}")]),
            Some(preamble),
        );
        assert_eq!(argv[1].matches(preamble).count(), 1);
        assert_eq!(count(&argv), 1);
        // A valueless flag does not swallow the next one.
        assert_eq!(
            with_system_prompt(&args(&["--append-system-prompt", "--y"]), Some("P")),
            args(&["--y", "--append-system-prompt", "P"])
        );
        // No instructions: the args pass through untouched.
        let verbatim = args(&["--append-system-prompt", "A", "--append-system-prompt", "B"]);
        assert_eq!(with_system_prompt(&verbatim, None), verbatim);
        assert_eq!(with_system_prompt(&verbatim, Some("  ")), verbatim);
    }
}
