//! Session spawn: the app-server/TUI start, the rollout fallback and its
//! TUI argv.

use std::collections::VecDeque;
use std::process::Stdio;

use anyhow::Context;
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::connect_async;
use workspacer_kernel::CodexAccess;

use super::screen::Screen;
use super::*;
use crate::child_env::SanitizeChildEnvironment;
use crate::protocol::Signal;
use crate::providers::port::Port;
use crate::providers::Facade;
use crate::providers::SpawnExtras;
use crate::session::conversation::ConversationItem;
use crate::session::{ConversationStore, SessionStore};
use crate::wrapper::pty;

/// Spawn and drive a Codex-managed session in the background. Returns
/// immediately; the session id is already registered in `store` by the caller.
#[allow(clippy::too_many_arguments)]
pub fn spawn_session(
    store: SessionStore,
    conv: ConversationStore,
    session_id: String,
    generation: u64,
    cwd: String,
    model: Option<String>,
    effort: Option<String>,
    context_window: Option<u64>,
    bin: String,
    access: CodexAccess,
    headless: bool,
    resume_thread: Option<String>,
    fork: Option<CodexFork>,
    facade: Facade,
    // The profile's CODEX_HOME and its extra argv (`codex -p <preset>`).
    // Carried, not interpreted: the daemon does not decide what a Codex
    // profile means, it only stops dropping it. See `SpawnExtras`.
    extras: SpawnExtras,
) {
    // The caller claimed this token atomically with managed row publication.
    tokio::spawn(async move {
        let mut evidence = DriverEvidence::new(&session_id, generation);
        let result = run_session(
            &store,
            &conv,
            &session_id,
            &cwd,
            model,
            effort,
            context_window,
            &bin,
            access,
            headless,
            resume_thread,
            fork,
            &facade,
            &extras,
            &mut evidence,
            None,
        )
        .await;
        if result.is_err() {
            tracing::warn!(session = %session_id, generation, reason = ?evidence.reason,
                cleanup = ?evidence.cleanup, "codex managed session ended with error");
        }
        // Both drops belong to this lifetime or to neither. Forgetting the
        // conversation unconditionally was the hole left beside the guarded
        // teardown: for a driver-fed provider there is no transcript to rebuild
        // from, so a superseded exit erased the successor's visible history for
        // good.
        settle(&store, &conv, (&session_id, generation)).await;
        finish_driver(&store, &conv, &mut evidence);
    });
}

/// Tell in the chat what Codex did not get, if the session is still this
/// driver's.
pub(super) async fn settle(
    store: &SessionStore,
    conv: &ConversationStore,
    (session_id, generation): (&str, u64),
) {
    if store.owns_generation(session_id, generation) {
        crate::session::unsent::settle(store, conv, session_id).await;
    }
}

pub(super) fn finish_driver(
    store: &SessionStore,
    conv: &ConversationStore,
    evidence: &mut DriverEvidence,
) {
    #[cfg(unix)]
    if let Some(signal) = evidence
        .exit_status
        .and_then(|status| std::os::unix::process::ExitStatusExt::signal(&status))
    {
        // Read only for a provider that ended by itself: its own cleanup
        // signals the app-server too.
        if store.is_managed(&evidence.session) {
            store.note_exit(
                &evidence.session,
                evidence.generation,
                format!("it was stopped by signal {signal}"),
            );
        }
    }
    let _ = store.deregister_managed_with(&evidence.session, evidence.generation, || {
        conv.forget(&evidence.session);
    });
    evidence.record("driver_terminal");
}

/// Shown in the conversation when a codex session degrades to the rollout
/// fallback, so the degradation is legible to whoever dispatched it rather than
/// being inferred from a missing structured result.
pub(super) const DEGRADED_NOTICE: &str = "⚠️ Codex degraded to the rollout fallback: the \
app-server RPC path was unavailable, so this session runs as a terminal UI with \
its transcript tailed into the GUI. Workspacer MCP tools and role instructions \
are still attached; approvals happen in the Term view, and text arrives in \
transcript-sized chunks rather than token deltas.";

/// The same degradation, but for a session that was asked for HEADLESS. It says
/// the extra thing that matters there: a Term view now exists where the caller
/// was promised none, so approvals have somewhere to go — and on a client with
/// no terminal surface (mobile, the web app) they do not.
pub(super) const DEGRADED_FROM_HEADLESS_NOTICE: &str = "⚠️ Codex could not start its \
app-server, so this HEADLESS session degraded to the rollout fallback: a \
terminal UI with its transcript tailed into the GUI. A Term view has appeared \
on this pane — approvals happen there, not as structured cards, and clients \
with no terminal (mobile, web) cannot answer them. Workspacer MCP tools and \
role instructions are still attached. Check that `codex app-server` runs in \
this directory.";

/// The `-c mcp_servers.*` config overrides that attach the facade to a codex
/// process: the workspacer MCP facade (tools at the session's tier, token on the
/// URL) and the daemon's per-session AskUserQuestion shim.
///
/// ONE list, shared by the app-server and the fallback TUI. They took different
/// paths before, which is how the fallback silently came up with no tools at
/// all — a divergence that could only be noticed by its absence.
pub(super) fn facade_mcp_overrides(session_id: &str, facade: &Facade) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(mcp_url) = &facade.mcp_url {
        out.push((
            "mcp_servers.workspacer.url".to_string(),
            Value::String(mcp_url.clone()).to_string(),
        ));
        // Longer than the hub takes to answer any of them.
        out.push((
            "mcp_servers.workspacer.tool_timeout_sec".to_string(),
            workspacer_kernel::AGENT_TOOL_SECONDS.to_string(),
        ));
    }
    // AskUserQuestion: the daemon serves a per-session MCP endpoint that parks a
    // structured question for the GUI and blocks until /answer resolves it —
    // Codex's stand-in for Claude's native tool. The generous tool timeout is
    // the point: a question can legitimately wait on the user for hours.
    if let Some(api_base) = crate::daemon::API_BASE.get() {
        out.push((
            "mcp_servers.workspacer_ask.url".to_string(),
            Value::String(format!("{api_base}/mcp/ask/{session_id}")).to_string(),
        ));
        out.push((
            "mcp_servers.workspacer_ask.tool_timeout_sec".to_string(),
            "21600".to_string(),
        ));
    }
    out
}

/// A connected JSON-RPC-over-WebSocket stream to a session's `codex app-server`.
pub(super) type CodexWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Start `codex app-server --listen ws://…` for this session on a free loopback
/// port and connect the ws client. Returns the child, the ws stream, and the ws
/// URL (the TUI attaches to it via `--remote`). An error means the ws path is
/// unavailable for this Codex build — the caller falls back to the rollout hybrid.
#[allow(clippy::too_many_arguments)]
pub(super) async fn start_appserver(
    session_id: &str,
    cwd: &str,
    bin: &str,
    facade: &Facade,
    // Headless only: (model, effort) config overrides. The app-server is the
    // thread's creator there, so what hybrid mode sets on the TUI process goes
    // on the server instead. `None` in hybrid mode — the TUI owns the config.
    overrides: Option<(Option<String>, Option<String>, Option<u64>)>,
    extras: &SpawnExtras,
    // Run the server under an agent shim (when shims are on), recorded so.
    shim: Option<&ServerRecord>,
    evidence: &mut DriverEvidence,
) -> anyhow::Result<(AppServer, CodexWs, String)> {
    let startup_started = std::time::Instant::now();
    // Each managed session gets its own app-server, so threads/approvals are
    // isolated per pane. Its port is ours until we are connected.
    let port = Port::pick().context("reserving a port for codex app-server")?;
    let ws_url = format!("ws://127.0.0.1:{}", port.number);
    let http_base = format!("http://127.0.0.1:{}", port.number);

    let mut cmd = Command::new(bin);
    cmd.arg("app-server").arg("--listen").arg(&ws_url);
    if let Some((model, effort, context_window)) = overrides {
        cmd.args(codex_override_args(
            model.as_deref(),
            effort.as_deref(),
            context_window,
        ));
    }
    // The workspacer MCP facade + the daemon's AskUserQuestion shim.
    for (key, value) in facade_mcp_overrides(session_id, facade) {
        cmd.arg("-c").arg(format!("{key}={value}"));
    }
    // The profile's own argv, LAST, so a preset can override what we set above.
    let access = shim.map_or(CodexAccess::Ask, ServerRecord::access);
    cmd.args(args_within(access, &extras.extra_args));
    // …and its config root. `envs` MERGES onto the inherited environment rather
    // than replacing it, which is what a profile means: read your config from
    // here, keep everything else.
    cmd.envs(&extras.env);
    evidence.reason = DriverExit::SpawnFailed;
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match shim_server(session_id, shim, &ws_url, &mut cmd).await {
        Some(server) => server,
        None => OwnedAppServer::spawn(&mut cmd, evidence)
            .context("spawning codex app-server")?
            .into(),
    };
    evidence.pid = Some(child.pid());
    evidence.cleanup = CleanupOutcome::Pending;
    evidence.record("appserver_started");
    tracing::info!(session = %session_id, provider = "codex", stage = "appserver_spawned",
        elapsed_ms = startup_started.elapsed().as_millis() as u64, "spawn-timing");
    evidence.reason = DriverExit::ReadinessFailed;
    let connect = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), wait_ready(&http_base))
            .await
            .context("codex readiness timeout")??;
        tracing::info!(session = %session_id, provider = "codex", stage = "appserver_ready",
            elapsed_ms = startup_started.elapsed().as_millis() as u64, "spawn-timing");
        evidence.reason = DriverExit::ConnectFailed;
        let (ws, _) =
            tokio::time::timeout(std::time::Duration::from_secs(5), connect_async(&ws_url))
                .await
                .context("codex websocket connect timeout")??;
        tracing::info!(session = %session_id, provider = "codex", stage = "appserver_connected",
            elapsed_ms = startup_started.elapsed().as_millis() as u64, "spawn-timing");
        Ok::<_, anyhow::Error>(ws)
    };
    let result = tokio::select! {
        result = connect => result,
        status = child.exited() => {
            evidence.reason = if status.is_ok() { DriverExit::ChildExited } else { DriverExit::ChildWaitFailed };
            Err(anyhow::anyhow!("codex app-server exited during startup"))
        }
    };
    match result {
        Ok(ws) => Ok((child, ws, ws_url)),
        Err(err) => {
            tracing::info!(session = %session_id, provider = "codex", stage = "appserver_startup",
                elapsed_ms = startup_started.elapsed().as_millis() as u64, outcome = "error", "spawn-timing");
            evidence.cleanup = child.cleanup().await;
            evidence.exit_status = child.exit_status();
            Err(err)
        }
    }
}

/// The `EngineRecord::provider` of a shimmed Codex process.
pub(super) const SHIM_PROVIDER: &str = "codex";
/// `EngineRecord::transport` of the app-server, the hybrid TUI attached to
/// it, and the rollout fallback's TUI.
pub(super) const SHIM_APPSERVER: &str = "appserver";
pub(super) const SHIM_TUI: &str = "tui";
pub(super) const SHIM_FALLBACK: &str = "fallback";

/// What a later engine needs to drive a shimmed Codex session again.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ServerRecord {
    pub(super) cwd: String,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) context_window: Option<u64>,
    pub(super) bin: String,
    /// Full access, as every engine reads it. One without `access` runs a
    /// sandboxed session at `ask`.
    pub(super) yolo: bool,
    /// The level it was started at.
    #[serde(default)]
    pub(super) access: Option<CodexAccess>,
    pub(super) headless: bool,
    pub(super) facade: Facade,
    pub(super) extras: SpawnExtras,
    /// Where the app-server listens; empty for the fallback TUI.
    #[serde(default)]
    pub(super) ws_url: String,
}

impl ServerRecord {
    /// The level it was started at.
    pub(super) fn access(&self) -> CodexAccess {
        self.access
            .unwrap_or_else(|| CodexAccess::requested(None, self.yolo))
    }

    pub(super) fn engine(
        &self,
        session_id: &str,
        transport: &str,
    ) -> crate::agent_shim::EngineRecord {
        crate::agent_shim::EngineRecord {
            session_id: session_id.to_string(),
            provider: SHIM_PROVIDER.into(),
            transport: transport.into(),
            config: if transport == SHIM_TUI {
                // The app-server's record carries the session.
                Value::Null
            } else {
                serde_json::to_value(self).unwrap_or_default()
            },
        }
    }
}

/// The app-server under an agent shim, when shims are on and it starts.
async fn shim_server(
    session_id: &str,
    record: Option<&ServerRecord>,
    ws_url: &str,
    cmd: &mut Command,
) -> Option<AppServer> {
    {
        let mut record = record?.clone();
        record.ws_url = ws_url.to_string();
        cmd.scrub_host_authority();
        let process =
            crate::agent_shim::spawn_shimmed(cmd, &record.engine(session_id, SHIM_APPSERVER))
                .await?;
        match ShimServer::new(process) {
            Ok(server) => Some(AppServer::Shim(server)),
            Err(error) => {
                tracing::warn!(session = %session_id, %error, "codex app-server shim unusable");
                None
            }
        }
    }
}

/// Fallback when the app-server ws path is unavailable: run the plain `codex` TUI
/// in a PTY (the Term view) and tail its rollout transcript for the GUI — the
/// same mechanism used on Windows. Less rich than the RPC path (approvals happen
/// in the Term; text lands in rollout-sized chunks rather than token deltas) but
/// robust and version-independent, so a Codex CLI that changed `app-server` /
/// `--remote` still gives a working pane instead of an empty one.
///
/// It carries the FACADE with it. It used to take no `facade` at all, so a
/// dispatched worker that landed here came up looking healthy while missing its
/// workspacer MCP tools, its role instructions and its `wks-result` contract —
/// and nothing said so, which reads from the manager's side as a worker that
/// inexplicably ignored its result schema. A silent partial-capability session
/// is worse than a failed spawn: the degradation is now both repaired (the MCP
/// servers are registered as config overrides on the TUI, exactly as
/// `start_appserver` does, and the role instructions ride the first prompt) and
/// VISIBLE (a warn log plus a notice pushed into the session's conversation, so
/// `get_conversation` shows it).
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_rollout_fallback(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    cwd: &str,
    model: Option<String>,
    effort: Option<String>,
    context_window: Option<u64>,
    bin: &str,
    access: CodexAccess,
    facade: &Facade,
    extras: &SpawnExtras,
    // Role instructions not yet delivered to the agent. Distinct from
    // `facade.instructions` because the ws path may already have consumed them:
    // `initial_prompts` below are ALREADY instruction-wrapped, so re-prepending
    // would send the contract twice.
    mut pending_instructions: Option<String>,
    // Prompts the user sent on the ws path that were never delivered (buffered
    // while waiting for the TUI's thread). Already echoed into the conversation
    // store and already instruction-wrapped — deliver them to the fallback TUI
    // instead of silently dropping a message the GUI shows as sent.
    initial_prompts: Vec<Prompt>,
    // Whether the session that is degrading was asked for HEADLESS. Only the
    // wording of the ⚠️ notice changes: a headless caller was promised no
    // terminal, and one has just appeared, which is the part they need told.
    from_headless: bool,
    evidence: &mut DriverEvidence,
    // The fallback TUI an earlier engine left under a shim.
    reattached: Option<LeftTui>,
) -> anyhow::Result<()> {
    // The messages that were not typed yet, and their ids as far as known.
    let mut waiting: VecDeque<(Option<String>, String)> = initial_prompts
        .into_iter()
        .map(|prompt| (Some(prompt.uuid), prompt.text))
        .collect();
    let record = ServerRecord {
        cwd: cwd.to_string(),
        model: model.clone(),
        effort: effort.clone(),
        context_window,
        bin: bin.to_string(),
        yolo: access == CodexAccess::Full,
        access: Some(access),
        headless: from_headless,
        facade: facade.clone(),
        extras: extras.clone(),
        ws_url: String::new(),
    };
    let is_reattach = reattached.is_some();
    // Plain codex TUI (no `--remote`): it owns its own session and writes a rollout.
    let argv = fallback_tui_argv(
        bin,
        model.as_deref(),
        effort.as_deref(),
        context_window,
        access,
        session_id,
        facade,
        &extras.extra_args,
    );
    // The degraded path is where a dropped profile would hide longest — the
    // pane works, so nothing looks wrong — so it carries CODEX_HOME too.
    #[cfg(test)]
    evidence.before_registration();
    let registration = store.with_generation(session_id, evidence.generation, || {
        store.set_transport(session_id, crate::session::state::Transport::Pty);
        store.set_observed_permission_mode(session_id, access.as_str());
        evidence.reason = DriverExit::FallbackSpawnFailed;
        let mut replayed = None;
        let way = store.unsent().of(session_id);
        let tui = match reattached {
            Some(LeftTui {
                tui,
                output,
                replayed: waiter,
                ..
            }) => {
                replayed = Some(waiter);
                if let Some((cols, rows)) = tui.shim_size() {
                    store.note_term_size(session_id, cols, rows);
                }
                crate::providers::wire_attach_pty(
                    store,
                    session_id,
                    tui.clone(),
                    Some(evidence.generation),
                    output,
                )
                .context("rewiring the fallback codex TUI")?;
                // What an earlier engine still had to type goes before what
                // comes now.
                let left = way.goes_on(tui.stint(), tui.stint_before()).into_iter();
                let left = left.filter(|m| m.step == crate::session::unsent::Step::Waiting);
                waiting.extend(left.map(|message| (Some(message.id), message.text)));
                tui
            }
            None => crate::providers::spawn_attach_pty_with(
                store,
                session_id,
                &argv,
                cwd,
                &extras.env,
                Some(evidence.generation),
                Some(&record.engine(session_id, SHIM_FALLBACK)),
            )
            .context("spawning fallback codex TUI")?,
        };
        if !is_reattach {
            way.runs_as(tui.stint());
        }
        // Make the degradation visible. It is not a failure — the pane works — but
        // it is a different, thinner session than the one that was asked for, and
        // whoever dispatched it has to be able to see that.
        tracing::warn!(
            session = %session_id,
            facade = facade.mcp_url.is_some(),
            instructions = pending_instructions.is_some(),
            from_headless,
            "codex degraded to the rollout fallback (Term + transcript-tailed GUI): \
             structural approvals and token-level streaming are unavailable"
        );
        if !is_reattach {
            conv.push(
                session_id,
                vec![ConversationItem::AssistantText {
                    text: if from_headless {
                        DEGRADED_FROM_HEADLESS_NOTICE.to_string()
                    } else {
                        DEGRADED_NOTICE.to_string()
                    },
                    message_id: None,
                    timestamp: crate::providers::updates::now_rfc3339(),
                    error: None,
                }],
            );
        }
        // Drive the GUI conversation from the rollout transcript.
        crate::providers::codex_rollout::spawn_tailer(
            store.clone(),
            conv.clone(),
            session_id.to_string(),
            crate::providers::codex_rollout::Terminal::new(&tui, cwd, &argv),
            evidence.generation,
            !is_reattach,
            replayed,
        );

        // GUI-composer prompts arrive here; write them into the TUI's PTY (there's no
        // RPC channel in this mode — approvals and everything else happen in the Term).
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        store.register_managed_input(session_id, tx);
        Ok::<_, anyhow::Error>((tui, rx, store.subscribe_bytes(session_id)))
    });
    let Some(registration) = registration else {
        return Ok(());
    };
    let (tui, mut rx, output) = registration?;
    let way = store.unsent().of(session_id);
    let prompts = || (store.get(session_id)).map_or(0, |state| state.user_prompts);
    let screen = if is_reattach {
        let mut screen = Screen::of_left(store, session_id).await;
        // The end of its output need not draw its prompt: another size does.
        let (cols, rows) = store.term_size(session_id);
        if let Some(screen) = &mut screen {
            screen.resized();
        }
        let _ = pty::resize(&tui, cols, rows.saturating_sub(1).max(1)).await;
        for _ in 0..4 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if let Some(screen) = &mut screen {
                read_screen(screen, store, session_id, &tui).await;
            }
        }
        let _ = pty::resize(&tui, cols, rows).await;
        screen
    } else {
        output.map(|output| Screen::of_new(store, session_id, output))
    };
    let Some(mut screen) = screen else {
        // The session's end, or another life of it, took the terminal away.
        return Ok(());
    };
    let mut tui_check = tokio::time::interval(std::time::Duration::from_secs(2));
    let mut typing = tokio::time::interval(std::time::Duration::from_millis(100));
    // Since when a message waits, and whether the chat says what for: an
    // answer, or only the prompt.
    let mut since = tokio::time::Instant::now();
    let (mut told_question, mut told_slow) = (false, false);
    // The command that was typed last, when, and whether the chat says that
    // Codex refused it. Nothing is typed behind one that is still there.
    let mut command: Option<(String, tokio::time::Instant, bool)> = None;

    loop {
        tokio::select! {
            _ = typing.tick() => {
                read_screen(&mut screen, store, session_id, &tui).await;
                if !store.owns_generation(session_id, evidence.generation) { break; }
                let was_declined = screen.was_declined();
                if let Some((text, at, is_told)) = &mut command {
                    match screen.gave_back(text) {
                        // It may not have come to the Enter.
                        _ if at.elapsed() < TAKES_A_COMMAND => {}
                        Some(why) if !std::mem::replace(is_told, true) => {
                            clear_prompt(&tui, text).await;
                            let name = text.split_whitespace().next().unwrap_or_default();
                            let notice = format!(
                                "Codex did not get this message. “{name}” is a command {why}: {text}"
                            );
                            crate::providers::say(conv, session_id, notice);
                        }
                        None if at.elapsed() >= ANSWERS_A_COMMAND => command = None,
                        _ => {}
                    }
                }
                if waiting.is_empty() || command.is_none() && screen.takes_messages() {
                    since = tokio::time::Instant::now();
                    (told_question, told_slow) = (false, false);
                    if let Some((id, text)) = waiting.pop_front() {
                        // On the record first: none is typed twice.
                        if let Some(id) = id.or_else(|| way.waiting(&text)) {
                            way.type_in(&id, &text, prompts());
                        }
                        // The role instructions go with the first one: same
                        // contract as the ws path, which is what carries the
                        // `wks-result` schema.
                        let sent = with_instructions(&mut pending_instructions, text);
                        write_prompt(&tui, &sent).await;
                        command = sent
                            .starts_with('/')
                            .then(|| (sent, tokio::time::Instant::now(), false));
                    }
                } else if was_declined {
                    for (id, text) in waiting.drain(..) {
                        if let Some(id) = id.or_else(|| way.waiting(&text)) {
                            way.never_goes(&id);
                        }
                    }
                } else if let Some(answer) = screen.question() {
                    if !std::mem::replace(&mut told_question, true) {
                        let notice = crate::providers::asks_something("Codex", answer);
                        crate::providers::say(conv, session_id, notice);
                    }
                } else if since.elapsed() >= crate::providers::SLOW_START
                    && !told_question
                    && !std::mem::replace(&mut told_slow, true)
                {
                    let notice = crate::providers::shows_no_prompt("Codex");
                    crate::providers::say(conv, session_id, notice);
                }
            }
            msg = rx.recv() => match msg {
                // The chat gets the message as the TUI took it, from the rollout.
                Some(text) => waiting.push_back((None, text)),
                None => { evidence.reason = DriverExit::InputClosed; break; },
            },
            _ = tui_check.tick() => {
                if !store.owns_generation(session_id, evidence.generation) { break; }
                if pty::has_exited(&tui) {
                    tracing::info!(session = %session_id, "codex fallback TUI exited; tearing down");
                    evidence.reason = DriverExit::TuiExited;
                    break;
                }
            }
        }
    }
    let _ = pty::signal_child(&tui, Signal::Sigkill);
    Ok(())
}

/// Bring `screen` up to what the TUI has written, and answer what it asks its
/// terminal, which may be nobody else here.
async fn read_screen(
    screen: &mut Screen,
    store: &SessionStore,
    session_id: &str,
    tui: &std::sync::Arc<pty::PtyHandle>,
) {
    screen.read(store, session_id).await;
    let answer = screen.says_where(store, session_id);
    if !answer.is_empty() {
        let _ = pty::write_bytes(tui, &answer).await;
    }
}

/// How long a command may still be in the prompt before Codex looks at it.
const TAKES_A_COMMAND: std::time::Duration = std::time::Duration::from_millis(300);

/// How long the next message waits for Codex to refuse a command.
const ANSWERS_A_COMMAND: std::time::Duration = std::time::Duration::from_secs(1);

/// A fallback TUI an earlier engine left under a shim, the end of its output,
/// and who waits for its rollout to be read.
pub(super) struct LeftTui {
    pub(super) tui: std::sync::Arc<pty::PtyHandle>,
    pub(super) output: Vec<u8>,
    pub(super) replayed: oneshot::Sender<()>,
}

/// Argv for the fallback TUI. Same config overrides the app-server path applies
/// — model, reasoning effort, the bypass flag, and (the bit that used to go
/// missing) the facade's MCP servers.
#[allow(clippy::too_many_arguments)]
pub(super) fn fallback_tui_argv(
    bin: &str,
    model: Option<&str>,
    effort: Option<&str>,
    context_window: Option<u64>,
    access: CodexAccess,
    session_id: &str,
    facade: &Facade,
    extra_args: &[String],
) -> Vec<String> {
    let mut argv = vec![bin.to_string()];
    argv.extend(codex_override_args(model, effort, context_window));
    argv.extend(access_args(access));
    // Since 0.180 a TUI hands its threads to one daemon of all TUIs, which then
    // has all their rollouts open. Older ones do not mind a feature they lack.
    argv.extend(["-c", "features.daemon_auto_start=false"].map(str::to_owned));
    // The workspacer MCP facade (and the daemon's AskUserQuestion shim) are
    // plain `-c mcp_servers.*` config overrides — the TUI takes them exactly
    // like the app-server does, so a fallback session keeps its tools.
    for (key, value) in facade_mcp_overrides(session_id, facade) {
        argv.push("-c".to_string());
        argv.push(format!("{key}={value}"));
    }
    // The profile's own argv last, so `codex -p <preset>` wins over the
    // defaults above rather than being shadowed by them.
    argv.extend(args_within(access, extra_args));
    argv
}

pub(super) fn codex_override_args(
    model: Option<&str>,
    effort: Option<&str>,
    context_window: Option<u64>,
) -> Vec<String> {
    let mut argv = Vec::new();
    if let Some(model) = model {
        argv.extend([
            "-c".to_string(),
            format!("model={}", Value::String(model.into())),
        ]);
    }
    if let Some(effort) = effort {
        argv.extend([
            "-c".to_string(),
            format!("model_reasoning_effort={}", Value::String(effort.into())),
        ]);
    }
    if let Some(window) = context_window {
        argv.extend(["-c".to_string(), format!("model_context_window={window}")]);
    }
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Rollout fallback keeps the facade, and says so ─────────────────────
    //
    // The bug these pin: `run_rollout_fallback` took no `facade` at all, so a
    // session that degraded here came up *working* but with no workspacer MCP
    // tools, no role instructions and no `wks-result` contract — silently. From
    // the dispatching manager's side that reads as a worker that ignored its
    // result schema.

    /// Its rollout is known by the process that has it open.
    #[test]
    fn the_fallback_tui_keeps_its_threads_to_itself() {
        let facade = Facade::default();
        let access = CodexAccess::Full;
        let argv = fallback_tui_argv("codex", None, None, None, access, "s1", &facade, &[]);
        let off = ["-c", "features.daemon_auto_start=false"];
        assert!(argv.windows(2).any(|args| args == off), "{argv:?}");
    }

    #[test]
    fn the_fallback_tui_registers_the_facade_mcp_server() {
        let facade = Facade {
            mcp_url: Some("http://127.0.0.1:9/mcp?t=tok".into()),
            instructions: None,
        };
        let argv = fallback_tui_argv(
            "codex",
            Some("gpt-5.5"),
            None,
            Some(1_000_000),
            CodexAccess::Full,
            "s1",
            &facade,
            &[],
        );
        assert!(
            argv.iter()
                .any(|a| a == "mcp_servers.workspacer.url=\"http://127.0.0.1:9/mcp?t=tok\""),
            "facade MCP server missing from the fallback TUI argv: {argv:?}"
        );
        assert!(
            argv.contains(&format!(
                "mcp_servers.workspacer.tool_timeout_sec={}",
                workspacer_kernel::AGENT_TOOL_SECONDS
            )),
            "Codex would give up on a tool before the hub answers: {argv:?}"
        );
        // …and the rest of what the app-server path applies.
        assert!(argv.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert!(argv.iter().any(|a| a == "model=\"gpt-5.5\""));
        assert!(argv.iter().any(|a| a == "model_context_window=1000000"));
    }

    #[test]
    fn every_codex_process_shape_uses_the_same_context_config_override() {
        // start_appserver, fallback_tui_argv and spawn_codex_tui all extend
        // this exact argv builder. Mutating/removing the config key breaks this
        // assertion and therefore guards every actual Codex consumer.
        assert_eq!(
            codex_override_args(Some("gpt-5.5"), Some("high"), Some(1_000_000)),
            vec![
                "-c",
                "model=\"gpt-5.5\"",
                "-c",
                "model_reasoning_effort=\"high\"",
                "-c",
                "model_context_window=1000000",
            ]
        );
    }

    #[test]
    fn a_facade_less_session_registers_no_workspacer_server() {
        let argv = fallback_tui_argv(
            "codex",
            None,
            None,
            None,
            CodexAccess::Ask,
            "s1",
            &Facade::default(),
            &[],
        );
        assert!(!argv
            .iter()
            .any(|a| a.starts_with("mcp_servers.workspacer.url")));
        assert_eq!(argv[0], "codex");
    }
}
