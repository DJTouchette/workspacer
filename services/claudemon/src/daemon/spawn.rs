//! `POST /sessions/spawn` — spawn a command in a PTY *inside* the daemon.
//!
//! The daemon pre-assigns a UUID, registers it as a "pending spawn" keyed by
//! cwd, and wires up the PTY's reader/writer to the same per-session output
//! buffer + bytes broadcast that `wrapper_ws` uses for external wrappers.
//!
//! When claude later posts `SessionStart` with its own session_id, the store
//! aliases that id to ours (see `SessionStore::ingest`), so every endpoint
//! that takes a session_id keeps working — clients only ever see the id we
//! handed back from this endpoint.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use portable_pty::PtySize;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::protocol::WrapperMessage;
use crate::session::store::WrapperHandle;
use crate::session::{windows::normalize_model_input, ConversationStore, Provider, SessionStore};
use crate::wrapper::pty;

#[cfg(any(windows, test))]
#[path = "pty_output.rs"]
mod pty_output;

#[derive(Debug, Deserialize)]
pub struct SpawnPayload {
    /// Command + args, e.g. `["claude", "--resume", "..."]`.
    pub argv: Vec<String>,
    /// Working directory for the child.
    pub cwd: String,
    /// PTY dimensions. Defaults to 80x24 if omitted.
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    /// Extra env vars merged on top of the daemon's environment.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Caller-pinned session id. When the caller launches
    /// `claude --session-id <uuid>` it passes the same uuid here, so our id,
    /// claude's id, and the transcript filename (`<uuid>.jsonl`) all agree — no
    /// cwd-based alias guessing, correct even with many sessions in one cwd.
    #[serde(default)]
    pub session_id: Option<String>,
    /// When set (e.g. `"codex"`), this PTY is a managed agent's own TUI and we
    /// additionally tail its rollout transcript to drive the GUI conversation
    /// view — a "hybrid" session that has both a terminal and a structured GUI.
    #[serde(default)]
    pub rollout_provider: Option<String>,
    /// The agent's FIRST PROMPT, delivered as part of the spawn rather than by
    /// a second call after the id comes back. See
    /// [`SessionStore::queue_first_message`] for why the two-call form races.
    #[serde(default)]
    pub first_message: Option<String>,
    /// The model string this session was ASKED for, when the caller knows it.
    ///
    /// Preferred over sniffing `--model` off [`Self::argv`], because argv only
    /// carries it when someone spelled it out: a RESUME re-uses the prior
    /// life's model without re-stating it, and a spawn whose model came from
    /// config used to reach the CLI as its own internal default and never
    /// appear on the command line at all. Those are precisely the sessions with
    /// the most history to mis-measure.
    ///
    /// It matters because Claude Code STRIPS the `[1m]` marker from the model
    /// id it writes into the transcript, so this string is the only carrier of
    /// a 1M choice until the provider reports a window of its own — seconds
    /// away on the PTY path, a whole turn away on the stream one.
    #[serde(default)]
    pub model: Option<String>,
    /// Canonical provider identity. `model` remains the executable legacy
    /// companion so an older daemon still launches the same selection.
    #[serde(default)]
    pub model_identity: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
}

/// The value of a `--model` flag in a spawn's argv, in either spelling
/// (`--model x` / `--model=x`). The FALLBACK behind [`SpawnPayload::model`],
/// for callers that only send a command line: the model is exactly what says
/// whether this session runs a 1M window (`opus[1m]`), so read it off argv
/// rather than lose it.
fn model_from_argv(argv: &[String], provider: &str) -> Option<String> {
    let mut model = None;
    match provider.to_ascii_lowercase().as_str() {
        "claude" => {
            for (index, arg) in argv.iter().enumerate() {
                if let Some(value) = arg.strip_prefix("--model=") {
                    let value = value.trim();
                    if !value.is_empty() {
                        model = Some(value.to_string());
                    }
                } else if arg == "--model" {
                    let value = argv.get(index + 1).map(String::as_str).unwrap_or("");
                    let value = value.trim();
                    if !value.is_empty() && !value.starts_with('-') {
                        model = Some(value.to_string());
                    }
                }
            }
        }
        "codex" => {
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
        }
        _ => {}
    }
    model
}

/// Make the executable argv agree with the validated wire. This is required
/// for a new pair-only sender: canonical fields are authoritative, but the
/// provider process still consumes its own executable spelling (`--model` for
/// Claude, `-c model=...` for the Codex rollout TUI).
fn set_model_in_argv(argv: &mut Vec<String>, provider: &str, model: &str) {
    let mut out = Vec::with_capacity(argv.len() + 2);
    let mut index = 0;
    match provider.to_ascii_lowercase().as_str() {
        "claude" => {
            while index < argv.len() {
                let arg = &argv[index];
                if arg == "--model" {
                    // Remove its value only when it really has one. A malformed
                    // `--model --verbose` must not eat the unrelated flag.
                    if argv
                        .get(index + 1)
                        .is_some_and(|value| !value.starts_with('-'))
                    {
                        index += 1;
                    }
                } else if !arg.starts_with("--model=") {
                    out.push(arg.clone());
                }
                index += 1;
            }
            out.extend(["--model".to_string(), model.to_string()]);
        }
        "codex" => {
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
        }
        // No other provider currently uses the PTY rollout route. Most
        // importantly, never inject Claude's flag into an opaque provider.
        _ => return,
    }
    *argv = out;
}

/// Make Codex's documented spawn-time context override agree with the wire.
fn set_context_window_in_argv(argv: &mut Vec<String>, provider: &str, window: Option<u64>) {
    if !provider.eq_ignore_ascii_case("codex") {
        return;
    }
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

fn context_window_for_spawn(requested: Option<u64>, persisted: Option<u64>) -> Option<u64> {
    requested.or(persisted)
}

/// The managed Codex ingress is a second spawn surface: direct clients can
/// omit both model and contextWindow, and still need the contract's fresh-life
/// request. A resume is intentionally excluded; a pre-feature session has no
/// persisted request and must stay on the provider's own default.
fn managed_codex_context_window_for_spawn(
    requested: Option<u64>,
    persisted: Option<u64>,
    is_resume: bool,
) -> Option<u64> {
    requested
        .or(persisted)
        .or_else(|| (!is_resume).then_some(crate::session::windows::DEFAULT_CODEX_CONTEXT_WINDOW))
}

/// Reject a working directory no child could actually start in — the daemon-side
/// backstop under the desktop's own pre-flight (`main/lib/spawnCwd.ts`).
///
/// Neither route notices this on its own, and each fails to notice differently:
///
///   - `handle_managed` registers the session id and answers 200 while the
///     adapter boots in a background task, so a launch that never happens
///     surfaces as a `warn` line and a row that is already `Stopped`.
///   - `handle` LOOKS synchronous, but `spawn_command` forks — the chdir runs in
///     the CHILD, so the parent takes an `Ok` handle to a process that is already
///     dead, answers 200, and the row is gone by the time the caller asks for it.
///
/// Either way the caller is handed a session id for an agent that never existed,
/// and every message to it comes back `409 session has ended` (or a 404). The
/// desktop pre-flights this now, but it is not the only client: the brain, the
/// TUI, and any MCP-facade dispatch reach these routes directly.
///
/// `~` is the spelling that actually arrives. BINDING DECISION 1 means no layer
/// between a config field and this one expands it (`normalizeSpawnCwd` and the
/// brain's `normalizeCwd` both pass it through verbatim and are pinned that way
/// by contracts/path-containment-cases.json), so a fleet root a person typed as
/// `~/` reaches here as a directory literally named `~`. This function does not
/// expand it either — the rule stands; it just refuses it where the caller can
/// still be told why.
fn cwd_problem(cwd: &str) -> Option<String> {
    let ok = std::fs::metadata(cwd).map(|m| m.is_dir()).unwrap_or(false);
    if ok {
        return None;
    }
    // Named explicitly: "~" looks like a valid path to whoever typed it, so the
    // message has to say why it is not, rather than only that it is not.
    let hint = if cwd.starts_with('~') {
        " (a leading \"~\" is not expanded here — send an absolute path)"
    } else {
        ""
    };
    Some(format!("cwd is not an existing directory: {cwd}{hint}"))
}

pub async fn handle(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<crate::store::Db>,
    Json(mut payload): Json<SpawnPayload>,
) -> impl IntoResponse {
    if payload.argv.is_empty() {
        return (StatusCode::BAD_REQUEST, "argv must not be empty").into_response();
    }
    // Before the fork, which is the only place this can still be reported.
    if let Some(problem) = cwd_problem(&payload.cwd) {
        return (StatusCode::BAD_REQUEST, problem).into_response();
    }
    let _worktree_admission = match super::worktree_admission::WorktreeAdmission::acquire(&payload.cwd) {
        Ok(guard) => guard,
        Err(err) => return (StatusCode::CONFLICT, format!("Worktree maintenance or another launch is in progress, or its admission lock is unavailable; retry the spawn after it finishes: {err}")).into_response(),
    };

    let input_provider = payload.rollout_provider.as_deref().unwrap_or("claude");
    let argv_model = model_from_argv(&payload.argv, input_provider);
    let legacy_model = payload
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .or(argv_model.as_deref());
    let persisted_selection = match normalize_model_input(
        input_provider,
        legacy_model,
        payload.model_identity.as_deref(),
        payload.context_window,
    ) {
        Ok(selection) => selection,
        Err(err) => return (StatusCode::BAD_REQUEST, err.code()).into_response(),
    };
    if let Some(selection) = &persisted_selection {
        set_model_in_argv(&mut payload.argv, input_provider, &selection.legacy_model);
    }

    // Prefer the caller-pinned id (matches `claude --session-id <uuid>`); fall
    // back to a fresh one for callers that don't pin (e.g. plain shells).
    let session_id = payload
        .session_id
        .clone()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let prior_context_window = store
        .requested_model_selection(&session_id)
        .and_then(|selection| selection.selection.context_window);
    let effective_context_window =
        context_window_for_spawn(payload.context_window, prior_context_window);
    set_context_window_in_argv(&mut payload.argv, input_provider, effective_context_window);
    if is_claude_argv(&payload.argv, payload.rollout_provider.as_deref()) {
        if let Some(source) = resume_from_argv(&payload.argv) {
            restore_history_transcript(&db, &source).await;
        }
        attach_launch_hooks(&mut payload).await;
    }
    match store.engines.start_pty(
        &store,
        &conv,
        &db,
        &session_id,
        payload,
        persisted_selection,
    ) {
        Ok(response) => response,
        Err(err) => (StatusCode::SERVICE_UNAVAILABLE, err.to_string()).into_response(),
    }
}

/// Point a PTY Claude launch at our hooks through its own `--settings` (see
/// [`super::init::launch_settings`]): HTTP hooks when the CLI has them, so no
/// hook starts a process, else the curl command. The hooks are this session's
/// state machine; nothing global carries them any more. A failure leaves the
/// launch as asked, unobserved rather than refused.
async fn attach_launch_hooks(payload: &mut SpawnPayload) {
    let Some((port, dir)) = super::HOOK_LAUNCH.read().unwrap().clone() else {
        return;
    };
    let version =
        crate::providers::claude_stream::cli_version(&payload.argv[0], &payload.cwd, &payload.env)
            .await;
    let http = version.is_some_and(|version| version >= super::init::HTTP_HOOKS_SINCE);
    let (mut argv, cwd, env) = (
        payload.argv.clone(),
        payload.cwd.clone(),
        payload.env.clone(),
    );
    let built = tokio::task::spawn_blocking(move || {
        super::init::strip_legacy_for(&env);
        super::init::launch_settings(&mut argv, &cwd, &env, &dir, port, http).map(|_| argv)
    })
    .await;
    match built {
        Ok(Ok(argv)) => payload.argv = argv,
        Ok(Err(err)) => tracing::warn!(?err, "PTY launch runs without claudemon hooks"),
        Err(err) => tracing::warn!(?err, "PTY launch hook settings task failed"),
    }
}

/// Whether a PTY spawn's argv launches Claude Code itself (`claude`,
/// `claude.exe`, `/path/to/claude`), not a shell or another agent's TUI.
fn is_claude_argv(argv: &[String], rollout_provider: Option<&str>) -> bool {
    rollout_provider.is_none()
        && argv.first().is_some_and(|bin| {
            // Either separator: a Windows caller's path reaches every host.
            let name = bin.rsplit(['/', '\\']).next().unwrap_or(bin);
            let stem = name.split_once('.').map_or(name, |(stem, _)| stem);
            stem.eq_ignore_ascii_case("claude")
        })
}

/// The env a PTY child gets on top of the daemon's: the caller's, plus — for
/// Claude Code — the task-tool opt-in the stream driver sets
/// (`CLAUDE_CODE_ENABLE_TODO_TOOLS=1`; without it TaskCreate/TaskUpdate are
/// absent and the transcript's task fold never fills the plan). Never over a
/// value the caller or the daemon's own environment already chose.
fn pty_child_env(
    argv: &[String],
    rollout_provider: Option<&str>,
    env: &HashMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> HashMap<String, String> {
    let mut env = env.clone();
    if is_claude_argv(argv, rollout_provider) {
        if let Some((key, value)) = crate::providers::claude_stream::todo_tools_env(&env, inherited)
        {
            env.insert(key.into(), value.into());
        }
    }
    env
}

pub(crate) fn start_native_pty(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &crate::store::Db,
    session_id: &str,
    payload: SpawnPayload,
    persisted_selection: Option<crate::session::windows::PersistedModelSelection>,
) -> axum::response::Response {
    let session_id = session_id.to_string();
    let cwd = payload.cwd.clone();
    let cols = payload.cols.unwrap_or(80);
    let rows = payload.rows.unwrap_or(24);

    // A profile spawn's CLAUDE_CONFIG_DIR moves this session's transcript out of
    // ~/.claude/projects; tell the transcript reader about that root so its
    // containment check doesn't refuse our own child's file.
    crate::session::transcript::allow_spawn_env(&payload.env);
    let env = pty_child_env(
        &payload.argv,
        payload.rollout_provider.as_deref(),
        &payload.env,
        std::env::var_os(crate::providers::claude_stream::TODO_TOOLS_ENV),
    );

    let pty_handle = match pty::spawn(
        &payload.argv,
        &cwd,
        PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        },
        &env,
    ) {
        Ok(h) => Arc::new(h),
        Err(err) => {
            tracing::error!(?err, "spawn failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("spawn failed: {err}"),
            )
                .into_response();
        }
    };

    // daemon → child input pump (mpsc<WrapperMessage> → PTY)
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<WrapperMessage>();
    let pty_for_input = pty_handle.clone();
    let input_task = tokio::spawn(async move {
        while let Some(msg) = input_rx.recv().await {
            match msg {
                WrapperMessage::Input { bytes } => {
                    if let Ok(decoded) = B64.decode(bytes.as_bytes()) {
                        if let Err(err) = pty::write_bytes(&pty_for_input, &decoded).await {
                            // A failed write means input (possibly a chat send
                            // the store already reported delivered) was lost —
                            // make it visible instead of vanishing.
                            tracing::warn!(?err, len = decoded.len(), "PTY input write failed");
                        }
                    }
                }
                WrapperMessage::Signal { signal } => match signal {
                    // Interactive interrupt: Ctrl-C byte through the tty.
                    crate::protocol::Signal::Sigint => {
                        let _ = pty::write_bytes(&pty_for_input, b"\x03").await;
                    }
                    // Terminate / kill: real process signal so a runaway session stops.
                    other => {
                        if let Err(err) = pty::signal_child(&pty_for_input, other) {
                            tracing::warn!(?err, "signal delivery failed");
                        }
                    }
                },
                WrapperMessage::Resize { cols, rows } => {
                    let _ = pty::resize(&pty_for_input, cols, rows).await;
                }
                _ => {}
            }
        }
    });

    // child → store output pump (PTY → output buffer + bytes broadcast)
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    if let Err(err) = pty::start_reader(&pty_handle, out_tx) {
        tracing::error!(?err, "start_reader failed");
        // Kill the child and abort the input pump so nothing leaks.
        let _ = pty::signal_child(&pty_handle, crate::protocol::Signal::Sigkill);
        input_task.abort();
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not start PTY reader",
        )
            .into_response();
    }
    let store_for_reader = store.clone();
    let session_for_reader = session_id.clone();
    let cwd_for_reader = cwd.clone();
    // This spawn's identity. A restart reuses the session id, so by the time this
    // reader sees EOF the store may already belong to a newer child — the teardown
    // below is gated on still owning both the generation and the PTY handle.
    let generation = store.claim_generation(&session_id);
    let handle_for_reader = pty_handle.clone();
    tokio::spawn(async move {
        #[cfg(windows)]
        let mut exit_drain = pty_output::ExitDrain::new();
        loop {
            #[cfg(windows)]
            let chunk = exit_drain
                .recv(&mut out_rx, || pty::has_exited(&handle_for_reader))
                .await;
            #[cfg(not(windows))]
            let chunk = out_rx.recv().await;
            let Some(chunk) = chunk else { break };
            store_for_reader
                .record_output(&session_for_reader, &chunk)
                .await;
        }
        // EOF, or positively observed Windows child exit plus the final drain.
        // ConPTY may hold its output pipe open until our master is dropped.
        // Reap the child (so it doesn't linger as a zombie)
        // and make sure we don't leak a pending spawn entry if SessionStart never
        // fired (e.g. claude crashed at startup).
        store_for_reader.reap_pty_owned(&session_for_reader, &handle_for_reader);
        if store_for_reader.is_resumable(&session_for_reader) {
            // The session was actually used. Drop the live plumbing but KEEP the
            // row: `SessionEnd` already marked it Stopped and the desktop lists
            // it as resumable. Deleting it here raced the post-terminate refetch
            // burst and made a quit agent disappear from Recent/History.
            store_for_reader.release_spawn(&session_for_reader, &cwd_for_reader, generation);
        } else {
            // Never bound to a real agent — nothing to resume, so drop it whole.
            store_for_reader.drop_pending_spawn(&session_for_reader, &cwd_for_reader, generation);
        }
        if let Some(scope) = &store_for_reader.execution_scope {
            scope.finish();
        }
        tracing::info!(session = %session_for_reader, generation, "in-daemon PTY reader ended");
    });

    store.register_pty(&session_id, pty_handle.clone());
    store.register_spawn(&session_id, &cwd, WrapperHandle { tx: input_tx });
    // Which ACCOUNT this session bills against, recorded from the spawn env at
    // the one moment it is known for certain. Deriving it later from the
    // transcript path works only while nothing has resolved that path, and a
    // profile's `projects` is a symlink at the shared one — so a `realpath`
    // anywhere upstream would silently merge two logins' usage. See
    // `account_usage::root_from_spawn_env`.
    store.set_config_root(
        &session_id,
        &crate::session::account_usage::root_from_spawn_env(&payload.env),
    );
    // The caller's own answer first, argv only as a fallback — see
    // `SpawnPayload::model`. Recorded unconditionally when either is present:
    // the guard used to be "a model appeared on argv", which is empty for every
    // resume and for every spawn that let the CLI pick.
    if let Some(selection) = &persisted_selection {
        store.set_requested_model_selection(&session_id, selection);
        db.note_requested_model_selection(&session_id, selection);
    }
    store.note_term_size(&session_id, cols, rows);
    // Queued BEFORE the 200 below, so the caller never has to send it itself
    // and never has to guess when the TUI is ready for it. A fresh PTY row is
    // `Unknown`, so this rides the existing cold-start ladder: flushed on the
    // first `Input` transition, settled past the composer redraw, then
    // submit-verified.
    let first_message_queued = payload
        .first_message
        .as_deref()
        .is_some_and(|text| store.queue_first_message(&session_id, text));
    tracing::info!(%session_id, %cwd, argv=?payload.argv, first_message_queued, "spawned in-daemon PTY");

    // Hybrid agents (e.g. Codex): the PTY above is the agent's own TUI (the Term
    // view); additionally tail its rollout transcript so the GUI conversation
    // view is populated from the same live session.
    if payload.rollout_provider.as_deref() == Some("codex") {
        crate::providers::codex_rollout::spawn_tailer(
            store.clone(),
            conv.clone(),
            session_id.clone(),
            cwd.clone(),
        );
    }

    // `first_message_queued` is the caller's CONFIRMATION that the prompt was
    // accepted for delivery. Reported rather than assumed: a client talking to
    // a daemon that predates the field would otherwise take a plain 200 as
    // "dispatched" and leave a worker idle with no prompt.
    Json(json!({
        "session_id": session_id,
        "cwd": cwd,
        "first_message_queued": first_message_queued,
    }))
    .into_response()
}

/// `POST /sessions/spawn-managed` — spawn a *managed* (adapter-driven) session.
///
/// Unlike `/sessions/spawn` (a PTY), this runs a provider's own machine
/// interface and translates its events into the session model. Currently only
/// `opencode` (drives `opencode serve` + its `/event` SSE). The session id is
/// registered up front and returned immediately; the adapter boots in the
/// background, so the UI shows the agent while the server starts.
#[derive(Debug, Deserialize)]
pub struct SpawnManagedPayload {
    /// Provider backend: `opencode`, `codex`, `pi`, or `claude` (the headless
    /// stream-json transport — the PTY path stays on `/sessions/spawn`).
    /// Any string parses; one with no managed adapter is refused with 400.
    pub provider: crate::session::state::Provider,
    /// Working directory for the agent.
    pub cwd: String,
    /// Optional model override (provider-specific id).
    #[serde(default)]
    pub model: Option<String>,
    /// Canonical provider identity + optional selected window. `model` is kept
    /// as the old-daemon/provider compatibility spelling.
    #[serde(default)]
    pub model_identity: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    /// Optional reasoning-effort level. Codex maps it to the
    /// `model_reasoning_effort` config override; other providers ignore it.
    #[serde(default)]
    pub effort: Option<String>,
    /// Resolved launcher binary (the desktop resolves it on PATH); falls back to
    /// the provider name.
    #[serde(default)]
    pub bin: Option<String>,
    /// YOLO / skip-approvals: auto-approve every command and file change instead
    /// of surfacing them for the user's decision.
    #[serde(default)]
    pub yolo: bool,
    /// Workspacer MCP facade URL to register with the provider (supervisors).
    #[serde(default)]
    pub mcp: Option<String>,
    /// Role instructions to prepend to the agent's first turn (supervisors).
    #[serde(default)]
    pub instructions: Option<String>,
    /// Caller-pinned session id, so every client converges on one card.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Codex only: `"stream"` runs headless (GUI-only, no native TUI PTY — the
    /// daemon starts the thread itself via `thread/start`), mirroring Claude's
    /// stream transport. Anything else (or absent) is the default hybrid.
    #[serde(default)]
    pub transport: Option<String>,
    /// Claude only: initial permission mode, in the CLI's own vocabulary
    /// (`acceptEdits`, `plan`, `bypassPermissions`, …) — `--permission-mode`.
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Claude only: resume this prior session (`--resume <id>`) instead of
    /// starting fresh with a pinned id.
    #[serde(default)]
    pub resume: Option<String>,
    /// Claude / Codex: with `resume` naming the SOURCE session, fork it into
    /// a new session (its own id, freshly minted unless `session_id` pins
    /// one) instead of continuing it. Claude: `--resume <source>
    /// --fork-session --session-id <new>`; Codex: `thread/fork`.
    #[serde(default)]
    pub fork: bool,
    /// With `fork`: continue from BEFORE this user message (the `uuid` its
    /// conversation item carries). Absent = fork the whole conversation.
    #[serde(default)]
    pub fork_before: Option<String>,
    /// Resolved by `handle_managed` for a fork; never on the wire.
    #[serde(skip)]
    pub fork_plan: Option<ForkPlan>,
    /// Extra argv appended verbatim, for EVERY harness that takes profiles —
    /// Claude's `--settings`, `codex -p <preset>`, and any hand-written
    /// `extraArgs` a profile carries.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Extra skill directories for this session only — Workspacer's role skills
    /// for Codex, applied to the session's app-server (`skills/extraRoots/set`).
    /// Other adapters ignore them; the launcher's instructions name the files.
    #[serde(default)]
    pub skill_roots: Vec<String>,
    /// Codex only: the `codex.experimentalApi` opt-in (default off). Turns on
    /// `capabilities.experimentalApi` and the experimental extras —
    /// background-terminal stop/list and plan (collaboration) mode.
    #[serde(default)]
    pub codex_experimental_api: bool,
    /// Extra env vars merged on top of the daemon's environment: a profile's
    /// config root under whichever name its harness uses (`CLAUDE_CONFIG_DIR`
    /// / `CODEX_HOME` / `COPILOT_HOME`), plus Copilot's resolved auth token.
    /// Same semantics as `/sessions/spawn`'s `env`.
    ///
    /// BOTH FIELDS WERE CLAUDE-ONLY, and only by omission. They were forwarded
    /// into the `"claude"` arm below and nowhere else, so a Codex or Copilot
    /// profile configured the Settings form, the spawn picker and this payload
    /// — and changed nothing about the process that ran. The desktop half was
    /// correct and pinned by managedSpawn.test.ts the whole time; this is the
    /// half that was missing.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// The agent's FIRST PROMPT, delivered as part of the spawn rather than by
    /// a second call after the id comes back.
    ///
    /// DISTINCT FROM `instructions`, deliberately. `instructions` is a passive
    /// PREFIX: every adapter holds it in a `pending_instructions` slot and
    /// `with_instructions` prepends it to the first prompt the session
    /// receives — it never starts a turn on its own. So the two cannot be one
    /// field: a dispatch put in `instructions` would sit in that slot forever,
    /// waiting for a prompt that is the very thing it was meant to be. Riding
    /// the normal prompt channel also gets the ordering right for free — the
    /// facade role note and the `wks-result` contract are prepended to this
    /// text, once, in one turn.
    #[serde(default)]
    pub first_message: Option<String>,
}

/// Put a session's history transcript copy back at the provider's path when
/// the provider has deleted its own (see `store::history::restore_before_resume`).
/// Best-effort: a failed restore leaves the resume to fail or start fresh
/// exactly as it would have without history.
async fn restore_history_transcript(db: &crate::store::Db, session_id: &str) {
    let (db, id) = (db.clone(), session_id.to_owned());
    match tokio::task::spawn_blocking(move || {
        crate::store::history::restore_before_resume(&db, &id)
    })
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => {
            tracing::warn!(?err, session = %session_id, "restoring history transcript failed")
        }
        Err(err) => tracing::warn!(?err, "history transcript restore task panicked"),
    }
}

/// The session a Claude PTY argv resumes: `--resume <id>` or `--resume=<id>`.
fn resume_from_argv(argv: &[String]) -> Option<String> {
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        if arg == "--resume" || arg == "-r" {
            return args.next().filter(|id| !id.starts_with('-')).cloned();
        }
        if let Some(id) = arg.strip_prefix("--resume=") {
            return Some(id.to_owned());
        }
    }
    None
}

pub async fn handle_managed(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<crate::store::Db>,
    Json(mut payload): Json<SpawnManagedPayload>,
) -> impl IntoResponse {
    if !matches!(
        payload.provider.as_str(),
        "opencode" | "codex" | "copilot" | "pi" | "claude" | "antigravity"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            format!("unsupported managed provider: {}", payload.provider),
        )
            .into_response();
    }
    // Before the session id is minted and registered: the 200 below is not a
    // statement that the agent started, so an unusable cwd has to be refused
    // here or it becomes a card nobody can talk to.
    if let Some(problem) = cwd_problem(&payload.cwd) {
        return (StatusCode::BAD_REQUEST, problem).into_response();
    }
    let _worktree_admission = match super::worktree_admission::WorktreeAdmission::acquire(&payload.cwd) {
        Ok(guard) => guard,
        Err(err) => return (StatusCode::CONFLICT, format!("Worktree maintenance or another launch is in progress, or its admission lock is unavailable; retry the spawn after it finishes: {err}")).into_response(),
    };
    // Default before normalization/persistence so direct, model-less managed
    // Codex callers receive the same request as desktop and hub callers.
    // `normalize_model_input` permits this Codex-only model-less pair.
    if payload.provider == Provider::Codex {
        payload.context_window = managed_codex_context_window_for_spawn(
            payload.context_window,
            None,
            payload.resume.is_some(),
        );
    }
    let persisted_selection = match normalize_model_input(
        payload.provider.as_str(),
        payload.model.as_deref(),
        payload.model_identity.as_deref(),
        payload.context_window,
    ) {
        Ok(selection) => selection,
        Err(err) => return (StatusCode::BAD_REQUEST, err.code()).into_response(),
    };
    // Canonical-only new clients still need an executable provider spelling;
    // old clients already supplied the same value in `model`.
    if let Some(selection) = &persisted_selection {
        payload.model = Some(selection.legacy_model.clone());
    }
    // Resuming a claude stream session keeps the CLI's *prior* session id (see
    // the claude_stream module contract — `--resume` is not re-pinnable), so an
    // unpinned resume must reuse that id as the row id: otherwise every hook
    // arrives under the prior id and drives a stale/ghost PTY row while the
    // stream row never sees its transcript_path.
    // A fork is a NEW session: it never takes the source's id.
    let session_id = payload
        .session_id
        .clone()
        .or_else(|| payload.resume.clone().filter(|_| !payload.fork))
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    // A resume or fork reads the source's provider transcript. If the provider
    // has since deleted it, put the history copy back first.
    if let Some(source) = payload.resume.as_deref() {
        restore_history_transcript(&db, source).await;
    }
    if payload.fork {
        if payload.resume.as_deref() == Some(session_id.as_str()) {
            return (StatusCode::BAD_REQUEST, "a fork needs its own session id").into_response();
        }
        match resolve_fork(&store, &conv, &payload).await {
            Ok(plan) => payload.fork_plan = Some(plan),
            Err((status, problem)) => return (status, problem).into_response(),
        }
    }
    // A caller-pinned id (or a resume id) becomes a filesystem sink downstream:
    // the codex-thread sidecar filename, pi's `-e` extension temp file, the
    // `mcp/ask/<id>` url, and the `--session-id` argv. Gate it with the exact
    // containment the read routes enforce, so a `..` id can't escape those roots
    // or forge argv/urls. A freshly minted UUID always passes.
    if !crate::daemon::api::valid_session_id(&session_id) {
        return (StatusCode::BAD_REQUEST, "invalid session_id").into_response();
    }
    let bin = payload
        .bin
        .clone()
        // The hub always sends the launcher it resolved; a caller that omits
        // it gets the same rule the hub would have used.
        .unwrap_or_else(|| resolve_provider_bin(payload.provider.as_str()));
    // Same as the PTY path: a profile config dir relocates the transcript root.
    crate::session::transcript::allow_spawn_env(&payload.env);

    let registry = store.engines.clone();
    let pinned = match db.execution_lease(&session_id) {
        Ok(pinned) => pinned,
        Err(err) => return (StatusCode::CONFLICT, err.to_string()).into_response(),
    };
    let source_pin = match payload.resume.as_deref() {
        Some(source) => match db.execution_lease(source) {
            Ok(pin) => pin,
            Err(err) => return (StatusCode::CONFLICT, err.to_string()).into_response(),
        },
        None => None,
    };
    let prepared =
        match registry.prepare_resume(pinned.as_ref(), source_pin.as_ref(), &payload, &bin) {
            Ok(prepared) => prepared,
            Err(err) => return (StatusCode::SERVICE_UNAVAILABLE, err.to_string()).into_response(),
        };
    let first_message_queued = match registry.start(
        prepared,
        &store,
        &conv,
        &db,
        &session_id,
        payload,
        bin,
        persisted_selection,
    ) {
        Ok(queued) => queued,
        Err(err) => return (StatusCode::CONFLICT, err.to_string()).into_response(),
    };

    tracing::info!(%session_id, first_message_queued, "spawned managed session");

    // The caller's CONFIRMATION that the first prompt was accepted for
    // delivery — see the PTY route for why it is reported rather than assumed.
    Json(json!({
        "session_id": session_id,
        "cwd": store.get(&session_id).and_then(|state| state.cwd),
        "first_message_queued": first_message_queued,
    }))
    .into_response()
}

/// What a fork starts from, resolved before the new session is published.
#[derive(Debug, Clone, Default)]
pub struct ForkPlan {
    /// Claude: `--resume-session-at`, the transcript entry before the fork
    /// point (`None` = the whole conversation).
    pub resume_at: Option<String>,
    /// Codex: the source thread to `thread/fork`.
    pub thread: Option<String>,
    /// Codex: `thread/fork.lastTurnId`, the last turn kept (`None` = all).
    pub last_turn_id: Option<String>,
    /// The new session's visible history: the source's, cut at the fork
    /// point.
    pub seed: Vec<crate::session::conversation::ConversationItem>,
}

/// How long the source driver gets to name a Codex fork point.
const FORK_POINT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Resolve a fork request: where the provider must cut the source's history
/// and what the new session shows. Claude reads the source transcript (the
/// row's `parentUuid` is the entry `--resume-session-at` keeps through);
/// Codex asks the source's live driver, the only holder of which turn each
/// message landed in.
async fn resolve_fork(
    store: &SessionStore,
    conv: &ConversationStore,
    payload: &SpawnManagedPayload,
) -> Result<ForkPlan, (StatusCode, String)> {
    use crate::session::conversation::{
        items_before_user, replay_transcript, transcript_parent_of,
    };
    let bad = |status: StatusCode, problem: &str| (status, problem.to_string());
    let source = payload.resume.as_deref().ok_or_else(|| {
        bad(
            StatusCode::BAD_REQUEST,
            "a fork names its source session in `resume`",
        )
    })?;
    if !crate::daemon::api::valid_session_id(source) {
        return Err(bad(StatusCode::BAD_REQUEST, "invalid source session id"));
    }
    let before = payload.fork_before.as_deref().filter(|b| !b.is_empty());
    let live = conv
        .snapshot(source)
        .map(|(_, items)| items)
        .unwrap_or_default();
    let mut plan = ForkPlan::default();
    match payload.provider.as_str() {
        "claude" => {
            let state = store.get(source).unwrap_or_else(|| {
                let mut state = crate::session::SessionState::new(
                    source.to_string(),
                    Some(payload.cwd.clone()),
                );
                state.provider = "claude".into();
                state
            });
            let path = match state.transcript_path.clone() {
                Some(path) => Some(path),
                None => crate::session::claude_subagents::discover_parent(&state).await,
            };
            if let Some(before) = before {
                let path = path.as_deref().ok_or_else(|| {
                    bad(
                        StatusCode::CONFLICT,
                        "the source session's transcript was not found",
                    )
                })?;
                match transcript_parent_of(path, before).await {
                    Ok(Some(Some(parent))) => plan.resume_at = Some(parent),
                    Ok(Some(None)) => {
                        return Err(bad(
                            StatusCode::BAD_REQUEST,
                            "nothing comes before that message: start a fresh session instead",
                        ))
                    }
                    Ok(None) => {
                        return Err(bad(
                            StatusCode::NOT_FOUND,
                            "no message with that id in the source transcript",
                        ))
                    }
                    Err(err) => return Err((StatusCode::CONFLICT, err.to_string())),
                }
            }
            let replayed = || async {
                match &path {
                    Some(path) => replay_transcript(path).await.unwrap_or_default(),
                    None => Vec::new(),
                }
            };
            plan.seed = match before {
                // The live log first, then the transcript (whose rows carry
                // their own uuids). A fork point neither shows is refused
                // rather than seeding an empty history.
                Some(before) => match items_before_user(&live, before) {
                    Some(seed) => seed,
                    None => items_before_user(&replayed().await, before).ok_or_else(|| {
                        bad(
                            StatusCode::CONFLICT,
                            "that message is not in the source's visible history",
                        )
                    })?,
                },
                None if live.is_empty() => replayed().await,
                None => live,
            };
        }
        "codex" => {
            plan.thread = crate::providers::codex_rollout::thread_for(source);
            if plan.thread.is_none() {
                return Err(bad(
                    StatusCode::CONFLICT,
                    "no codex thread is recorded for the source session",
                ));
            }
            if let Some(before) = before {
                let control = store.managed_session_control(source).ok_or_else(|| {
                    bad(
                        StatusCode::CONFLICT,
                        "forking a Codex session from a message needs the source session running",
                    )
                })?;
                let (reply, verdict) = tokio::sync::oneshot::channel();
                control
                    .send(crate::session::store::ManagedSessionControl {
                        action: crate::session::store::SessionControlAction::ForkPoint {
                            user_message_id: before.to_string(),
                        },
                        reply,
                    })
                    .map_err(|_| bad(StatusCode::GONE, "the source session's driver is gone"))?;
                let point = match tokio::time::timeout(FORK_POINT_TIMEOUT, verdict).await {
                    Ok(Ok(Ok(point))) => point,
                    Ok(Ok(Err(problem))) => return Err((StatusCode::CONFLICT, problem)),
                    Ok(Err(_)) => {
                        return Err(bad(StatusCode::GONE, "the source session's driver is gone"))
                    }
                    Err(_) => {
                        return Err(bad(
                            StatusCode::GATEWAY_TIMEOUT,
                            "the source session did not name a fork point",
                        ))
                    }
                };
                plan.last_turn_id = point
                    .get("lastTurnId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                plan.seed = items_before_user(&live, before).ok_or_else(|| {
                    bad(
                        StatusCode::CONFLICT,
                        "that message is not in the source's visible history",
                    )
                })?;
            } else if live.is_empty() {
                if let Some(path) = plan
                    .thread
                    .as_deref()
                    .and_then(crate::providers::codex_rollout::rollout_for_thread)
                {
                    plan.seed = crate::providers::codex_rollout::replay_conversation(&path);
                }
            } else {
                plan.seed = live;
            }
        }
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("forking is not supported for {other} sessions"),
            ))
        }
    }
    Ok(plan)
}

/// Existing native delegation, owned by ClaudemonEngine. Admission and engine
/// resolution have completed before this function may publish a session.
pub(crate) fn start_native_managed(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &crate::store::Db,
    session_id: &str,
    payload: SpawnManagedPayload,
    bin: String,
    persisted_selection: Option<crate::session::windows::PersistedModelSelection>,
) -> bool {
    let session_id = session_id.to_string();
    // Codex row publication and driver ownership are one transaction. Other
    // providers retain their existing claim points and lifecycle behavior.
    let is_codex = payload.provider == Provider::Codex;
    let register_and_spawn = |codex_generation: Option<u64>| {
        store.register_managed(&session_id, &payload.cwd, payload.provider.clone());
        // Same attribution stamp as the PTY path, and for the same reason. Only
        // Claude has per-config-root accounts, so recording it for a codex/copilot
        // session would assert something that has no meaning there.
        if payload.provider.is_claude() {
            store.set_config_root(
                &session_id,
                &crate::session::account_usage::root_from_spawn_env(&payload.env),
            );
        }
        // Queued BEFORE the driver task starts and before the 200 below, so it is
        // waiting when `register_managed_input` drains it. Doing it here rather
        // than leaving it to the caller is the whole point: `register_managed`
        // above marks the row `Input` while attaching no wrapper, so a caller that
        // spawned and then posted a message would be refused with a 404 for as long
        // as the provider takes to boot.
        let first_message_queued = payload
            .first_message
            .as_deref()
            .is_some_and(|text| store.queue_first_message(&session_id, text));
        // Before the driver starts, so the very first snapshot knows this session's
        // window instead of guessing 200k from the marker-stripped transcript id.
        if let Some(selection) = &persisted_selection {
            store.set_requested_model_selection(&session_id, selection);
            // Persisted too, so a daemon restart rehydrates a 1M session as 1M
            // instead of reverting it to the table's guess for its stripped id.
            db.note_requested_model_selection(&session_id, selection);
        }
        let facade = crate::providers::Facade {
            mcp_url: payload.mcp.clone(),
            instructions: payload.instructions.clone(),
        };
        // A fork shows the source's history up to the fork point from its
        // first instant (the driver only narrates new turns).
        let fork = payload.fork_plan.clone().filter(|_| payload.fork);
        if let Some(plan) = &fork {
            if !plan.seed.is_empty() && !conv.has_conversation(&session_id) {
                conv.push(&session_id, plan.seed.clone());
            }
        }
        match payload.provider.as_str() {
            // Claude over the headless stream-json transport (2nd claude
            // transport; the PTY path on `/sessions/spawn` is untouched). The
            // transport is stamped *before* the driver starts so `ingest`'s hooks
            // guard and the first snapshot already see it.
            "claude" => {
                store.set_transport(&session_id, crate::session::state::Transport::Stream);
                crate::providers::claude_stream::spawn_session(
                    store.clone(),
                    conv.clone(),
                    crate::providers::claude_stream::SpawnConfig {
                        session_id: session_id.clone(),
                        cwd: payload.cwd.clone(),
                        bin,
                        model: payload.model.clone(),
                        effort: payload.effort.clone(),
                        permission_mode: payload.permission_mode.clone(),
                        resume: payload.resume.clone(),
                        fork_session: fork.is_some(),
                        resume_at: fork.as_ref().and_then(|plan| plan.resume_at.clone()),
                        extra_args: payload.extra_args.clone(),
                        env: payload.env.clone(),
                        yolo: payload.yolo,
                        facade,
                    },
                );
            }
            "opencode" => crate::providers::opencode::spawn_session(
                store.clone(),
                conv.clone(),
                session_id.clone(),
                payload.cwd.clone(),
                payload.model.clone(),
                bin,
                payload.yolo,
                facade,
            ),
            "codex" => {
                // Resume: rejoin the prior life's app-server thread (persisted in
                // the codex-threads sidecar) and pre-seed the conversation from its
                // rollout, so the pane shows the history immediately. Resume is
                // headless-only — the TUI can't rejoin an arbitrary thread — so it
                // forces the stream transport.
                // A fork opens a NEW thread from the source's (`thread/fork`)
                // instead of rejoining it; the source thread is in the plan.
                let resume_thread = payload
                    .resume
                    .as_deref()
                    .filter(|_| fork.is_none())
                    .and_then(crate::providers::codex_rollout::thread_for);
                if payload.resume.is_some() && fork.is_none() && resume_thread.is_none() {
                    tracing::warn!(session = %session_id, "codex resume requested but no thread recorded — starting fresh");
                }
                let codex_fork = fork.as_ref().and_then(|plan| {
                    Some(crate::providers::codex::CodexFork {
                        thread: plan.thread.clone()?,
                        last_turn_id: plan.last_turn_id.clone(),
                    })
                });
                let headless = payload.transport.as_deref() == Some("stream")
                    || resume_thread.is_some()
                    || codex_fork.is_some();
                if headless {
                    // Stamped before the driver starts (like claude-stream above)
                    // so every snapshot/frame gates the pane GUI-only from the
                    // session's first instant.
                    store.set_transport(&session_id, crate::session::state::Transport::Stream);
                }
                if let Some(tid) = &resume_thread {
                    // Seed only when the conversation isn't already resident (a
                    // resume in the same daemon life would otherwise duplicate it).
                    let empty = conv
                        .snapshot(&session_id)
                        .is_none_or(|(_, items)| items.is_empty());
                    if empty {
                        if let Some(path) = crate::providers::codex_rollout::rollout_for_thread(tid)
                        {
                            let items = crate::providers::codex_rollout::replay_conversation(&path);
                            if !items.is_empty() {
                                conv.push(&session_id, items);
                            }
                        }
                    }
                }
                crate::providers::codex::spawn_session(
                    store.clone(),
                    conv.clone(),
                    session_id.clone(),
                    codex_generation.expect("Codex publication claims its generation"),
                    payload.cwd.clone(),
                    payload.model.clone(),
                    payload.effort.clone(),
                    managed_codex_context_window_for_spawn(
                        payload.context_window,
                        store
                            .requested_model_selection(&session_id)
                            .and_then(|selection| selection.selection.context_window),
                        payload.resume.is_some(),
                    ),
                    bin,
                    payload.yolo,
                    headless,
                    resume_thread,
                    codex_fork,
                    facade,
                    crate::providers::SpawnExtras {
                        env: payload.env.clone(),
                        extra_args: payload.extra_args.clone(),
                        skill_roots: payload.skill_roots.clone(),
                        codex_experimental: payload.codex_experimental_api,
                    },
                )
            }
            // GitHub Copilot CLI. One `copilot -p` process per TURN (not per
            // session): `--session-id <uuid>` both creates and resumes, so the
            // conversation survives across processes and across daemon restarts
            // without a sidecar. See providers/copilot.rs for why `-p` over `--acp`.
            "copilot" => crate::providers::copilot::spawn_session(
                store.clone(),
                conv.clone(),
                crate::providers::copilot::SpawnConfig {
                    session_id: session_id.clone(),
                    cwd: payload.cwd.clone(),
                    bin,
                    model: payload.model.clone(),
                    effort: payload.effort.clone(),
                    yolo: payload.yolo,
                    facade,
                    extras: crate::providers::SpawnExtras {
                        env: payload.env.clone(),
                        extra_args: payload.extra_args.clone(),
                        skill_roots: payload.skill_roots.clone(),
                        ..Default::default()
                    },
                },
            ),
            "antigravity" => {
                store.set_transport(&session_id, crate::session::state::Transport::Stream);
                crate::providers::antigravity::spawn_session(
                    store.clone(),
                    conv.clone(),
                    crate::providers::antigravity::SpawnConfig {
                        session_id: session_id.clone(),
                        cwd: payload.cwd.clone(),
                        bin,
                        model: payload.model.clone(),
                        effort: payload.effort.clone(),
                        permission_mode: payload.permission_mode.clone(),
                        resume: payload.resume.clone(),
                        extra_args: payload.extra_args.clone(),
                        skill_roots: payload.skill_roots.clone(),
                        env: payload.env.clone(),
                        yolo: payload.yolo,
                        facade,
                    },
                );
            }
            "pi" => crate::providers::pi::spawn_session(
                store.clone(),
                conv.clone(),
                session_id.clone(),
                payload.cwd.clone(),
                payload.model.clone(),
                bin,
                payload.yolo,
                facade,
            ),
            _ => unreachable!(),
        }
        first_message_queued
    };
    if is_codex {
        store.claim_generation_with(&session_id, |generation| {
            register_and_spawn(Some(generation))
        })
    } else {
        register_and_spawn(None)
    }
}

/// Query params for `GET /providers/:provider/models`.
#[derive(Debug, Deserialize)]
pub struct ProviderModelsQuery {
    /// Working directory to run the provider CLI in (it reads project/global
    /// config + auth from there). Defaults to the daemon's cwd.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Deprecated and IGNORED. This used to be the launcher path the desktop had
    /// resolved on PATH, which made a plain `GET` — the one shape a browser can
    /// send cross-origin with no preflight, against a daemon that has no token —
    /// execute a caller-chosen binary. The daemon now resolves the launcher
    /// itself (see [`resolve_provider_bin`]), exactly like the Go brain's
    /// `providersListModels`. The field stays accepted so existing clients don't
    /// start getting 400s; nothing reads it.
    #[serde(default)]
    pub bin: Option<String>,
}

/// Resolve a managed provider's launcher server-side, by the one rule every
/// harness launch follows ([`crate::harness_bin`]): the hub owner's
/// `agents.binaries.<provider>` override, then `WKS_<PROVIDER>_BIN` from this
/// process's environment, then a fresh `PATH` probe, then the bare executable
/// name.
///
/// The override reaches the daemon through the host's trusted in-process hook,
/// [`EmbeddedClient::set_provider_binaries`](super::embedded::EmbeddedClient::set_provider_binaries).
/// The hub installs one that reads its own config through the same reader its
/// spawns use, on every call, so a Settings edit applies to the next probe and
/// clearing it goes straight back to `PATH`. A standalone daemon with no host
/// has no override tier: the deprecated Electron app passes the same config key
/// as `WKS_<PROVIDER>_BIN` instead.
///
/// What this must NEVER consult is the caller. `/providers/:provider/models` is
/// a plain `GET` — the one shape a browser can send cross-origin with no
/// preflight — so it used to let any page on this machine run a binary of its
/// choosing via the `bin` query param. The hub still sends its resolved path
/// there (Go-brain wire parity); it is ignored. Every tier above comes from the
/// daemon owner (its process environment or a Rust call on its own client),
/// none from a request.
pub(crate) fn resolve_provider_bin(provider: &str) -> String {
    let host = super::PROVIDER_BINARIES.read().unwrap().clone();
    resolve_provider_bin_with(provider, host.as_ref())
}

/// [`resolve_provider_bin`] with the host tier passed in, so it can be tested
/// without the process-wide slot.
fn resolve_provider_bin_with(
    provider: &str,
    host: Option<&super::ProviderBinaryResolver>,
) -> String {
    let configured = host.and_then(|resolve| resolve(provider));
    crate::harness_bin::resolve(provider, configured.as_deref())
}

/// `GET /providers/:provider/models` — list the models a managed provider can
/// launch with, live-queried from its own CLI/server (so the picker always
/// matches what the installed binary actually offers). Returns
/// `{ "models": [{ "id", "label", "default" }] }`; an empty list is valid (e.g.
/// Pi with no authed providers) and the UI falls back to free-text entry.
pub async fn handle_provider_models(
    Path(provider): Path<String>,
    Query(q): Query<ProviderModelsQuery>,
) -> impl IntoResponse {
    let host = super::PROVIDER_BINARIES.read().unwrap().clone();
    provider_models(provider, q, host.as_ref()).await
}

/// [`handle_provider_models`] with the host tier passed in (tests).
async fn provider_models(
    provider: String,
    q: ProviderModelsQuery,
    host: Option<&super::ProviderBinaryResolver>,
) -> axum::response::Response {
    // Validate the provider *before* resolving anything: the name is a path
    // segment and feeds a PATH probe, so only the known ids get that far.
    if !matches!(
        provider.as_str(),
        "opencode" | "codex" | "copilot" | "pi" | "antigravity"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            format!("unsupported managed provider: {provider}"),
        )
            .into_response();
    }
    if let Some(ignored) = q.bin.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        tracing::debug!(%provider, ignored, "ignoring caller-supplied models binary");
    }
    let bin = resolve_provider_bin_with(&provider, host);
    let cwd = q.cwd.unwrap_or_else(|| ".".to_string());
    let result = match provider.as_str() {
        "opencode" => crate::providers::opencode::list_models(&bin, &cwd).await,
        "codex" => crate::providers::codex::list_models(&bin, &cwd).await,
        "copilot" => crate::providers::copilot::list_models(&bin, &cwd).await,
        "antigravity" => crate::providers::antigravity::list_models(&bin, &cwd).await,
        _ => crate::providers::pi::list_models(&bin, &cwd).await,
    };
    match result {
        Ok(models) => Json(json!({ "models": models })).into_response(),
        Err(err) => {
            tracing::warn!(?err, %provider, "listing provider models failed");
            (StatusCode::BAD_GATEWAY, format!("{err}")).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_pty_spawns_opt_into_task_tools_without_clobbering() {
        let argv = |bin: &str| vec![bin.to_string(), "--session-id".into(), "x".into()];
        let key = crate::providers::claude_stream::TODO_TOOLS_ENV;
        let empty = HashMap::new();
        for bin in [
            "claude",
            "/home/u/.local/bin/claude",
            "C:\\bin\\claude.exe",
            "CLAUDE.cmd",
        ] {
            let env = pty_child_env(&argv(bin), None, &empty, None);
            assert_eq!(env.get(key).map(String::as_str), Some("1"), "{bin}");
        }
        // Not Claude: a shell, another agent's TUI, a hybrid rollout PTY.
        for (bin, rollout) in [("bash", None), ("codex", None), ("claude", Some("codex"))] {
            let env = pty_child_env(&argv(bin), rollout, &empty, None);
            assert!(!env.contains_key(key), "{bin}");
        }
        // A caller's own value wins, and so does the daemon's environment.
        let chosen = HashMap::from([(key.to_string(), "0".to_string())]);
        assert_eq!(
            pty_child_env(&argv("claude"), None, &chosen, None)[key],
            "0"
        );
        let inherited = pty_child_env(&argv("claude"), None, &empty, Some("0".into()));
        assert!(!inherited.contains_key(key));
        // Everything else the caller passed rides along untouched.
        let profile = HashMap::from([("CLAUDE_CONFIG_DIR".to_string(), "/p".to_string())]);
        let env = pty_child_env(&argv("claude"), None, &profile, None);
        assert_eq!(env["CLAUDE_CONFIG_DIR"], "/p");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn native_pty_child_exit_retires_current_generation_with_conpty_master_retained() {
        use std::time::Duration;
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let db = crate::store::Db::open(crate::testtmp::db_path("pty-exit-drain")).unwrap();
        let session = format!("pty-exit-{}", Uuid::new_v4());
        let start = || {
            let payload: SpawnPayload = serde_json::from_value(json!({
                "argv": ["cmd.exe", "/D", "/C", "echo owned-child-ready & ping -n 120 127.0.0.1 >nul"],
                "cwd": std::env::temp_dir().to_string_lossy(),
                "session_id": session,
            }))
            .unwrap();
            assert_eq!(
                start_native_pty(&store, &conv, &db, &session, payload, None).status(),
                StatusCode::OK
            );
            store.pty_handle(&session).unwrap()
        };
        // Keep BOTH masters alive through the assertions. Child death therefore
        // cannot rely on dropping our last ConPTY owner to produce output EOF.
        let previous = start();
        let successor = start();
        pty::signal_child(&previous, crate::protocol::Signal::Sigterm).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !pty::has_exited(&previous) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(Arc::ptr_eq(
            &store.pty_handle(&session).unwrap(),
            &successor
        ));
        assert!(store.get(&session).is_some());
        assert!(!pty::has_exited(&successor));
        // This is the same wrapper message used by POST /sessions/:id/signal.
        store
            .wrapper(&session)
            .unwrap()
            .tx
            .send(WrapperMessage::Signal {
                signal: crate::protocol::Signal::Sigterm,
            })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while store.get(&session).is_some()
                || store.pty_handle(&session).is_some()
                || store.wrapper(&session).is_some()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("terminated pending PTY must retire without ConPTY EOF");
        assert!(pty::has_exited(&successor));
    }

    #[test]
    fn codex_context_override_is_injected_replaced_and_provider_scoped() {
        let mut fresh = vec!["codex".to_string()];
        set_context_window_in_argv(&mut fresh, "codex", Some(1_000_000));
        assert_eq!(fresh, vec!["codex", "-c", "model_context_window=1000000"]);

        let mut explicit = vec![
            "codex".to_string(),
            "-c".to_string(),
            "model_context_window=272000".to_string(),
        ];
        set_context_window_in_argv(&mut explicit, "codex", Some(500_000));
        assert_eq!(explicit, vec!["codex", "-c", "model_context_window=500000"]);

        let mut unsupported = vec!["opencode".to_string()];
        set_context_window_in_argv(&mut unsupported, "opencode", Some(1_000_000));
        assert_eq!(unsupported, vec!["opencode"]);
    }

    fn fork_payload(provider: &str, before: Option<&str>) -> SpawnManagedPayload {
        serde_json::from_value(json!({
            "provider": provider, "cwd": "/work", "resume": "src-session",
            "fork": true, "fork_before": before,
        }))
        .unwrap()
    }

    /// A Claude fork from before a message resumes at that message's chain
    /// parent and shows the history before it; the whole-conversation fork
    /// shows everything.
    #[tokio::test]
    async fn claude_fork_resolves_from_the_source_transcript() {
        use crate::session::conversation::tests::transcript_fixture;
        let rows = vec![
            json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"first"}}),
            json!({"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"one"}]}}),
            json!({"type":"user","uuid":"u2","parentUuid":"a1","message":{"role":"user","content":"second"}}),
            json!({"type":"assistant","uuid":"a2","parentUuid":"u2","message":{"id":"m2","role":"assistant","content":[{"type":"text","text":"two"}]}}),
        ];
        let (_dir, path) = transcript_fixture(&rows);
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.hydrate(vec![crate::store::RestoredSession {
            id: "src-session".into(),
            cwd: Some("/work".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 2,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: Some(path),
            config_root: None,
            provider: None,
            transport: None,
        }]);
        let plan = resolve_fork(&store, &conv, &fork_payload("claude", Some("u2")))
            .await
            .unwrap();
        assert_eq!(plan.resume_at.as_deref(), Some("a1"));
        assert_eq!(plan.seed.len(), 2, "first + one, not the forked-away turn");
        let whole = resolve_fork(&store, &conv, &fork_payload("claude", None))
            .await
            .unwrap();
        assert_eq!(whole.resume_at, None);
        assert_eq!(whole.seed.len(), 4);
        let first = resolve_fork(&store, &conv, &fork_payload("claude", Some("u1")))
            .await
            .unwrap_err();
        assert_eq!(first.0, StatusCode::BAD_REQUEST);
        let unknown = resolve_fork(&store, &conv, &fork_payload("claude", Some("zz")))
            .await
            .unwrap_err();
        assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn fork_refuses_what_it_cannot_resolve() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        // Codex: the source thread must be recorded.
        let no_thread = resolve_fork(&store, &conv, &fork_payload("codex", None))
            .await
            .unwrap_err();
        assert_eq!(no_thread.0, StatusCode::CONFLICT);
        let other = resolve_fork(&store, &conv, &fork_payload("copilot", None))
            .await
            .unwrap_err();
        assert_eq!(other.0, StatusCode::BAD_REQUEST);
        let mut no_source = fork_payload("claude", None);
        no_source.resume = None;
        assert_eq!(
            resolve_fork(&store, &conv, &no_source).await.unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn resume_uses_persisted_context_but_an_explicit_request_wins() {
        assert_eq!(context_window_for_spawn(None, Some(400_000)), Some(400_000));
        assert_eq!(
            context_window_for_spawn(Some(1_000_000), Some(400_000)),
            Some(1_000_000)
        );
        assert_eq!(context_window_for_spawn(None, None), None);
    }

    #[test]
    fn fresh_managed_codex_defaults_but_legacy_resume_remains_provider_default() {
        assert_eq!(
            managed_codex_context_window_for_spawn(None, None, false),
            Some(crate::session::windows::DEFAULT_CODEX_CONTEXT_WINDOW),
        );
        assert_eq!(
            managed_codex_context_window_for_spawn(None, None, true),
            None
        );
        assert_eq!(
            managed_codex_context_window_for_spawn(Some(400_000), None, true),
            Some(400_000),
        );
    }

    /// The ghost this guard exists to prevent: both spawn routes answer 200 with
    /// a session id before anyone knows the child lives, so an unusable cwd used
    /// to reach the user as an agent card whose session was already stopped (or
    /// gone) and whose every message came back 409. Reproduced exactly that way
    /// on both routes against a live daemon before this existed.
    #[test]
    fn cwd_problem_takes_directories_and_refuses_the_rest() {
        // A real directory is the whole happy path.
        assert_eq!(
            cwd_problem(&std::env::temp_dir().to_string_lossy()),
            None,
            "an existing directory must spawn"
        );
        // Existing is not enough — a file cannot be a working directory.
        let a_file = std::env::current_exe().expect("test binary path");
        assert!(cwd_problem(&a_file.to_string_lossy())
            .expect("a file is not a cwd")
            .contains("not an existing directory"));
        // And a path that simply is not there.
        let missing = std::env::temp_dir().join("claudemon-no-such-dir-4f3a9c");
        assert!(cwd_problem(&missing.to_string_lossy()).is_some());
        // An empty cwd is the same refusal rather than a silent fallback: both
        // normalizers upstream already turn "" into $HOME, so an empty string
        // arriving here is a caller bug, not a request to guess.
        assert!(cwd_problem("").is_some());
    }

    #[test]
    fn cwd_problem_explains_the_tilde_rather_than_expanding_it() {
        // The literal that broke the Fleet Manager: `agents.fleetRoot` typed as
        // "~/", trailing slash stripped by the normalizers, handed to this
        // daemon as a directory named "~". BINDING DECISION 1 says do not
        // expand it — so say why it failed instead.
        let problem = cwd_problem("~").expect("a directory named ~ does not exist");
        assert!(problem.contains("not expanded"), "got: {problem}");
        assert!(
            cwd_problem("~/Work")
                .expect("nor does ~/Work")
                .contains("not expanded"),
            "the hint belongs on every tilde spelling"
        );
        // A real directory whose NAME contains a tilde gets no such lecture.
        let tilde_named = std::env::temp_dir().join("claudemon-a~b-test");
        std::fs::create_dir_all(&tilde_named).expect("mkdir");
        assert_eq!(cwd_problem(&tilde_named.to_string_lossy()), None);
        let _ = std::fs::remove_dir(&tilde_named);
    }

    /// THE OMITTED-MODEL DROP. The payload's own `model` is preferred over
    /// sniffing argv, and it is what makes a RESUME measurable: `claude
    /// --resume <id>` carries no `--model` at all, so argv sniffing found
    /// nothing for precisely the sessions with the most history to mis-measure.
    #[test]
    fn the_payload_model_is_preferred_over_argv_and_covers_a_resume() {
        let resolved = |payload: SpawnPayload| -> Option<String> {
            payload
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string)
                .or_else(|| model_from_argv(&payload.argv, "claude"))
        };
        let payload = |v: serde_json::Value| -> SpawnPayload { serde_json::from_value(v).unwrap() };

        // A resume: nothing on argv, and the caller's resolved model saves it.
        assert_eq!(
            resolved(payload(json!({
                "argv": ["claude", "--resume", "abc"],
                "cwd": "/w",
                "model": "opus[1m]",
            }))),
            Some("opus[1m]".to_string())
        );
        // The caller's answer wins over a stale argv spelling.
        assert_eq!(
            resolved(payload(json!({
                "argv": ["claude", "--model", "sonnet"],
                "cwd": "/w",
                "model": "opus[1m]",
            }))),
            Some("opus[1m]".to_string())
        );
        // An older client that sends no `model` still gets the argv fallback.
        assert_eq!(
            resolved(payload(json!({
                "argv": ["claude", "--model", "opus[1m]"],
                "cwd": "/w",
            }))),
            Some("opus[1m]".to_string())
        );
        // Blank is not an answer — it must not shadow the argv fallback.
        assert_eq!(
            resolved(payload(json!({
                "argv": ["claude", "--model", "opus[1m]"],
                "cwd": "/w",
                "model": "   ",
            }))),
            Some("opus[1m]".to_string())
        );
        // Nothing anywhere stays nothing: an unrecorded request is honest, and
        // the resolver falls through to the contract table for the model id.
        assert_eq!(
            resolved(payload(json!({ "argv": ["claude"], "cwd": "/w" }))),
            None
        );
    }

    #[test]
    fn model_from_argv_reads_both_spellings() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            model_from_argv(
                &argv(&["claude", "--model", "opus[1m]", "--verbose"]),
                "claude",
            ),
            Some("opus[1m]".into())
        );
        assert_eq!(
            model_from_argv(&argv(&["claude", "--model=sonnet[1m]"]), "claude"),
            Some("sonnet[1m]".into())
        );
        assert_eq!(
            model_from_argv(&argv(&["claude", "--resume", "x"]), "claude"),
            None
        );
        // A trailing `--model` with nothing after it must not panic.
        assert_eq!(
            model_from_argv(&argv(&["claude", "--model"]), "claude"),
            None
        );
        assert_eq!(
            model_from_argv(
                &argv(&["claude", "--model=opus", "--model", "   "]),
                "claude",
            ),
            Some("opus".into()),
            "a blank split-form flag does not shadow the prior executable value",
        );
        assert_eq!(
            model_from_argv(
                &argv(&["claude", "--model=opus", "--model", "sonnet"]),
                "claude",
            ),
            Some("sonnet".into()),
            "the CLI and every profile parser use last-wins semantics",
        );
    }

    #[test]
    fn canonical_pair_rewrites_the_cli_boundary_to_its_legacy_companion() {
        let argv = |values: &[&str]| {
            values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
        };
        let mut absent = vec!["claude".to_string(), "--verbose".to_string()];
        set_model_in_argv(&mut absent, "claude", "opus[1m]");
        assert_eq!(absent, vec!["claude", "--verbose", "--model", "opus[1m]"]);

        let mut split = vec![
            "claude".to_string(),
            "--model".to_string(),
            "sonnet".to_string(),
        ];
        set_model_in_argv(&mut split, "claude", "sonnet[1m]");
        assert_eq!(split, vec!["claude", "--model", "sonnet[1m]"]);

        let mut joined = vec!["claude".to_string(), "--model=sonnet".to_string()];
        set_model_in_argv(&mut joined, "claude", "sonnet[1m]");
        assert_eq!(joined, vec!["claude", "--model", "sonnet[1m]"]);

        let mut repeated = argv(&[
            "claude",
            "--model=opus",
            "--verbose",
            "--model",
            "sonnet",
            "--model",
            "--debug",
        ]);
        set_model_in_argv(&mut repeated, "claude", "haiku");
        assert_eq!(
            repeated,
            argv(&["claude", "--verbose", "--debug", "--model", "haiku"]),
            "all stale spellings are removed and the authoritative value wins last",
        );

        let mut codex = argv(&[
            "codex",
            "-c",
            "model=\"gpt-5\"",
            "-c",
            "model_reasoning_effort=\"high\"",
        ]);
        set_model_in_argv(&mut codex, "codex", "gpt-5.6-codex");
        assert_eq!(
            codex,
            argv(&[
                "codex",
                "-c",
                "model_reasoning_effort=\"high\"",
                "-c",
                "model=\"gpt-5.6-codex\"",
            ]),
            "a Codex rollout keeps provider config syntax and never gains --model",
        );
    }

    fn host(entries: &[(&str, &str)]) -> crate::daemon::ProviderBinaryResolver {
        let entries: std::collections::HashMap<String, String> = entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        std::sync::Arc::new(move |provider: &str| entries.get(provider).cloned())
    }

    #[test]
    fn resolve_provider_bin_prefers_the_hosts_configured_override() {
        let configured = host(&[
            ("codex", "  /opt/codex/bin/codex  "),
            ("antigravity", "/opt/agy"),
        ]);
        assert_eq!(
            resolve_provider_bin_with("codex", Some(&configured)),
            "/opt/codex/bin/codex"
        );
        assert_eq!(
            resolve_provider_bin_with("antigravity", Some(&configured)),
            "/opt/agy"
        );
    }

    /// Clearing the override (the host answers nothing, or blank) is the same
    /// as having no host at all: back to `PATH`, via the shared rule.
    #[test]
    fn a_cleared_override_goes_back_to_path() {
        let blank = host(&[("codex", "   ")]);
        let cleared = host(&[]);
        let unhosted = resolve_provider_bin_with("codex", None);
        assert_eq!(unhosted, crate::harness_bin::resolve("codex", None));
        assert_eq!(resolve_provider_bin_with("codex", Some(&blank)), unhosted);
        assert_eq!(resolve_provider_bin_with("codex", Some(&cleared)), unhosted);
    }

    /// A standalone daemon (no host override) still runs the launcher the
    /// Electron app exports as `WKS_<PROVIDER>_BIN`; a host override wins.
    #[test]
    fn a_standalone_daemon_honours_the_provider_environment_variable() {
        // A provider name no other test or environment uses, so setting its
        // variable cannot leak into another resolution.
        let provider = "wksenvtierfixture";
        std::env::set_var(crate::harness_bin::env_var(provider), " /opt/env/cli ");
        assert_eq!(resolve_provider_bin_with(provider, None), "/opt/env/cli");
        let configured = host(&[(provider, "/opt/host/cli")]);
        assert_eq!(
            resolve_provider_bin_with(provider, Some(&configured)),
            "/opt/host/cli"
        );
        std::env::remove_var(crate::harness_bin::env_var(provider));
        assert_eq!(resolve_provider_bin_with(provider, None), provider);
    }

    #[test]
    fn resolve_provider_bin_falls_back_to_the_bare_name() {
        // Nothing by this name is on any PATH, so the caller gets the command
        // name and the spawn fails honestly instead of running something else.
        assert_eq!(
            resolve_provider_bin("wks-no-such-provider"),
            "wks-no-such-provider"
        );
    }

    /// The finding: `GET /providers/:provider/models` used to execute the `bin`
    /// query param, so any page in any browser on this machine could run an
    /// arbitrary binary against a daemon that has no token. The param is still
    /// accepted (old clients keep working) but must never be executed: the
    /// host's configured override runs instead.
    #[cfg(unix)]
    #[tokio::test]
    async fn provider_models_runs_the_hosts_override_and_ignores_a_caller_supplied_binary() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("wks-models-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = |name: &str, marker: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(
                &path,
                format!("#!/bin/sh\ntouch {}\n{body}\n", dir.join(marker).display()),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let resolved = script("opencode", "resolved.ran", "echo anthropic/claude-sonnet-4");
        let attacker = script("attacker", "attacker.ran", "echo evil/model");

        let configured = host(&[("opencode", &resolved.to_string_lossy())]);
        let query = || ProviderModelsQuery {
            cwd: Some(dir.to_string_lossy().into_owned()),
            bin: Some(attacker.to_string_lossy().into_owned()),
        };
        let resp = provider_models("opencode".to_string(), query(), Some(&configured)).await;

        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            models["models"][0]["id"],
            json!("anthropic/claude-sonnet-4")
        );
        assert!(
            dir.join("resolved.ran").exists(),
            "the host-configured launcher is the one that ran"
        );
        assert!(
            !dir.join("attacker.ran").exists(),
            "the caller-supplied binary must never be executed"
        );

        // With no override, a caller-supplied path is still never run.
        let _ = provider_models("opencode".to_string(), query(), None).await;
        assert!(!dir.join("attacker.ran").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The finding: a caller-pinned `session_id` was spliced verbatim into
    /// provider filesystem sinks (the codex-thread sidecar filename, pi's `-e`
    /// extension temp file, the `mcp/ask/<id>` url, the `--session-id` argv). A
    /// `..` id escaped its root — `record_thread` wrote one directory *outside*
    /// `~/.workspacer/codex-threads`. `handle_managed` must gate the id with the
    /// same containment the read routes enforce, refusing before any spawn/write.
    #[tokio::test]
    async fn spawn_managed_rejects_a_traversal_session_id() {
        use crate::session::{ConversationStore, SessionStore};

        let marker = Uuid::new_v4();
        // The escape target `record_thread` would clobber for a `..` id: one
        // directory above the codex-threads dir.
        let escaped = crate::providers::codex_rollout::threads_dir_for_test().and_then(|d| {
            d.parent()
                .map(|p| p.join(format!("wks-managed-escape-{marker}.json")))
        });

        let payload: SpawnManagedPayload = serde_json::from_value(json!({
            "provider": "codex",
            "cwd": std::env::temp_dir().to_string_lossy(),
            "session_id": format!("../wks-managed-escape-{marker}"),
        }))
        .unwrap();

        let resp = handle_managed(
            State(SessionStore::new()),
            State(ConversationStore::new()),
            State(crate::store::Db::open(crate::testtmp::db_path("spawn-test")).expect("test db")),
            Json(payload),
        )
        .await
        .into_response();

        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "a `..` session_id must be refused before any provider spawn"
        );
        if let Some(escaped) = escaped {
            let leaked = escaped.exists();
            let _ = std::fs::remove_file(&escaped);
            assert!(
                !leaked,
                "traversal session_id escaped the codex-threads root: {}",
                escaped.display()
            );
        }
    }

    #[tokio::test]
    async fn provider_models_rejects_an_unknown_provider() {
        let resp = handle_provider_models(
            Path("../../bin/sh".to_string()),
            Query(ProviderModelsQuery {
                cwd: None,
                bin: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}

#[cfg(test)]
mod history_restore_tests {
    use super::*;
    use crate::session::conversation::tests::{transcript_fixture, two_turn_rows, Scratch};

    #[test]
    fn resume_ids_are_read_from_claude_argv() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            resume_from_argv(&argv(&["claude", "--resume", "abc"])).as_deref(),
            Some("abc")
        );
        assert_eq!(
            resume_from_argv(&argv(&["claude", "--resume=abc"])).as_deref(),
            Some("abc")
        );
        assert_eq!(
            resume_from_argv(&argv(&["claude", "-r", "abc"])).as_deref(),
            Some("abc")
        );
        assert_eq!(resume_from_argv(&argv(&["claude", "--resume"])), None);
        assert_eq!(
            resume_from_argv(&argv(&["claude", "--resume", "--model"])),
            None
        );
        assert_eq!(
            resume_from_argv(&argv(&["claude", "--session-id", "x"])),
            None
        );
    }

    /// The provider deleted the transcript; a PTY resume puts the history copy
    /// back before the child would read it. The child itself cannot start here
    /// (no such binary), which is after the restore.
    #[tokio::test]
    async fn a_pty_resume_restores_a_deleted_transcript_first() {
        let db = crate::store::Db::open(crate::testtmp::db_path("resume-restore")).unwrap();
        let (_dir, transcript) = transcript_fixture(&two_turn_rows());
        let mut s = crate::session::SessionState::new("rid".into(), Some("/work".into()));
        s.mode = crate::session::SessionMode::Stopped;
        s.transcript_path = Some(transcript.clone());
        db.record_history(&[(crate::store::history::HistoryFacts::from_state(&s), true)])
            .unwrap();
        crate::store::history::copy_transcript(
            &db,
            "rid",
            "claude",
            std::path::Path::new(&transcript),
        )
        .unwrap()
        .unwrap();
        let before = std::fs::read(&transcript).unwrap();
        std::fs::remove_file(&transcript).unwrap();

        let cwd = Scratch::new();
        let missing = cwd.0.join("no-such-bin").join("claude");
        let state = crate::daemon::api::ApiState {
            store: crate::session::SessionStore::new(),
            db: db.clone(),
            conv: crate::session::ConversationStore::new(),
        };
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/sessions/spawn")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::json!({
                    "argv": [missing.to_string_lossy(), "--resume", "rid"],
                    "cwd": cwd.0.to_string_lossy(),
                })
                .to_string(),
            ))
            .unwrap();
        use tower::ServiceExt;
        let _ = crate::daemon::api::router(state)
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&transcript).unwrap(), before);
    }
}
