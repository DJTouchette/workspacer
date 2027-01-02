//! `POST /sessions/spawn` — spawn a command in a PTY *inside* the daemon.
//!
//! The daemon pre-assigns a UUID, registers it, and wires up the PTY's
//! reader/writer to the same per-session output buffer + bytes broadcast that
//! `wrapper_ws` uses for external wrappers.
//!
//! Claude's hooks say which launch they are of, whatever conversation it is in
//! (see `SessionStore::session_in`), so every endpoint that takes a session_id
//! keeps working — clients only ever see the id we handed back from this
//! endpoint.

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
use crate::providers::codex_rollout::Terminal;
use crate::session::store::WrapperHandle;
use crate::session::unsent::{self, Step};
use crate::session::{windows::normalize_model_input, ConversationStore, Provider, SessionStore};
use crate::wrapper::pty;

#[cfg(any(windows, test))]
#[path = "pty_output.rs"]
mod pty_output;

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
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
    /// claude's id, and the transcript filename (`<uuid>.jsonl`) all agree
    /// until a `/clear`.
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
    /// Run argv as an ordinary terminal program even when it is `claude`: no
    /// launch hooks, no history restore, no injected env. The hub's profile
    /// sign-in terminal sets it — a person signing in, not an agent to watch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plain: bool,
    /// As [`SpawnManagedPayload::outside`]: a terminal resumes such a copy,
    /// but cannot make one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside: Option<super::outside::Source>,
}

/// The value of a `--model` flag in a spawn's argv, in either spelling
/// (`--model x` / `--model=x`). The FALLBACK behind [`SpawnPayload::model`],
/// for callers that only send a command line: the model is exactly what says
/// whether this session runs a 1M window (`opus[1m]`), so read it off argv
/// rather than lose it.
fn model_from_argv(argv: &[String], provider: &str) -> Option<String> {
    pty_adapter(provider).pty_argv_model(argv)
}

/// The adapter for a PTY spawn's provider spelling (`rollout_provider`, or
/// Claude), matched case-insensitively as the argv helpers always were.
fn pty_adapter(provider: &str) -> &'static dyn crate::providers::adapter::ProviderAdapter {
    crate::providers::adapter::adapter_for(
        &Provider::from(provider.to_ascii_lowercase()),
        &crate::session::Transport::Pty,
    )
}

/// Make the executable argv agree with the validated wire. This is required
/// for a new pair-only sender: canonical fields are authoritative, but the
/// provider process still consumes its own executable spelling (`--model` for
/// Claude, `-c model=...` for the Codex rollout TUI).
fn set_model_in_argv(argv: &mut Vec<String>, provider: &str, model: &str) {
    // An opaque provider's argv is left alone: never inject Claude's flag.
    pty_adapter(provider).set_pty_argv_model(argv, model);
}

/// Make Codex's documented spawn-time context override agree with the wire.
fn set_context_window_in_argv(argv: &mut Vec<String>, provider: &str, window: Option<u64>) {
    pty_adapter(provider).set_pty_argv_context_window(argv, window);
}

fn context_window_for_spawn(requested: Option<u64>, persisted: Option<u64>) -> Option<u64> {
    requested.or(persisted)
}

/// The managed Codex ingress is a second spawn surface: direct clients can
/// omit both model and contextWindow, and still need the contract's fresh-life
/// request. A resume is intentionally excluded; a pre-feature session has no
/// persisted request and must stay on the provider's own default.
pub(crate) fn managed_codex_context_window_for_spawn(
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

    let input_provider = payload
        .rollout_provider
        .as_deref()
        .unwrap_or(Provider::Claude.as_str());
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
    // Told by the caller, whatever the launcher is called.
    if let Some(outside) = &payload.outside {
        crate::session::transcript::allow_spawn_env(&payload.env);
        let cwd = &payload.cwd;
        let state =
            super::outside::copy_state(&store, &db, &Provider::Claude, cwd, outside, &session_id);
        use super::outside::CopyState;
        let problem = match state.await {
            CopyState::Written => super::outside::keep_originals_in_terminal(
                &mut payload.argv,
                cwd,
                &session_id,
                super::outside::settings_dir().as_deref(),
            )
            .err(),
            CopyState::Lost => Some(super::outside::LOST.to_owned()),
            CopyState::Unwritten => Some(
                "nothing has been said in this copy yet, so a terminal has nothing to resume; \
                 send it a message in the chat first"
                    .to_owned(),
            ),
        };
        if let Some(problem) = problem {
            return (StatusCode::CONFLICT, problem).into_response();
        }
    }
    let claude =
        !payload.plain && is_claude_argv(&payload.argv, payload.rollout_provider.as_deref());
    if claude || payload.outside.is_some() {
        if let Some(source) = resume_from_argv(&payload.argv) {
            // A PTY resume never drives a pre-warmed stream CLI: one held
            // for this session must not run beside it.
            store.warm.discard(Some(&source), None);
            restore_history_transcript(&db, &source).await;
            if let Some(now) = resumed_conversation(&store, &conv, &db, &source).await {
                for arg in &mut payload.argv {
                    if *arg == source {
                        *arg = now.clone();
                    } else if arg.strip_prefix("--resume=") == Some(&source) {
                        *arg = format!("--resume={now}");
                    }
                }
            }
        }
    }
    if claude {
        attach_launch_hooks(&mut payload, &session_id).await;
    }
    let mut was_deleted = false;
    if tails_rollout(&payload) {
        // Another conversation in the same chat, behind all of the last one.
        store.last_driver_over(&session_id).await;
        was_deleted = used_again(&conv, &session_id).await;
        let state = store.get(&session_id);
        let provider = payload.rollout_provider.as_deref().unwrap_or_default();
        super::chat_import::bring_up_to_go_on(&conv, &db, (&session_id, provider), state).await;
    }
    if claude || tails_rollout(&payload) {
        // The last of its life before this one.
        unsent::settle(&store, &conv, &session_id).await;
    }
    let started = store.engines.start_pty(
        &store,
        &conv,
        &db,
        &session_id,
        payload,
        persisted_selection,
    );
    let response = started
        .unwrap_or_else(|err| (StatusCode::SERVICE_UNAVAILABLE, err.to_string()).into_response());
    if was_deleted && !response.status().is_success() {
        stays_deleted(&conv, &session_id).await;
    }
    response
}

/// Point a PTY Claude launch at our hooks through its own `--settings` (see
/// [`super::init::launch_settings`]): HTTP hooks when the CLI has them, so no
/// hook starts a process, else the curl command. The hooks are this session's
/// state machine; nothing global carries them any more. A failure leaves the
/// launch as asked, unobserved rather than refused.
async fn attach_launch_hooks(payload: &mut SpawnPayload, session_id: &str) {
    let Some((port, dir)) = super::HOOK_LAUNCH.read().unwrap().clone() else {
        return;
    };
    let version =
        crate::providers::claude_stream::cli_version(&payload.argv[0], &payload.cwd, &payload.env)
            .await;
    let http = version.is_some_and(|version| version >= super::init::HTTP_HOOKS_SINCE);
    let id = session_id.to_owned();
    let (mut argv, cwd, env) = (
        payload.argv.clone(),
        payload.cwd.clone(),
        payload.env.clone(),
    );
    let built = tokio::task::spawn_blocking(move || {
        super::init::strip_legacy_for(&env);
        super::init::launch_settings(&mut argv, &cwd, &env, &dir, port, &id, http).map(|_| argv)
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

pub fn start_native_pty(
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
    let env = if payload.plain {
        payload.env.clone()
    } else {
        pty_child_env(
            &payload.argv,
            payload.rollout_provider.as_deref(),
            &payload.env,
            std::env::var_os(crate::providers::claude_stream::TODO_TOOLS_ENV),
        )
    };

    // Under an agent shim when shims are on, so the terminal agent can
    // outlive this engine (see `reattach_native_pty`).
    let record = crate::agent_shim::EngineRecord {
        session_id: session_id.clone(),
        provider: NATIVE_PTY_PROVIDER.into(),
        transport: "pty".into(),
        config: serde_json::to_value(SpawnPayload {
            first_message: None,
            ..payload.clone()
        })
        .unwrap_or_default(),
    };
    let pty_handle = match pty::spawn_agent(
        &payload.argv,
        &cwd,
        PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        },
        &env,
        Some(&record),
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

    let terminal = tails_rollout(&payload).then(|| Terminal::new(&pty_handle, &cwd, &payload.argv));
    let (stint, is_new) = (
        pty_handle.stint(),
        resume_from_argv(&payload.argv).is_none() && !tails_rollout(&payload),
    );
    if runs_kept_agent(&payload) {
        store.composer_begins(&session_id, true);
    }
    if let Err(response) = wire_native_pty(store, &session_id, &payload, pty_handle, Vec::new()) {
        return response;
    }
    if runs_kept_agent(&payload) {
        let way = store.unsent().of(&session_id);
        way.begins(is_new);
        way.runs_as(stint);
    }
    // A resume of a session evicted from memory counts on from its history.
    store.restore_use(db, &session_id);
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
        .is_some_and(|text| store.queue_first_message(&session_id, text, None));
    tracing::info!(%session_id, %cwd, argv=?payload.argv, first_message_queued, "spawned in-daemon PTY");

    // Hybrid agents (e.g. Codex): the PTY above is the agent's own TUI (the Term
    // view); additionally tail its rollout transcript so the GUI conversation
    // view is populated from the same live session.
    if let Some(terminal) = terminal {
        crate::providers::codex_rollout::spawn_tailer(
            store.clone(),
            conv.clone(),
            session_id.clone(),
            terminal,
            store.spawn_generation(&session_id),
            true,
            None,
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

/// `EngineRecord::provider` of a terminal agent started by [`start_native_pty`].
pub const NATIVE_PTY_PROVIDER: &str = "native";

/// Wire a terminal agent into the store: the input pump, the output pump
/// (which first records `replay`, a reattached agent's earlier output), the
/// PTY and spawn registrations and the account root.
#[allow(clippy::result_large_err)]
fn wire_native_pty(
    store: &SessionStore,
    session_id: &str,
    payload: &SpawnPayload,
    pty_handle: Arc<pty::PtyHandle>,
    replay: Vec<u8>,
) -> Result<(), axum::response::Response> {
    let session_id = session_id.to_string();
    let cwd = payload.cwd.clone();
    let is_claude =
        !payload.plain && is_claude_argv(&payload.argv, payload.rollout_provider.as_deref());
    // Neither an agent's own TUI: a person's terminal.
    if !is_claude && payload.rollout_provider.is_none() {
        crate::shell_jobs::watch(&session_id, &pty_handle);
    }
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
    // A reattached agent's earlier output goes first.
    if !replay.is_empty() {
        let _ = out_tx.send(replay);
    }
    if let Err(err) = pty::start_reader(&pty_handle, out_tx) {
        tracing::error!(?err, "start_reader failed");
        // Kill the child and abort the input pump so nothing leaks.
        let _ = pty::signal_child(&pty_handle, crate::protocol::Signal::Sigkill);
        input_task.abort();
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not start PTY reader",
        )
            .into_response());
    }
    let store_for_reader = store.clone();
    let session_for_reader = session_id.clone();
    // This spawn's identity. A restart reuses the session id, so by the time this
    // reader sees EOF the store may already belong to a newer child — the teardown
    // below is gated on still owning both the generation and the PTY handle.
    let generation = store.claim_generation(&session_id);
    let handle_for_reader = pty_handle.clone();
    let has_tailer = tails_rollout(payload);
    let (registered, wait_registered) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        // Output is recorded once the session is registered below.
        let _ = wait_registered.await;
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
        // Reap the child (so it doesn't linger as a zombie).
        store_for_reader.reap_pty_owned(&session_for_reader, &handle_for_reader);
        if has_tailer && store_for_reader.owns_generation(&session_for_reader, generation) {
            store_for_reader.is_ending(&session_for_reader);
        }
        // The process is gone, so its transcript is as it will stay.
        store_for_reader.prove_unused(&session_for_reader).await;
        // Only a launch of the Claude CLI gets the benefit of the doubt; a
        // plain terminal needs a sign that an agent ran in it.
        if store_for_reader.is_resumable(&session_for_reader)
            && (is_claude || store_for_reader.agent_seen(&session_for_reader))
        {
            // The session was used, or nothing proves it was not. Drop the live
            // plumbing but KEEP the row, which clients list as resumable.
            // Deleting it here raced the post-terminate refetch burst and made
            // a quit agent disappear from Recent/History.
            store_for_reader.release_spawn(&session_for_reader, generation);
        } else {
            // A shell, or an agent proven never used: nothing to resume, so
            // drop it whole.
            store_for_reader.drop_pending_spawn(&session_for_reader, generation);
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
    let _ = registered.send(());
    Ok(())
}

/// Whether the chat of a terminal is in its agent's rollout.
fn tails_rollout(payload: &SpawnPayload) -> bool {
    let provider = payload.rollout_provider.as_deref().map(Provider::from);
    provider.is_some_and(|provider| {
        crate::providers::adapter::adapter_for(&provider, &crate::session::Transport::Pty)
            .tails_pty_rollout()
    })
}

/// Whether the messages for a terminal's agent are kept until it has them.
fn runs_kept_agent(payload: &SpawnPayload) -> bool {
    !payload.plain && is_claude_argv(&payload.argv, payload.rollout_provider.as_deref())
        || tails_rollout(payload)
}

/// Pick up a terminal agent a previous engine left running under an agent
/// shim: re-register the session's terminal, replay the end of its output
/// (enough for the screen and the paste-mode state) and ask the agent to
/// redraw. Hooks and the statusline reach this engine on the same ports, so
/// the session's state follows from the agent's next hook.
pub fn reattach_native_pty(
    store: SessionStore,
    conv: ConversationStore,
    found: crate::agent_shim::Found,
    hooks: Vec<crate::session::HookEvent>,
) -> tokio::sync::oneshot::Receiver<()> {
    let (replayed, done) = tokio::sync::oneshot::channel();
    let payload: SpawnPayload = match serde_json::from_value(found.record.config.clone()) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "agent shim record unreadable; leaving it");
            return done;
        }
    };
    let session_id = found.record.session_id.clone();
    if runs_kept_agent(&payload) {
        store.unsent().of(&session_id).begins(false);
    }
    tokio::spawn(async move {
        let process = match crate::agent_shim::attach(&found).await {
            Ok((agent, records)) => agent.into_shim().map(|shim| (shim, records)),
            Err(error) => {
                tracing::warn!(session = %session_id, %error, "could not reattach a terminal agent");
                None
            }
        };
        let Some((process, records)) = process else {
            return;
        };
        let output: Vec<u8> = records
            .into_iter()
            .filter(|record| record.stream == crate::agent_shim::Stream::Stdout)
            .flat_map(|record| record.data)
            .collect();
        let handle = match pty::PtyHandle::from_shim(process) {
            Ok(handle) => Arc::new(handle),
            Err(error) => {
                tracing::warn!(session = %session_id, %error, "could not reattach a terminal agent");
                return;
            }
        };
        let size = handle.shim_size();
        crate::session::transcript::allow_spawn_env(&payload.env);
        if runs_kept_agent(&payload) {
            store.composer_begins(&session_id, false);
        }
        if wire_native_pty(
            &store,
            &session_id,
            &payload,
            handle.clone(),
            pty::replay_tail(&output),
        )
        .is_err()
        {
            return;
        }
        store.is_still_running(&session_id);
        store.restore_hook_state(&session_id, &hooks);
        if runs_kept_agent(&payload) {
            let way = store.unsent().of(&session_id);
            let left = way.goes_on(handle.stint(), handle.stint_before());
            let waits = left.into_iter().filter(|m| m.step == Step::Waiting);
            store.queue_left(&session_id, waits.map(|m| (m.id, m.text)));
        }
        if let Some((cols, rows)) = size.or(payload.cols.zip(payload.rows)) {
            store.note_term_size(&session_id, cols, rows);
            // The same size again: the agent redraws its screen.
            let _ = pty::resize(&handle, cols, rows).await;
        }
        tracing::info!(session = %session_id, "reattached a terminal agent");
        if tails_rollout(&payload) {
            crate::providers::codex_rollout::spawn_tailer(
                store.clone(),
                conv.clone(),
                session_id.clone(),
                Terminal::new(&handle, &payload.cwd, &payload.argv),
                store.spawn_generation(&session_id),
                false,
                Some(replayed),
            );
        } else {
            let _ = replayed.send(());
        }
    });
    done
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
    /// The launch's role instructions. Claude takes them as its system prompt
    /// (`--append-system-prompt`) and Antigravity as `systemPrompt.append`;
    /// the providers without such a channel prepend them to the first turn
    /// (see `ProviderAdapter::prepends_instructions`).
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
    /// Codex: a sandboxed access level (`read-only`, `workspace`), which wins
    /// over `yolo` (see `workspacer_kernel::CodexAccess::requested`).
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
    /// The id Claude has the conversation of `resume` under now, if another
    /// ([`claude_transcripts`]); never on the wire.
    #[serde(skip)]
    pub conversation: Option<String>,
    /// The session's saved chat, which its log continues: read by
    /// `handle_managed`, off the runtime; never on the wire.
    #[serde(skip)]
    pub saved_chat: Option<crate::session::conversation::SavedChat>,
    /// The conversation from outside Workspacer this session continues in a
    /// copy of its own, sent on its first launch (a `fork` of it) and on
    /// every resume (see [`super::outside`]).
    #[serde(default)]
    pub outside: Option<super::outside::Source>,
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
    /// DISTINCT FROM `instructions`, deliberately. `instructions` is passive:
    /// a system prompt, or for the adapters that prepend it a PREFIX held in
    /// a `pending_instructions` slot until the first prompt the session
    /// receives — it never starts a turn on its own. So the two cannot be one
    /// field: a dispatch put in `instructions` would sit in that slot forever,
    /// waiting for a prompt that is the very thing it was meant to be. Riding
    /// the normal prompt channel also gets the ordering right for free — where
    /// the adapter prepends, the facade role note and the `wks-result`
    /// contract are prepended to this text, once, in one turn.
    #[serde(default)]
    pub first_message: Option<String>,
    /// The caller's uuid for `first_message`, as `uuid` on
    /// `POST /sessions/:id/message`: stamped on its provider frame by a
    /// driver that stamps them, and then named in the reply
    /// (`message_uuid`). Must be a UUID.
    #[serde(default)]
    pub first_message_uuid: Option<String>,
    /// `provider: "acp"` only: the configured agent's id (`acp.agents[].id`).
    /// The caller resolved its command into `bin`, its args into
    /// `extra_args` and its env into `env`.
    #[serde(default)]
    pub acp_agent: Option<String>,
    /// With `resume`: the resume must rejoin the recorded conversation or
    /// fail. Where a provider would otherwise start a fresh conversation
    /// under the old id (Codex with no recorded thread, an ACP agent with no
    /// recorded session, one that cannot load it or refuses to), the spawn
    /// is refused, or the session ends with an error, instead.
    #[serde(default)]
    pub require_resume: bool,
    /// Claude stream only: the token of the pre-warm (`/sessions/prewarm`)
    /// this spawn claims. The pre-warmed CLI is driven only when this matches
    /// and the spawn asks for exactly the launch it was started with;
    /// otherwise, or with no token, any pre-warm of the session is discarded
    /// and a CLI started as usual.
    #[serde(default)]
    pub warm: Option<String>,
}

/// Why a `require_resume` spawn cannot rejoin its conversation, checked
/// before anything starts: it is not a plain resume, or the provider keeps
/// no record of the conversation to rejoin, or cannot resume at all. Claude
/// needs no check here: its CLI refuses an unknown `--resume` id itself.
pub(crate) fn strict_resume_problem(payload: &SpawnManagedPayload) -> Option<String> {
    if !payload.require_resume {
        return None;
    }
    let Some(source) = payload.resume.as_deref().filter(|_| !payload.fork) else {
        return Some("require_resume needs a resume and no fork".into());
    };
    use crate::providers::acp::sidecar::Sidecar;
    let recorded = match &payload.provider {
        Provider::Claude => true,
        Provider::Codex => crate::providers::codex_rollout::thread_for(source).is_some(),
        Provider::Copilot => crate::providers::copilot::remembers(source, &payload.env),
        Provider::Antigravity => Sidecar::antigravity().lookup(source).is_some(),
        Provider::Acp => payload
            .acp_agent
            .as_deref()
            .map(str::trim)
            .filter(|agent| !agent.is_empty())
            .is_some_and(|agent| Sidecar::agent(agent).lookup(source).is_some()),
        other => {
            return Some(format!("{} cannot resume a conversation", other.as_str()));
        }
    };
    (!recorded).then(|| {
        format!(
            "no {} conversation is recorded for session {source}, so it cannot be resumed; it was not started fresh",
            payload.provider.as_str()
        )
    })
}

/// Put a session's history transcript copy back at the provider's path when
/// the provider has deleted its own (see `store::history::restore_before_resume`).
/// Best-effort: a failed restore leaves the resume to fail or start fresh
/// exactly as it would have without history.
async fn restore_history_transcript(db: &crate::store::Db, session_id: &str) {
    // The app may have been reopened while the agent it closed is still
    // writing the conversation's last lines.
    crate::agent_shim::last_agent_gone(session_id).await;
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

/// The transcripts of the session `id` that went on in another after a
/// `/clear`, the one it was in last first, as far as they are there and say
/// anything; none for any other session.
pub(crate) async fn claude_transcripts(
    store: &SessionStore,
    db: &crate::store::Db,
    id: &str,
) -> Vec<String> {
    let (known, db, id) = (store.get(id), db.clone(), id.to_owned());
    let found = tokio::task::spawn_blocking(move || {
        let known = match known.filter(|state| state.transcript_path.is_some()) {
            Some(state) => Some((
                state.transport,
                state.transcript_path.filter(|_| !state.may_be_anothers),
                state.earlier_transcripts,
            )),
            None => (db.history_row(&id).ok().flatten()).map(|row| {
                (
                    crate::session::Transport::from(row.transport()),
                    row.transcript_path.filter(|_| !row.may_be_anothers),
                    row.earlier_transcripts,
                )
            }),
        };
        let Some((transport, latest, mut all)) = known.filter(|known| !known.2.is_empty()) else {
            return Vec::new();
        };
        all.extend(latest.clone());
        let says = |path: &std::path::PathBuf| {
            crate::session::transcript::path_is_allowed(path)
                && crate::session::conversation::claude_says_anything(path).unwrap_or(false)
        };
        let all = all.into_iter().map(Into::into).filter(says);
        let mut all: Vec<std::path::PathBuf> = all.collect();
        crate::session::conversation::by_last_words(&mut all);
        let path = |path: &std::path::PathBuf| path.to_string_lossy().into_owned();
        let mut all: Vec<String> = all.iter().rev().map(path).collect();
        // A terminal's hooks tell of a `/resume`. An older engine that drives
        // one does not keep which it went on in: something was said there last.
        if transport == crate::session::Transport::Pty {
            all.sort_by_key(|path| Some(path) != latest.as_ref());
        }
        all
    });
    found.await.unwrap_or_default()
}

/// The id to have Claude resume the session `id` by, if it is not that one.
pub(crate) async fn claude_conversation(
    store: &SessionStore,
    db: &crate::store::Db,
    id: &str,
) -> Option<String> {
    let transcripts = claude_transcripts(store, db, id).await;
    conversation_in(transcripts.first()?, id)
}

fn conversation_in(transcript: &str, id: &str) -> Option<String> {
    let conversation = crate::session::state::transcript_id(transcript)?;
    let other = conversation != id && crate::daemon::api::valid_session_id(conversation);
    other.then(|| conversation.to_owned())
}

/// [`claude_conversation`] of a session that is about to be resumed in it.
async fn resumed_conversation(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &crate::store::Db,
    id: &str,
) -> Option<String> {
    let state = store.get(id);
    let (path, its, in_doubt) = match &state {
        Some(state) if state.transcript_path.is_some() => (
            state.transcript_path.clone(),
            state.earlier_transcripts.clone(),
            state.may_be_anothers,
        ),
        _ => {
            let row = db.history_row(id).ok().flatten()?;
            (
                row.transcript_path,
                row.earlier_transcripts,
                row.may_be_anothers,
            )
        }
    };
    if let Some(path) = path.filter(|_| in_doubt) {
        // What its chat has of that one comes before all that is said now.
        super::chat_import::bring_up_to_go_on(conv, db, (id, "claude"), state).await;
        let (conv, db, key) = (conv.clone(), db.clone(), id.to_owned());
        let left = tokio::task::spawn_blocking(move || {
            if db.is_anothers(&key, &path)? {
                let its: Vec<_> = its.iter().map(Into::into).collect();
                conv.leave(&key, path.as_ref(), &its)?;
            }
            anyhow::Ok(())
        });
        if let Ok(Err(err)) = left.await {
            tracing::warn!(session = %id, ?err, "a chat keeps what it has of another session");
        }
    }
    let latest = claude_transcripts(store, db, id).await.into_iter().next()?;
    // An older engine may have gone on in one of the others.
    store.resumes_in(id, &latest);
    conversation_in(&latest, id)
}

/// The session a Claude PTY argv resumes: `--resume <id>` or `--resume=<id>`.
pub(super) fn resume_from_argv(argv: &[String]) -> Option<String> {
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
    // Any refusal before the claim below discards the pre-warm this spawn
    // names, rather than leaving its CLI held until the TTL.
    let warm =
        crate::providers::claude_stream::warm::WarmClaim::new(&store.warm, payload.warm.as_deref());
    let Some(adapter) = crate::providers::adapter::managed_adapter(&payload.provider) else {
        return (
            StatusCode::BAD_REQUEST,
            format!("unsupported managed provider: {}", payload.provider),
        )
            .into_response();
    };
    if payload.provider == Provider::Acp {
        if let Some(problem) = acp_spawn_problem(&payload) {
            return (StatusCode::BAD_REQUEST, problem).into_response();
        }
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
    // Provider defaults (Codex's fresh-life context window) apply before the
    // selection is normalized and persisted.
    adapter.prepare_spawn(&mut payload);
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
    // Before anything reads a transcript under the profile's own root.
    crate::session::transcript::allow_spawn_env(&payload.env);
    if let Err(problem) =
        super::outside::copy_again_if_unwritten(&store, &db, &mut payload, &session_id).await
    {
        return (StatusCode::CONFLICT, problem).into_response();
    }
    super::outside::fork_again_if_unwritten(&store, &conv, &db, &mut payload, &session_id).await;
    // A session whose start failed before anything of it was written has no
    // conversation to rejoin: sent to again, it starts anew, still itself.
    if !payload.fork
        && !payload.require_resume
        && payload.resume.as_deref() == Some(session_id.as_str())
        && store.start_failed(&session_id)
    {
        tracing::info!(%session_id, "the last start failed; starting it anew");
        payload.resume = None;
    }
    // A resume or fork reads the source's provider transcript. If the provider
    // has since deleted it, put the history copy back first.
    // Never for an original from outside: its file is not ours to write.
    if let Some(source) = payload
        .resume
        .as_deref()
        .filter(|_| !(payload.fork && payload.outside.is_some()))
    {
        store.last_driver_over(source).await;
        restore_history_transcript(&db, source).await;
    }
    if payload.fork {
        if payload.resume.as_deref() == Some(session_id.as_str()) {
            return (StatusCode::BAD_REQUEST, "a fork needs its own session id").into_response();
        }
        if payload.fork_plan.is_none() {
            match resolve_fork(&store, &conv, &db, &payload).await {
                Ok(plan) => payload.fork_plan = Some(plan),
                Err((status, problem)) => return (status, problem).into_response(),
            }
        }
    }
    if let Some(source) = (payload.resume.as_deref())
        .filter(|_| payload.provider == Provider::Claude && !payload.fork)
    {
        payload.conversation = resumed_conversation(&store, &conv, &db, source).await;
    }
    if let Some(outside) = payload
        .outside
        .as_ref()
        .filter(|_| payload.provider == Provider::Claude)
    {
        let original = payload
            .fork
            .then(|| std::path::Path::new(&outside.transcript));
        if let Err(problem) =
            super::outside::keep_originals(&mut payload.extra_args, &payload.cwd, original)
        {
            return (StatusCode::CONFLICT, problem).into_response();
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
    if let Some(uuid) = &payload.first_message_uuid {
        let Ok(uuid) = Uuid::parse_str(uuid) else {
            return (StatusCode::BAD_REQUEST, "first_message_uuid must be a UUID").into_response();
        };
        payload.first_message_uuid = Some(uuid.hyphenated().to_string());
    }
    if let Some(problem) = strict_resume_problem(&payload) {
        return (StatusCode::CONFLICT, problem).into_response();
    }
    let bin = payload
        .bin
        .clone()
        // The hub always sends the launcher it resolved; a caller that omits
        // it gets the same rule the hub would have used.
        .unwrap_or_else(|| resolve_provider_bin(payload.provider.as_str()));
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
            Err(err) => {
                // Nothing ran, and callers must not read it as a start whose
                // outcome is unknown.
                let status = if err.is::<crate::execution::MissingCli>() {
                    StatusCode::UNPROCESSABLE_ENTITY
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                };
                return (status, err.to_string()).into_response();
            }
        };
    // Named in the reply only where a receipt or a transcript will name it.
    let message_uuid = payload.first_message_uuid.clone().filter(|_| {
        prepared.is_native()
            && crate::providers::adapter::managed_adapter(&payload.provider)
                .is_some_and(|adapter| adapter.stamps_message_uuids())
    });
    // Its chat was begun here: it goes again if the start is refused.
    let (mut forked, mut was_deleted) = (false, false);
    if crate::providers::adapter::managed_adapter(&payload.provider).is_some() {
        let plan = payload.fork_plan.as_ref();
        if let Some(history) = plan.and_then(|plan| plan.history.clone()) {
            forked = !conv.has_saved(&session_id);
            let resume_at = plan.and_then(|plan| plan.resume_at.clone());
            let (conv, db, id) = (conv.clone(), db.clone(), session_id.clone());
            let provider = payload.provider.clone();
            let started = tokio::task::spawn_blocking(move || {
                let fork = (id.as_str(), &provider);
                super::chat_import::start_forked(&conv, &db, fork, &history, resume_at.as_deref())
            });
            let started = started.await.unwrap_or_else(|err| Err(err.to_string()));
            if let Err(why) = started {
                tracing::warn!(%session_id, %why, "a fork starts without its history");
            }
        } else if payload.resume.is_some() {
            // One Workspacer has never seen is resumed by its id alone.
            let state = store.get(&session_id).unwrap_or_else(|| {
                let cwd = Some(payload.cwd.clone());
                let mut state = crate::session::SessionState::new(session_id.clone(), cwd);
                state.provider = payload.provider.clone();
                state.transport = crate::session::state::Transport::Stream;
                let root = crate::session::account_usage::root_from_spawn_env(&payload.env);
                state.config_root = Some(root);
                state
            });
            let state = Some(state);
            was_deleted = used_again(&conv, &session_id).await;
            let chat = (session_id.as_str(), payload.provider.as_str());
            super::chat_import::bring_up_to_go_on(&conv, &db, chat, state).await;
        }
        // The last of its life before this one.
        unsent::settle(&store, &conv, &session_id).await;
        let (conv, id) = (conv.clone(), session_id.clone());
        payload.saved_chat = tokio::task::spawn_blocking(move || conv.load_chat(&id))
            .await
            .unwrap_or_default();
    }
    // Last, once nothing below can refuse: a pre-warm of this session is
    // this spawn's now, or (no or another token) discarded before it starts.
    let claimed = warm.claim(&session_id);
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
        Err(err) => {
            if claimed {
                store.warm.release(&session_id);
            }
            if was_deleted {
                stays_deleted(&conv, &session_id).await;
            } else if forked && !conv.has_conversation(&session_id) {
                let (conv, id) = (conv.clone(), session_id.clone());
                let undone = tokio::task::spawn_blocking(move || {
                    let _ = conv.delete_chat(&id).finish();
                    conv.used_again(&id);
                });
                let _ = undone.await;
            }
            return (StatusCode::CONFLICT, err.to_string()).into_response();
        }
    };

    tracing::info!(%session_id, first_message_queued, prewarmed = claimed, "spawned managed session");

    // The caller's CONFIRMATION that the first prompt was accepted for
    // delivery — see the PTY route for why it is reported rather than assumed.
    let mut reply = json!({
        "session_id": session_id,
        "cwd": store.get(&session_id).and_then(|state| state.cwd),
        "first_message_queued": first_message_queued,
    });
    if let Some(uuid) = message_uuid.filter(|_| first_message_queued) {
        reply["message_uuid"] = json!(uuid);
    }
    Json(reply).into_response()
}

/// `POST /sessions/prewarm` — start a paused Claude stream session's
/// `--resume` CLI ahead of its next message, held out of sight until the
/// `/sessions/spawn-managed` that presents `warm` claims it (see
/// [`crate::providers::claude_stream::warm`]). The body is that spawn's,
/// without `first_message`. Nothing is registered, recorded or published:
/// the row stays exactly as it was.
///
/// Answers `{"prewarmed": true}`, or `{"prewarmed": false, "reason"}` when
/// this session is not pre-warmed (it is live, its start failed, its engine is not this one, a
/// `SessionStart` hook is configured, its worktree is busy, it could not run
/// under a shim where nothing else would kill it with the engine, or it was
/// discarded before it was held). A malformed request is a 400.
pub async fn handle_prewarm(
    State(store): State<SessionStore>,
    State(db): State<crate::store::Db>,
    Json(mut payload): Json<SpawnManagedPayload>,
) -> impl IntoResponse {
    let skip = |reason: &str| Json(json!({ "prewarmed": false, "reason": reason })).into_response();
    if payload.provider != Provider::Claude {
        return (
            StatusCode::BAD_REQUEST,
            "only Claude stream sessions are pre-warmed",
        )
            .into_response();
    }
    let Some(token) = payload.warm.clone().filter(|t| !t.is_empty()) else {
        return (StatusCode::BAD_REQUEST, "a pre-warm needs its warm token").into_response();
    };
    let Some(resume) = payload.resume.clone().filter(|_| !payload.fork) else {
        return (StatusCode::BAD_REQUEST, "only a resume is pre-warmed").into_response();
    };
    if payload.first_message.is_some() {
        return (StatusCode::BAD_REQUEST, "a pre-warm carries no message").into_response();
    }
    if payload.session_id.as_deref().is_some_and(|id| id != resume) {
        return (
            StatusCode::BAD_REQUEST,
            "a pre-warm resumes its own session",
        )
            .into_response();
    }
    if !crate::daemon::api::valid_session_id(&resume) {
        return (StatusCode::BAD_REQUEST, "invalid session_id").into_response();
    }
    if let Some(problem) = cwd_problem(&payload.cwd) {
        return (StatusCode::BAD_REQUEST, problem).into_response();
    }
    let adapter = &crate::providers::claude_stream::ADAPTER
        as &dyn crate::providers::adapter::ProviderAdapter;
    // The same normalization `handle_managed` applies, so the launch built
    // here is the one the claiming spawn builds.
    adapter.prepare_spawn(&mut payload);
    match normalize_model_input(
        payload.provider.as_str(),
        payload.model.as_deref(),
        payload.model_identity.as_deref(),
        payload.context_window,
    ) {
        Ok(Some(selection)) => payload.model = Some(selection.legacy_model),
        Ok(None) => {}
        Err(err) => return (StatusCode::BAD_REQUEST, err.code()).into_response(),
    }
    if store.is_managed(&resume)
        || store
            .get(&resume)
            .is_some_and(|state| state.mode != crate::session::state::SessionMode::Stopped)
    {
        return skip("live");
    }
    // Nothing to resume: its next launch starts anew (or copies again).
    crate::session::transcript::allow_spawn_env(&payload.env);
    if store.start_failed(&resume) {
        return skip("never-started");
    }
    if let Some(outside) = payload.outside.clone() {
        let provider = &payload.provider;
        use super::outside::CopyState;
        match super::outside::copy_state(&store, &db, provider, &payload.cwd, &outside, &resume)
            .await
        {
            CopyState::Written => {}
            CopyState::Unwritten => return skip("never-started"),
            CopyState::Lost => return skip("transcript-missing"),
        }
        if super::outside::keep_originals(&mut payload.extra_args, &payload.cwd, None).is_err() {
            return skip("settings");
        }
    } else if !super::outside::unwritten_fork_of(&store, &db, &payload.cwd, &resume)
        .await
        .is_empty()
    {
        return skip("never-started");
    }
    crate::agent_shim::last_agent_gone(&resume).await;
    payload.conversation = claude_conversation(&store, &db, &resume).await;
    let bin = payload
        .bin
        .clone()
        .unwrap_or_else(|| resolve_provider_bin(payload.provider.as_str()));
    let lease = |id: &str| db.execution_lease(id);
    let prepared = match lease(&resume).and_then(|pinned| {
        store
            .engines
            .prepare_resume(pinned.as_ref(), pinned.as_ref(), &payload, &bin)
    }) {
        Ok(prepared) => prepared,
        Err(_) => return skip("engine"),
    };
    if !prepared.is_native() {
        return skip("engine");
    }
    if let Some(found) = crate::providers::claude_stream::warm::session_start_hook(
        &payload.cwd,
        &payload.env,
        &payload.extra_args,
    ) {
        tracing::info!(session = %resume, hook = %found.display(), "claude pre-warm skipped: a SessionStart hook is configured");
        return skip("session-start-hook");
    }
    // The admission a launch here takes, held only until the pre-warm is
    // listed (`GET /sessions/prewarm/held`), where worktree cleanup sees it as a
    // launch's row: so cleanup cannot slip in between, and a held pre-warm
    // never blocks maintenance.
    let admission = match super::worktree_admission::WorktreeAdmission::acquire(&payload.cwd) {
        Ok(admission) => admission,
        Err(err) => {
            tracing::info!(session = %resume, %err, "claude pre-warm skipped: the worktree is busy");
            return skip("worktree-busy");
        }
    };
    let facade = crate::providers::Facade {
        mcp_url: payload.mcp.clone(),
        instructions: payload.instructions.clone(),
    };
    let cfg = crate::providers::claude_stream::spawn_config(&resume, &payload, bin, None, facade);
    match crate::providers::claude_stream::warm::prewarm(
        &store.warm,
        &token,
        cfg,
        crate::providers::claude_stream::warm::WARM_TTL,
        admission,
    )
    .await
    {
        Ok(None) => Json(json!({ "prewarmed": true })).into_response(),
        Ok(Some(reason)) => skip(reason),
        Err(err) => {
            tracing::warn!(?err, session = %resume, "claude pre-warm failed to start");
            skip("start-failed")
        }
    }
}

/// `GET /sessions/prewarm/held` — the pre-warms held now, oldest first:
/// `[{"session_id", "cwd"}]`. A pre-warmed CLI has no row, so worktree
/// cleanup reads this beside the session rows (under its maintenance
/// lease) and treats each `cwd` as in use.
pub async fn handle_prewarm_list(State(store): State<SessionStore>) -> impl IntoResponse {
    let held: Vec<Value> = store
        .warm
        .held()
        .into_iter()
        .map(|(session_id, cwd)| json!({ "session_id": session_id, "cwd": cwd }))
        .collect();
    Json(Value::Array(held))
}

/// `POST /sessions/prewarm/discard` body.
#[derive(Debug, Default, Deserialize)]
pub struct PrewarmDiscardPayload {
    /// Only this session's pre-warm; absent = any session.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Only the pre-warm started with this token (`warm`); absent = any.
    /// A token that names nothing held is remembered, so its pre-warm is
    /// refused should it arrive after the discard.
    #[serde(default)]
    pub token: Option<String>,
}

/// `POST /sessions/prewarm/discard` — stop the held pre-warms (of one
/// session, or one token, when named) unless a spawn has claimed them.
/// `{"discarded": bool}`.
pub async fn handle_prewarm_discard(
    State(store): State<SessionStore>,
    Json(payload): Json<PrewarmDiscardPayload>,
) -> impl IntoResponse {
    let discarded = store
        .warm
        .discard(payload.session_id.as_deref(), payload.token.as_deref());
    Json(json!({ "discarded": discarded }))
}

/// Why an ACP spawn cannot start: no agent id, or no usable command.
fn acp_spawn_problem(payload: &SpawnManagedPayload) -> Option<String> {
    if payload
        .acp_agent
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return Some("an acp spawn needs acp_agent".into());
    }
    match payload.bin.as_deref() {
        None => Some("an acp spawn needs the agent's command in bin".into()),
        Some(bin) => crate::providers::acp_agent::command_problem(bin),
    }
}

/// A session deleted from History starts again under its id: with what its
/// provider's file has. Whether it had been deleted.
async fn used_again(conv: &ConversationStore, id: &str) -> bool {
    let was_deleted = conv.is_deleting(id);
    if was_deleted {
        let (conv, id) = (conv.clone(), id.to_owned());
        let _ = tokio::task::spawn_blocking(move || conv.used_again(&id)).await;
    }
    was_deleted
}

/// Takes [`used_again`] back after a start that was refused: what the chat was
/// given for it goes again.
async fn stays_deleted(conv: &ConversationStore, id: &str) {
    if conv.is_driven(id) {
        return;
    }
    let (conv, id) = (conv.clone(), id.to_owned());
    let _ = tokio::task::spawn_blocking(move || conv.delete_chat(&id).finish()).await;
}

/// What a fork starts from, resolved before the new session is published.
#[derive(Debug, Clone, Default)]
pub struct ForkPlan {
    /// The last record of the source's file that the fork keeps (`None` = the
    /// whole conversation). Of Claude also its `--resume-session-at`.
    pub resume_at: Option<String>,
    /// Codex: the source thread to `thread/fork`. Claude: the conversation to
    /// resume, if it is not the source's own id ([`claude_transcripts`]).
    pub thread: Option<String>,
    /// Codex: `thread/fork.lastTurnId`, the last turn kept (`None` = all).
    pub last_turn_id: Option<String>,
    /// What the new session shows of the source's chat.
    pub history: Option<ForkedChat>,
}

/// What the saved chat of a fork begins with.
#[derive(Debug, Clone)]
pub enum ForkedChat {
    /// The chat of the session `source`, up to its message `before`.
    Of {
        source: String,
        before: Option<String>,
    },
    /// A conversation from outside, in this file.
    File(std::path::PathBuf),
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
    db: &crate::store::Db,
    payload: &SpawnManagedPayload,
) -> Result<ForkPlan, (StatusCode, String)> {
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
    if let Some(outside) = &payload.outside {
        return super::outside::fork_plan(&payload.provider, source, outside).await;
    }
    let plan = crate::providers::adapter::managed_adapter(&payload.provider)
        .and_then(|adapter| adapter.fork_plan(store, conv, db, payload, source, before));
    match plan {
        Some(plan) => plan.await,
        None => Err((
            StatusCode::BAD_REQUEST,
            format!("forking is not supported for {} sessions", payload.provider),
        )),
    }
}

/// What a fork of `source` shows: its chat, not the provider's file, which may
/// hold less, or what was taken back. Up to the message `before`, which has to
/// be there.
async fn forked_chat(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &crate::store::Db,
    source: &str,
    before: Option<&str>,
) -> Result<ForkedChat, (StatusCode, String)> {
    let conflict = |why: String| (StatusCode::CONFLICT, why);
    let brought = super::chat_import::bring_up_whole(conv, db, source, store.get(source)).await;
    brought.map_err(conflict)?;
    if let Some(before) = before {
        let (owner, from, uuid) = (conv.clone(), source.to_owned(), before.to_owned());
        let shown = tokio::task::spawn_blocking(move || owner.has_message(&from, &uuid)).await;
        if !shown.unwrap_or(false) {
            let why = "that message is not in the source's visible history";
            return Err(conflict(why.into()));
        }
    }
    Ok(ForkedChat::Of {
        source: source.to_owned(),
        before: before.map(str::to_owned),
    })
}

/// Claude's fork: `--resume-session-at` the transcript entry before the fork
/// point, with the source's chat up to there. The Claude stream adapter's
/// `fork_plan`.
pub(crate) async fn claude_fork_plan(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &crate::store::Db,
    payload: &SpawnManagedPayload,
    source: &str,
    before: Option<&str>,
) -> Result<ForkPlan, (StatusCode, String)> {
    use crate::session::conversation::transcript_parent_of;
    let bad = |status: StatusCode, problem: &str| (status, problem.to_string());
    let mut plan = ForkPlan::default();
    let state = store.get(source).unwrap_or_else(|| {
        let mut state =
            crate::session::SessionState::new(source.to_string(), Some(payload.cwd.clone()));
        state.provider = Provider::Claude;
        state
    });
    let path = match state.transcript_path.clone() {
        Some(path) => Some(path),
        None => crate::session::claude_subagents::discover_parent(&state).await,
    };
    // A copy from outside shows its history before it has any of its own.
    if path.is_none()
        && (conv.has_conversation(source) || conv.has_saved(source))
        && !state.conversation_recorded()
    {
        return Err(bad(
            StatusCode::CONFLICT,
            "nothing has been said in that session yet; send it a message, then fork it",
        ));
    }
    // After a `/clear` the message may be in any of several.
    let mut path = path;
    let transcripts = claude_transcripts(store, db, source).await;
    for transcript in transcripts {
        let here = match before {
            Some(before) => {
                let found = transcript_parent_of(&transcript, before).await;
                found.is_ok_and(|parent| parent.is_some())
            }
            None => true,
        };
        if here {
            plan.thread = crate::session::state::transcript_id(&transcript).map(str::to_owned);
            path = Some(transcript);
            break;
        }
    }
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
    plan.history = Some(forked_chat(store, conv, db, source, before).await?);
    Ok(plan)
}

/// Codex's fork: `thread/fork` from the source's recorded thread, cut at the
/// turn its live driver names. The Codex adapter's `fork_plan`.
pub(crate) async fn codex_fork_plan(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &crate::store::Db,
    source: &str,
    before: Option<&str>,
) -> Result<ForkPlan, (StatusCode, String)> {
    use crate::session::conversation::turn_end;
    let bad = |status: StatusCode, problem: &str| (status, problem.to_string());
    let mut plan = ForkPlan {
        thread: crate::providers::codex_rollout::thread_for(source),
        ..ForkPlan::default()
    };
    if plan.thread.is_none() {
        return Err(bad(
            StatusCode::CONFLICT,
            "no codex thread is recorded for the source session",
        ));
    }
    let mut from = before.map(str::to_owned);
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
            Ok(Err(_)) => return Err(bad(StatusCode::GONE, "the source session's driver is gone")),
            Err(_) => {
                return Err(bad(
                    StatusCode::GATEWAY_TIMEOUT,
                    "the source session did not name a fork point",
                ))
            }
        };
        let named = |key: &str| point.get(key).and_then(Value::as_str).map(str::to_owned);
        plan.last_turn_id = named("lastTurnId");
        plan.resume_at = plan.last_turn_id.as_deref().map(turn_end);
        // Codex keeps whole turns.
        from = named("before").or(from);
    }
    plan.history = Some(forked_chat(store, conv, db, source, from.as_deref()).await?);
    Ok(plan)
}

/// Existing native delegation, owned by ClaudemonEngine. Admission and engine
/// resolution have completed before this function may publish a session.
pub(crate) fn start_native_managed(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &crate::store::Db,
    session_id: &str,
    mut payload: SpawnManagedPayload,
    bin: String,
    persisted_selection: Option<crate::session::windows::PersistedModelSelection>,
) -> bool {
    let saved_chat = payload.saved_chat.take();
    let session_id = session_id.to_string();
    let adapter = crate::providers::adapter::managed_adapter(&payload.provider)
        .expect("handle_managed admits only providers with a managed adapter");
    // Recorded before the driver can send them: a prepending adapter's
    // instructions end up inside the provider transcript's first user
    // message, and a fork's transcript copies its source's. Every replay
    // takes them back off (`session::launch_preamble`).
    let preambles = crate::session::launch_preamble::prepare_for_spawn(
        db,
        &session_id,
        adapter.prepends_instructions(),
        payload.instructions.as_deref(),
        payload.resume.as_deref().filter(|_| payload.fork),
    );
    let register_and_spawn = |generation: Option<u64>| {
        // Same attribution stamp as the PTY path, and for the same reason. Only
        // Claude has per-config-root accounts, so recording it for a codex/copilot
        // session would assert something that has no meaning there. Stamped
        // with the registration, with Claude's transport (its managed adapter
        // is the stream one), so the history's first record of the session
        // (perhaps its only one, for a session never used) carries both.
        let claude = adapter.bills_claude_account();
        let config_root =
            claude.then(|| crate::session::account_usage::root_from_spawn_env(&payload.env));
        let goes_on = payload.resume.is_some() && !payload.fork;
        let used = goes_on.then(|| store.used(db, &session_id));
        store.register_managed_as(
            &session_id,
            &payload.cwd,
            payload.provider.clone(),
            claude.then_some(crate::session::state::Transport::Stream),
            config_root.as_deref(),
        );
        // A resume of a session evicted from memory counts on from its history.
        store.restore_use(db, &session_id);
        // After the row is (re)registered, so a previous life's teardown
        // cannot drop them, and before any seed or prompt reaches the log.
        conv.set_launch_preambles(&session_id, preambles.clone());
        conv.set_decisions(&session_id, db.decisions(&session_id));
        let provider = payload.provider.as_str();
        conv.open_chat(&session_id, provider, Some(&payload.cwd), saved_chat);
        if matches!(payload.provider, Provider::Claude | Provider::Codex) {
            let is_new = payload.resume.is_none() && !payload.fork;
            store.unsent().of(&session_id).begins(is_new);
        }
        // Queued BEFORE the driver task starts and before the 200 below, so it is
        // waiting when `register_managed_input` drains it. Doing it here rather
        // than leaving it to the caller is the whole point: `register_managed`
        // above marks the row `Input` while attaching no wrapper, so a caller that
        // spawned and then posted a message would be refused with a 404 for as long
        // as the provider takes to boot.
        let first_message_queued = payload.first_message.as_deref().is_some_and(|text| {
            store.queue_first_message(&session_id, text, payload.first_message_uuid.clone())
        });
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
        let fork = payload.fork_plan.clone().filter(|_| payload.fork);
        adapter.spawn(crate::providers::adapter::ManagedLaunch {
            store,
            conv,
            session_id: &session_id,
            payload: &payload,
            bin,
            fork: fork.as_ref(),
            facade,
            used: used.unwrap_or_default(),
            generation,
        });
        first_message_queued
    };
    // Codex row publication and driver ownership are one transaction. Other
    // providers retain their existing claim points and lifecycle behavior.
    if adapter.claims_generation_at_spawn() {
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
    /// `/providers/acp/models` only: the configured agent's id. Its command
    /// comes from the host's config ([`super::ACP_AGENTS`]), never from here.
    #[serde(default)]
    pub agent: Option<String>,
    /// `/providers/acp/models` only: start the agent now instead of answering
    /// from the cache, and quote its stderr when it fails, which may hold what
    /// its configured `env` gave it. Only the host may ask, for its owner:
    /// refused over HTTP ([`super::embedded::HostCommand`]).
    #[serde(default)]
    pub test: bool,
    /// `/providers/claude/models` only: the launch profile whose login to
    /// ask. Its folder comes from the host ([`super::PROFILE_ROOTS`]), never
    /// from here; absent is the default login.
    #[serde(default)]
    pub profile: Option<String>,
}

/// The config root `profile` signs in from, as the host says.
fn profile_root(
    profile: Option<&str>,
    host: Option<&super::ProfileRootResolver>,
) -> Result<String, String> {
    match profile.map(str::trim).filter(|id| !id.is_empty()) {
        None => Ok(String::new()),
        Some(id) => host
            .and_then(|root| root(id))
            .ok_or_else(|| format!("unknown launch profile {id:?}")),
    }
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
/// has no override tier: whoever starts it names a binary with
/// `WKS_<PROVIDER>_BIN` instead.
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
///
/// `claude` answers differently: Claude Code lists its models in its
/// `initialize` reply, so this serves the asked profile's list (else the
/// default login's) as that CLI last gave it (`{ "models": [<CLI rows>], "fetchedAt": <unix ms> }`; see
/// [`crate::session::claude_models`]), asking it again once the list is stale.
pub async fn handle_provider_models(
    State(store): State<SessionStore>,
    Path(provider): Path<String>,
    from_host: Option<axum::Extension<super::embedded::HostCommand>>,
    Query(q): Query<ProviderModelsQuery>,
) -> impl IntoResponse {
    if q.test && from_host.is_none() {
        return (StatusCode::FORBIDDEN, "only the host can test an agent").into_response();
    }
    let host = super::PROVIDER_BINARIES.read().unwrap().clone();
    if provider == "claude" {
        let bin = resolve_provider_bin_with("claude", host.as_ref());
        let roots = super::PROFILE_ROOTS.read().unwrap().clone();
        let root = match profile_root(q.profile.as_deref(), roots.as_ref()) {
            Ok(root) => root,
            Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
        };
        return match crate::session::claude_models::current(&store, &bin, &root).await {
            Ok(list) => Json(json!({
                "models": list.models,
                "fetchedAt": list.fetched_at.unix_timestamp_nanos() / 1_000_000,
            }))
            .into_response(),
            Err(err) => (StatusCode::BAD_GATEWAY, err).into_response(),
        };
    }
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
    let Some(adapter) =
        crate::providers::adapter::managed_adapter(&Provider::from(provider.as_str()))
            .filter(|adapter| adapter.lists_models())
    else {
        return (
            StatusCode::BAD_REQUEST,
            format!("unsupported managed provider: {provider}"),
        )
            .into_response();
    };
    if adapter.provider() == Provider::Acp {
        return acp_models(q).await;
    }
    if let Some(ignored) = q.bin.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        tracing::debug!(%provider, ignored, "ignoring caller-supplied models binary");
    }
    let bin = resolve_provider_bin_with(&provider, host);
    let cwd = q.cwd.unwrap_or_else(|| ".".to_string());
    let result = adapter.list_models(&bin, &cwd).await;
    match result {
        Ok(models) => Json(json!({ "models": models })).into_response(),
        Err(err) => {
            tracing::warn!(?err, %provider, "listing provider models failed");
            (StatusCode::BAD_GATEWAY, format!("{err}")).into_response()
        }
    }
}

/// `GET /providers/acp/models?agent=<id>`: the agent comes from the host's
/// configured list; an unknown id (or no host) is a 400.
async fn acp_models(q: ProviderModelsQuery) -> axum::response::Response {
    let id = q.agent.as_deref().map(str::trim).unwrap_or_default();
    if id.is_empty() {
        return (StatusCode::BAD_REQUEST, "acp models need ?agent=<id>").into_response();
    }
    let resolver = super::ACP_AGENTS.read().unwrap().clone();
    let Some(def) = resolver.and_then(|resolve| resolve(id)) else {
        return (
            StatusCode::BAD_REQUEST,
            format!("no ACP agent `{id}` is configured"),
        )
            .into_response();
    };
    let cwd = q.cwd.unwrap_or_else(|| ".".to_string());
    let models = if q.test {
        crate::providers::acp_agent::test(def, cwd).await
    } else {
        crate::providers::acp_agent::list_models(def, cwd).await
    };
    match models {
        Ok(models) => Json(json!({ "models": models })).into_response(),
        // Its stderr may hold what the agent was given: not for the log.
        Err(err) if q.test => (StatusCode::BAD_GATEWAY, format!("{err:#}")).into_response(),
        Err(err) => {
            tracing::warn!(?err, agent = id, "listing ACP agent models failed");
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

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_command_running_in_a_terminal_is_reported_until_it_ends() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let db = crate::store::Db::open(crate::testtmp::db_path("pty-job")).unwrap();
        // The payload the hub's `terminals.create` sends.
        let payload: SpawnPayload = serde_json::from_value(json!({
            "argv": ["/bin/sh", "-i", "-c", "sleep 3; true"], "cwd": std::env::temp_dir(),
            "cols": 80, "rows": 24, "plain": false,
        }))
        .unwrap();
        let id = format!("pty-job-{}", std::process::id());
        let response = start_native_pty(&store, &conv, &db, &id, payload, None);
        assert_eq!(response.status(), StatusCode::OK);
        for want in [true, false] {
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                while crate::shell_jobs::running().contains(&"sleep".to_owned()) != want {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("reported running: {want}"));
        }
    }

    /// A terminal Claude whose hooks never arrived is known by its
    /// transcript alone when it exits: its row stays, is recorded and can be
    /// resumed. One that wrote none leaves nothing, and neither does a plain
    /// terminal, even where the disk could not be read.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_closing_terminal_agent_is_kept_unless_proven_unused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testtmp::dir().join(format!("pty-close-{}", Uuid::new_v4()));
        let project = dir.join("root/projects/-work");
        std::fs::create_dir_all(&project).unwrap();
        // Writes `$2.jsonl` when told to (`$1`), as the CLI does with its
        // first message, and exits.
        let bin = dir.join("claude");
        std::fs::write(
            &bin,
            "#!/bin/sh\n[ \"$1\" = used ] && echo '{}' > \"$3/$2.jsonl\"\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let db = crate::store::Db::open(crate::testtmp::db_path("pty-close")).unwrap();
        crate::daemon::history::spawn(store.clone(), db.clone());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let mut updates = store.subscribe();
        let id = |name: &str| format!("pty-close-{}-{name}", std::process::id());
        let run = |name: &str, argv: Value| {
            let payload: SpawnPayload = serde_json::from_value(json!({
                "argv": argv, "cwd": dir.to_string_lossy(), "cols": 80, "rows": 24,
                "env": { "CLAUDE_CONFIG_DIR": dir.join("root").to_string_lossy() },
            }))
            .unwrap();
            let response = start_native_pty(&store, &conv, &db, &id(name), payload, None);
            assert_eq!(response.status(), StatusCode::OK);
        };
        let project = project.to_string_lossy().into_owned();
        run("used", json!([bin, "used", id("used"), project]));
        run("unused", json!([bin, "unused", id("unused"), project]));
        run("shell", json!(["/bin/sh", "-c", "exit 0"]));
        let mut ended = HashMap::new();
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while ended.len() < 3 {
                let update = updates.recv().await.unwrap();
                if matches!(update.event.as_str(), "SessionEnd" | "SessionRemoved") {
                    ended.insert(update.session_id, update.event);
                }
            }
        })
        .await
        .expect("every terminal closes");
        assert_eq!(ended[&id("used")], "SessionEnd");
        assert_eq!(ended[&id("unused")], "SessionRemoved");
        assert_eq!(ended[&id("shell")], "SessionRemoved");
        assert!(store.get(&id("unused")).is_none() && store.get(&id("shell")).is_none());
        let row = store.get(&id("used")).expect("kept");
        assert_eq!(row.mode, crate::session::SessionMode::Stopped);
        assert!(!row.is_empty_stopped());
        let mut recorded = None;
        for _ in 0..500 {
            recorded = db.history_row(&id("used")).unwrap();
            if recorded.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(recorded.expect("recorded").transcript_path.is_some());

        // A folder that cannot be read leaves the question open: the agent
        // is kept, a plain terminal still is not.
        let folder = dir.join("root/projects/loop");
        std::os::unix::fs::symlink(&folder, &folder).unwrap();
        run("unsure", json!([bin, "unused", id("unsure"), project]));
        run("shell-2", json!(["/bin/sh", "-c", "exit 0"]));
        let closed = |name: &str| {
            store
                .get(&id(name))
                .is_none_or(|s| s.mode == crate::session::SessionMode::Stopped)
        };
        for _ in 0..1000 {
            if closed("unsure") && closed("shell-2") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(store.get(&id("unsure")).is_some());
        assert!(store.get(&id("shell-2")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A resume that must rejoin its conversation is refused before it
    /// starts when the provider keeps no record of it (it would otherwise
    /// start fresh under the old id), or cannot resume at all.
    #[test]
    fn a_required_resume_with_nothing_recorded_is_refused() {
        let unrecorded = format!("never-recorded-{}", Uuid::new_v4());
        let payload = |provider: &str, extra: Value| -> SpawnManagedPayload {
            let mut body = json!({
                "provider": provider, "cwd": "/work", "resume": unrecorded,
                "require_resume": true,
            });
            for (key, value) in extra.as_object().unwrap() {
                body[key] = value.clone();
            }
            serde_json::from_value(body).unwrap()
        };
        for provider in ["codex", "copilot", "antigravity"] {
            let problem = strict_resume_problem(&payload(provider, json!({}))).unwrap();
            assert!(
                problem.contains("cannot be resumed"),
                "{provider}: {problem}"
            );
            assert!(
                problem.contains("not started fresh"),
                "{provider}: {problem}"
            );
        }
        let acp = payload("acp", json!({"acp_agent": "fake"}));
        assert!(strict_resume_problem(&acp)
            .unwrap()
            .contains("cannot be resumed"));
        // No agent: no record to find.
        assert!(strict_resume_problem(&payload("acp", json!({}))).is_some());
        for provider in ["opencode", "pi"] {
            let problem = strict_resume_problem(&payload(provider, json!({}))).unwrap();
            assert!(problem.contains("cannot resume"), "{provider}: {problem}");
        }
        // Claude's CLI refuses an unknown id itself.
        assert!(strict_resume_problem(&payload("claude", json!({}))).is_none());
        // A fork or a fresh launch is no required resume.
        assert!(strict_resume_problem(&payload("claude", json!({"fork": true}))).is_some());
        let mut fresh = payload("codex", json!({}));
        fresh.resume = None;
        assert!(strict_resume_problem(&fresh).is_some());
        // Off by default: the ordinary resume falls back as before.
        let mut lenient = payload("codex", json!({}));
        lenient.require_resume = false;
        assert!(strict_resume_problem(&lenient).is_none());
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
        let db = crate::store::Db::open(crate::testtmp::db_path("fork")).unwrap();
        conv.save_chats_in(&crate::testtmp::db_path("fork-chats"), &db);
        // How many items the fork's chat starts with.
        let chat_of = |conv: &ConversationStore, id: &str, plan: &ForkPlan| {
            let history = plan.history.as_ref().unwrap();
            let resume_at = plan.resume_at.as_deref();
            let fork = (id, &Provider::Claude);
            crate::daemon::chat_import::start_forked(conv, &db, fork, history, resume_at).unwrap();
            conv.whole_chat(id).unwrap().unwrap().items.len()
        };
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
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            subagents: Vec::new(),
            last_turn: None,
        }]);
        let plan = resolve_fork(&store, &conv, &db, &fork_payload("claude", Some("u2")))
            .await
            .unwrap();
        assert_eq!(plan.resume_at.as_deref(), Some("a1"));
        assert_eq!(
            chat_of(&conv, "early", &plan),
            2,
            "not the forked-away turn"
        );
        let whole = resolve_fork(&store, &conv, &db, &fork_payload("claude", None))
            .await
            .unwrap();
        assert_eq!(whole.resume_at, None);
        assert_eq!(chat_of(&conv, "whole", &whole), 4);
        let first = resolve_fork(&store, &conv, &db, &fork_payload("claude", Some("u1")))
            .await
            .unwrap_err();
        assert_eq!(first.0, StatusCode::BAD_REQUEST);
        let unknown = resolve_fork(&store, &conv, &db, &fork_payload("claude", Some("zz")))
            .await
            .unwrap_err();
        assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_resume_keeps_what_the_chat_has_of_anothers_transcript_before_what_comes() {
        let row = |id: &str, hour: u8| {
            serde_json::json!({ "type": "user", "uuid": id, "parentUuid": null,
                "timestamp": format!("2026-01-01T{hour:02}:00:00.000Z"),
                "message": { "role": "user", "content": id } })
        };
        let (dir, others) =
            crate::session::conversation::tests::transcript_fixture(&[row("theirs", 2)]);
        let first = std::path::Path::new(&others).with_file_name("s.jsonl");
        std::fs::write(&first, format!("{}\n", row("first", 1))).unwrap();
        for (is_loaded, is_told) in [(true, false), (false, false), (true, true), (false, true)] {
            let store = SessionStore::new();
            let conv = ConversationStore::new();
            let db =
                crate::store::Db::open(dir.0.join(format!("{is_loaded}{is_told}.db"))).unwrap();
            conv.save_chats_in(&crate::testtmp::db_path("resume-chats"), &db);
            let mut state = crate::session::SessionState::new("s".into(), Some("/work".into()));
            state.mode = crate::session::SessionMode::Stopped;
            state.user_prompts = 2;
            state.transcript_path = Some(others.clone());
            state.earlier_transcripts = vec![first.to_string_lossy().into_owned()];
            state.may_be_anothers = true;
            let facts = crate::store::history::HistoryFacts::from_state(&state);
            db.record_history(&[(facts, true)]).unwrap();
            if is_told {
                let mut other = crate::session::SessionState::new("o".into(), None);
                other.transcript_path = Some(others.clone());
                let facts = crate::store::history::HistoryFacts::from_state(&other);
                db.record_history(&[(facts, true)]).unwrap();
            }
            if is_loaded {
                store.hydrate(db.load_recent_sessions(10).unwrap());
            }
            assert_eq!(resumed_conversation(&store, &conv, &db, "s").await, None);
            let chat = conv.whole_chat("s").unwrap().unwrap();
            let said: Vec<_> = chat
                .items
                .iter()
                .map(|item| serde_json::json!(item)["text"].clone())
                .collect();
            // What something says is another session's goes.
            let wanted = if is_told {
                &["first"][..]
            } else {
                &["first", "theirs"]
            };
            assert_eq!(said, wanted);
            assert!(store.get("s").is_none_or(|state| !state.may_be_anothers));
        }
    }

    #[tokio::test]
    async fn fork_refuses_what_it_cannot_resolve() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let db = crate::store::Db::open(crate::testtmp::db_path("fork")).unwrap();
        // Codex: the source thread must be recorded.
        let no_thread = resolve_fork(&store, &conv, &db, &fork_payload("codex", None))
            .await
            .unwrap_err();
        assert_eq!(no_thread.0, StatusCode::CONFLICT);
        let other = resolve_fork(&store, &conv, &db, &fork_payload("copilot", None))
            .await
            .unwrap_err();
        assert_eq!(other.0, StatusCode::BAD_REQUEST);
        let mut no_source = fork_payload("claude", None);
        no_source.resume = None;
        assert_eq!(
            resolve_fork(&store, &conv, &db, &no_source)
                .await
                .unwrap_err()
                .0,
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

    #[test]
    fn a_model_list_names_a_profile_never_a_folder() {
        let host: crate::daemon::ProfileRootResolver = std::sync::Arc::new(|id: &str| match id {
            "work" => Some("/profiles/work".into()),
            "default" => Some(String::new()),
            _ => None,
        });
        assert_eq!(profile_root(None, Some(&host)).unwrap(), "");
        assert_eq!(profile_root(Some(" "), Some(&host)).unwrap(), "");
        assert_eq!(profile_root(Some("default"), Some(&host)).unwrap(), "");
        assert_eq!(
            profile_root(Some("work"), Some(&host)).unwrap(),
            "/profiles/work"
        );
        assert!(profile_root(Some("/etc"), Some(&host)).is_err());
        assert!(profile_root(Some("work"), None).is_err());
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

    /// A standalone daemon (no host override) runs the launcher named by
    /// `WKS_<PROVIDER>_BIN` in its environment; a host override wins.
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
            agent: None,
            test: false,
            profile: None,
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
            State(SessionStore::new()),
            Path("../../bin/sh".to_string()),
            None,
            Query(ProviderModelsQuery {
                cwd: None,
                bin: None,
                agent: None,
                test: false,
                profile: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    /// A test quotes what an agent said, so no local program may ask for one.
    #[tokio::test]
    async fn an_agent_is_tested_for_the_host_only() {
        let status = |host: Option<axum::Extension<super::super::embedded::HostCommand>>| async move {
            let query = json!({"agent": "not-configured", "test": true});
            handle_provider_models(
                State(SessionStore::new()),
                Path("acp".to_string()),
                host,
                Query(serde_json::from_value(query).unwrap()),
            )
            .await
            .into_response()
            .status()
        };
        assert_eq!(status(None).await, StatusCode::FORBIDDEN);
        let host = Some(axum::Extension(super::super::embedded::HostCommand));
        assert_eq!(status(host).await, StatusCode::BAD_REQUEST);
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
