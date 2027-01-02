//! The session driver loop (`run_session`) and the prompt plumbing it uses:
//! role instructions, skill roots and fallback PTY prompt writes.

use std::collections::VecDeque;
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use workspacer_kernel::CodexAccess;

use super::hearing::Hearing;
use super::rejoin::{cannot_go_on, Rejoin};
use super::settling::Settling;
use super::*;
use crate::protocol::Signal;
use crate::providers::SpawnExtras;
use crate::providers::{apply_updates, note_user_send, AgentUpdate, Facade, UsageAcc};
use crate::session::codex_access::{CodexAccessHandle, LiveCodexAccess};
use crate::session::conversation::{codex_turns, turn_end, Settled, Step};
use crate::session::state::SessionMode;
use crate::session::store::ManagedSessionControl;
use crate::session::unsent::{self, Step as Came};
use crate::session::{
    ConversationStore, Delivery, ManagedAnswer, ManagedPrompt, MessageSender, SessionStore,
};
use crate::wrapper::pty;

/// What the conversation says when images had to go to codex as paths.
pub(super) const MARKER_NOTICE: &str = "Images were sent to Codex as file paths (its thread was not ready), so it reads them from disk.";

/// JSON-RPC id for the one `skills/extraRoots/set` request. A string, so it can
/// never collide with the numeric ids the bootstrap and user turns count up.
pub(super) const SKILL_ROOTS_RPC_ID: &str = "workspacer-skill-roots";

/// The request handing this session's skill directories to its app-server, or
/// None when the launcher sent none (an older desktop, or a provider default).
pub(super) fn skill_roots_request(roots: &[String]) -> Option<Value> {
    (!roots.is_empty()).then(|| {
        json!({
            "jsonrpc": "2.0", "id": SKILL_ROOTS_RPC_ID, "method": "skills/extraRoots/set",
            "params": { "extraRoots": roots }
        })
    })
}

/// Prepend the role instructions (once) to what the agent actually receives.
/// The user's own message is echoed verbatim into the conversation separately;
/// this is only the wire text. Taking the Option is what makes it once-only —
/// the brief rides the first prompt of the session and nothing after it.
pub(super) fn with_instructions(pending: &mut Option<String>, text: String) -> String {
    match pending.take() {
        Some(instr) => format!("{instr}\n\n{text}"),
        None => text,
    }
}

/// Write one prompt into a fallback TUI's PTY as a bracketed paste + Enter
/// (same as the Claude PTY path), so the TUI submits it instead of folding the
/// CR into the paste.
pub(super) async fn write_prompt(tui: &Arc<pty::PtyHandle>, text: &str) {
    let body = text.trim_end_matches(['\r', '\n']);
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(body.as_bytes());
    if begins_a_name(body) {
        bytes.push(b' ');
    }
    bytes.extend_from_slice(b"\x1b[201~\r");
    let _ = pty::write_bytes(tui, &bytes).await;
}

/// Whether `text` ends in the beginning of a file's or a skill's name: Codex
/// lists the ones it could be, and an Enter picks one of them.
pub(super) fn begins_a_name(text: &str) -> bool {
    let last = text.rsplit(char::is_whitespace).next();
    last.is_some_and(|word| word.starts_with(['@', '$']))
}

/// Take out of a fallback TUI's prompt what is in it, `text` and nothing else,
/// wherever the cursor is: each key clears what is behind or before it in its
/// line, or the break there.
pub(super) async fn clear_prompt(tui: &Arc<pty::PtyHandle>, text: &str) {
    let keys = 2 * text.lines().count().max(1);
    let keys = [vec![b'\x0b'; keys], vec![b'\x15'; keys]].concat();
    let _ = pty::write_bytes(tui, &keys).await;
}

/// A Codex app-server an earlier engine left under a shim, reconnected.
pub(super) struct Reattached {
    pub(super) server: AppServer,
    pub(super) ws: CodexWs,
    pub(super) ws_url: String,
    /// The hybrid's TUI and the end of its earlier output; `None` when it is
    /// gone (or the session is headless).
    pub(super) tui: Option<(Arc<pty::PtyHandle>, Vec<u8>)>,
    /// Whether the role instructions already rode a prompt.
    pub(super) instructions_sent: bool,
    /// The access level it was started at, which a hybrid's TUI still has.
    pub(super) started_at: CodexAccess,
    /// It was in a turn when the last engine went.
    pub(super) was_working: bool,
    /// Dropped once the row and the chat say what it did meanwhile; none where
    /// that is nothing.
    pub(super) replayed: Option<oneshot::Sender<()>>,
}

/// How long a Codex that was picked up may take to answer before the chat is
/// brought up to its rollout without it. Shorter than the engine's start waits.
const ANSWERS_SLOWLY: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether the chat has something behind the last turn that is over in the rollout.
async fn is_unsettled(conv: &ConversationStore, session_id: &str) -> bool {
    let (conv, session) = (conv.clone(), session_id.to_owned());
    let unsettled = tokio::task::spawn_blocking(move || conv.is_unsettled(&session));
    unsettled.await.unwrap_or(true)
}

/// How long after that Codex's own account of a message may still come.
const TELLS_WITHIN: std::time::Duration = std::time::Duration::from_secs(3);

/// Bring the chat in order with its thread's rollout. What a frame still to be
/// read says too is then known by its id.
async fn settle(
    conv: &ConversationStore,
    session_id: &str,
    thread: Option<&str>,
    settling: &mut Settling,
) -> Option<Settled> {
    let thread = thread?.to_owned();
    let (conv, session) = (conv.clone(), session_id.to_owned());
    let reader = settling.reader();
    let read = tokio::task::spawn_blocking(move || {
        // None before the thread's first turn.
        let Some(path) = crate::providers::codex_rollout::rollout_for_thread(&thread) else {
            return Ok(None);
        };
        conv.catch_up(&session, &path, &reader)
    });
    let settled = read
        .await
        .unwrap_or_else(|err| Err(std::io::Error::other(err)));
    let settled = match settled {
        Ok(settled) => settled?,
        Err(err) => {
            tracing::warn!(?err, session = %session_id, "a Codex chat could not be brought up to its rollout");
            return None;
        }
    };
    settling.settled(&settled);
    Some(settled)
}

/// How long after its connection a Codex that is gone is seen to be.
const EXITS_WITHIN: std::time::Duration = std::time::Duration::from_millis(500);

const DROPPED: &str = "Codex closed its connection to Workspacer, so this session stopped.";

/// How long a Codex that dropped the connection may take to end its turn.
const ENDS_ALONE: std::time::Duration = std::time::Duration::from_secs(600);

/// Codex goes on with its `turn` though it dropped the connection, and writes
/// an answer down only as it is over. Waits until it did, unless the user ends
/// or interrupts it: it is stopped then. Messages that come meanwhile are held.
#[allow(clippy::too_many_arguments)]
async fn until_it_is_over(
    conv: &ConversationStore,
    session_id: &str,
    (thread, turn): (Option<&str>, &str),
    settling: &mut Settling,
    child: &mut AppServer,
    rx: &mut mpsc::UnboundedReceiver<ManagedPrompt>,
    irx: &mut mpsc::UnboundedReceiver<()>,
    held: &mut VecDeque<ManagedPrompt>,
) {
    let give_up = tokio::time::sleep(ENDS_ALONE);
    tokio::pin!(give_up);
    let mut look = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = look.tick() => {
                let settled = settle(conv, session_id, thread, settling).await;
                if settled.is_some_and(|settled| settled.is_up_to(&turn_end(turn))) {
                    return;
                }
            }
            prompt = rx.recv() => match prompt {
                Some(prompt) => held.push_back(prompt),
                None => break,
            },
            _ = irx.recv() => break,
            _ = child.exited() => break,
            () = &mut give_up => break,
        }
    }
    crate::providers::unless_leaving().await;
    settle(conv, session_id, thread, settling).await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_session(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    cwd: &str,
    model: Option<String>,
    effort: Option<String>,
    context_window: Option<u64>,
    bin: &str,
    access: CodexAccess,
    headless: bool,
    // A prior life's app-server thread to `thread/resume` instead of starting
    // fresh — headless only (the TUI can't rejoin an arbitrary thread).
    resume_thread: Option<String>,
    // Fork the source thread into a new one (`thread/fork`) instead of
    // starting fresh — headless only, like resume.
    fork: Option<CodexFork>,
    facade: &Facade,
    extras: &SpawnExtras,
    evidence: &mut DriverEvidence,
    // An app-server (and the hybrid's TUI) an earlier engine left running
    // under shims, already reconnected.
    reattached: Option<Reattached>,
) -> anyhow::Result<()> {
    let record = ServerRecord {
        cwd: cwd.to_string(),
        model: model.clone(),
        effort: effort.clone(),
        context_window,
        bin: bin.to_string(),
        yolo: access == CodexAccess::Full,
        access: Some(access),
        headless,
        facade: facade.clone(),
        extras: extras.clone(),
        ws_url: String::new(),
    };
    // Start the app-server + ws client. If that fails, the ws path is unavailable
    // for this Codex build (e.g. a version that dropped/renamed `app-server
    // --listen`, or won't bind/handshake) — degrade to the rollout hybrid rather
    // than leave the pane dead. The RPC path is preferred; this is the safety net.
    //
    // HEADLESS TAKES THE SAME NET, and that changed with the headless default.
    // It used to be a hard error here on the grounds that headless promises no
    // PTY — defensible while headless was a deliberate opt-in, and untenable now
    // that it is what a plain `codex` spawn resolves to (config `codex.transport`
    // ships 'stream'): the failure mode would be a dead pane for every user
    // whose codex build cannot serve `app-server --listen`, on the default path.
    // It is also what makes it safe to send Windows down this path at all — the
    // ws app-server was chosen because plain-TCP ws works there (see the module
    // header), but that has never been verified on a real Windows box, so the
    // unverified leg must degrade rather than fail.
    //
    // The degradation is LOUD and it MOVES THE SESSION: the transport stamp goes
    // back to Pty (the pane's Term view is gated on that stamp — the desktop
    // reads `session.transport` as the authority, so this is what makes the
    // terminal actually appear), a ⚠️ notice lands in the conversation, and the
    // warn log names the error. Nothing about it is silent, and nothing about it
    // leaves the caller holding a session it cannot talk to.
    //
    // For headless the app-server is the thread's creator, so the model/effort
    // overrides that hybrid mode sets on the TUI go on the server instead.
    let overrides = headless.then(|| (model.clone(), effort.clone(), context_window));
    let mut reattached_tui = None;
    let mut instructions_sent = false;
    let mut terminal_access = access;
    let live_access = LiveCodexAccess::new(access);
    if crate::providers::codex_rollout::access_for(session_id).is_some() {
        // A thread once at another level: `ask` is stated too from here on.
        live_access.state_it();
        if let Some(thread) = resume_thread.as_deref().filter(|_| reattached.is_some()) {
            // Still loaded in its app-server, at what its last turn ran at.
            live_access.thread_had(crate::providers::codex_rollout::last_turn_access(thread));
        }
    }
    // Not the thread's first client.
    let joins_running = reattached.is_some() || !headless;
    // The chat may lack what the agent said without an engine. That goes
    // first, so messages that come before it is there are `held_back`.
    let picked_up = reattached.is_some();
    let mut is_behind = picked_up;
    let (mut replayed, mut was_working) = (None, false);
    let mut held_back: VecDeque<ManagedPrompt> = VecDeque::new();
    let started = match reattached {
        Some(reattached) => {
            evidence.pid = Some(reattached.server.pid());
            evidence.cleanup = CleanupOutcome::Pending;
            // The engine may have ended before it started one.
            reattached_tui = match reattached.tui {
                None if resume_thread.is_none() => None,
                tui => Some(tui),
            };
            instructions_sent = reattached.instructions_sent;
            terminal_access = reattached.started_at;
            was_working = reattached.was_working;
            replayed = reattached.replayed;
            if terminal_access != access {
                live_access.state_it();
            }
            Ok((reattached.server, reattached.ws, reattached.ws_url))
        }
        None => {
            start_appserver(
                session_id,
                cwd,
                bin,
                facade,
                overrides,
                extras,
                Some(&record),
                evidence,
            )
            .await
        }
    };
    let (mut child, ws_stream, ws_url) = match started {
        Ok(t) => t,
        Err(err) => {
            evidence.record("appserver_start_failed");
            tracing::warn!(session = %session_id, headless, reason = ?evidence.reason,
                "codex app-server ws path unavailable — falling back to the rollout hybrid (Term + transcript-tailed GUI)");
            if evidence.cleanup.failed() {
                return Err(err);
            }
            return run_rollout_fallback(
                store,
                conv,
                session_id,
                cwd,
                model,
                effort,
                context_window,
                bin,
                access,
                facade,
                extras,
                // Nothing has been sent yet, so the whole role brief is still owed.
                facade.instructions.clone(),
                Vec::new(),
                headless,
                evidence,
                None,
            )
            .await;
        }
    };
    // What an earlier engine still had to send goes before what comes now. What
    // it had sent, Codex may have or not.
    let way = store.unsent().of(session_id);
    let mut doubted = Vec::new();
    if picked_up {
        for message in way.goes_on(child.stint(), child.stint_before()) {
            if message.step != Came::Waiting {
                doubted.push(message);
                continue;
            }
            held_back.push_back(ManagedPrompt {
                text: message.text,
                delivery: Delivery::Steer,
                sender: MessageSender::Human,
                uuid: Some(message.id),
                images: Vec::new(),
            });
        }
    } else {
        way.runs_as(child.stint());
    }
    // An app-server says nothing twice: what the chat has of its thread is
    // told by the ids, never by counting.
    let shown = conv;
    let conv = &conv.from_source(session_id, &child.life());
    conv.caught_up();
    let (ws_write, ws_read) = ws_stream.split();
    let mut hearing = Hearing::of(ws_read);

    // Serialize all outgoing JSON-RPC through one task that owns the ws sink, so
    // the several send sites (handshake, turns, approval replies) never contend
    // for the writer. Dropping `out_tx` (on return) closes the sink.
    let (out_tx, out_rx) = mpsc::unbounded_channel::<Value>();
    // JoinSet aborts its task on Drop too (driver cancellation/panic).
    let mut writer = tokio::task::JoinSet::new();
    writer.spawn(write_rpc(ws_write, out_rx, way.clone()));

    // The app server requires an `initialize` handshake before any other request.
    // Codex extras (background terminals, plan mode, review, goals, thread
    // name, Windows sandbox) — see `extras`. The experimental opt-in is
    // the only thing that adds `capabilities` to `initialize`.
    let collaboration = super::extras::collaboration_seed(model.as_deref(), effort.as_deref());
    let mut aux = super::extras::Extras::new(
        session_id,
        cwd,
        extras.codex_experimental,
        collaboration.clone(),
    );
    let mut initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "workspacer", "version": "0.1" } }
    });
    if let Some(capabilities) = aux.initialize_capabilities() {
        initialize["params"]["capabilities"] = capabilities;
    }
    let _ = out_tx.send(initialize);
    aux.startup(&out_tx);
    // This session's Workspacer skills, before any thread exists. The setting is
    // server-wide, and this app-server serves only this session — so a hybrid
    // TUI attaching over `--remote` sees the same skills.
    if let Some(request) = skill_roots_request(&extras.skill_roots) {
        let _ = out_tx.send(request);
    }

    // The extras' own channels: the HTTP API's review/goal/name/sandbox
    // controls, and `sessions.taskStop` for background terminals.
    let (ctl_tx, mut ctl_rx) =
        mpsc::unbounded_channel::<crate::session::codex_controls::CodexControl>();
    let (stop_tx, mut stop_rx) =
        mpsc::unbounded_channel::<crate::session::store::ManagedTaskStop>();
    let mut ctl_open = true;
    let mut stop_open = true;

    #[cfg(test)]
    evidence.before_registration();
    let registration = store.with_generation(session_id, evidence.generation, || {
        store.register_codex_control(
            session_id,
            crate::session::codex_controls::CodexControlHandle {
                tx: ctl_tx,
                collaboration: collaboration.clone(),
            },
        );
        store.register_managed_task_control(
            session_id,
            crate::session::store::ManagedTaskControl {
                provider_pid: None,
                stop: stop_tx,
            },
        );
        // ONE prompt channel carrying each send's delivery (`steer`/`now`),
        // so messages reach the driver in the order they were sent.
        let (tx, rx) = mpsc::unbounded_channel::<ManagedPrompt>();
        store.register_managed_prompt(session_id, tx);
        let (dtx, drx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
        store.register_managed_decision(session_id, dtx);
        // Live model/effort switch (POST /sessions/:id/model): applied to the
        // running thread via `thread/settings/update`, so subsequent turns — from
        // the GUI or the TUI — use the new model. No restart, thread untouched.
        let (mtx, mrx) = mpsc::unbounded_channel::<crate::session::ModelSwitch>();
        store.register_managed_model_switch(session_id, mtx);
        // Structural interrupt (POST /sessions/:id/signal SIGINT): `turn/interrupt`
        // stops the running turn while keeping the thread alive — same semantics as
        // the Claude stream driver's `interrupt` control request, and it works for
        // clients with no PTY to Ctrl-C into (mobile remote, the inbox, wks-tui).
        let (itx, irx) = mpsc::unbounded_channel::<()>();
        store.register_managed_interrupt(session_id, itx);
        // Structural answers to the questions this driver parks
        // (`item/tool/requestUserInput`), the same channel Claude's stream
        // driver answers AskUserQuestion through.
        let (atx, arx) = mpsc::unbounded_channel::<ManagedAnswer>();
        store.register_managed_answer(session_id, atx);
        // Conversation-history controls: `thread/compact/start`,
        // `thread/revert` and fork points (see `HistoryControls`).
        let (sctx, scrx) = mpsc::unbounded_channel::<ManagedSessionControl>();
        store.register_managed_session_control(session_id, sctx);
        // Live status: MCP server list/reload (see `codex_status`).
        let (sttx, strx) =
            mpsc::unbounded_channel::<crate::session::provider_status::StatusControl>();
        store.register_managed_status_control(session_id, sttx);
        // Access, live-switchable via `/permission-mode`. Headless states it
        // to codex on every `turn/start`, so any level is reachable. A hybrid's
        // thread belongs to its TUI, whose argv set it: there the adapter only
        // mediates the approval requests that TUI still raises.
        store.register_codex_access(
            session_id,
            CodexAccessHandle {
                live: live_access.clone(),
                terminal: (!headless).then_some(terminal_access),
            },
        );
        store.set_observed_permission_mode(session_id, access.as_str());
        // It shares the live level with the store, so a `/permission-mode`
        // switch moves the REAL sandbox with the adapter's auto-accept instead
        // of only half of it.
        let policy = TurnPolicy::new(headless, live_access.clone())
            .with_collaboration(collaboration.clone());

        // Hybrid: the native TUI OWNS the thread — bare `codex --remote` creates and
        // runs it (a real, "running", resumable rollout) — then we rejoin it over
        // RPC (below) to drive the GUI, exactly the validated owner/rejoiner split.
        // The reverse (RPC `thread/start` here + TUI `resume`) fails because a
        // just-started thread has no rollout yet: "no rollout found for thread id …".
        // Model / YOLO are set on the thread's creator (the TUI) as config
        // overrides. Kept so we can kill it when the session ends.
        // Headless (stream transport): no TUI at all — this client creates the
        // thread itself via `thread/start` below, the GUI is the only surface.
        let tui_pty = if headless {
            None
        } else if let Some(tui) = reattached_tui {
            tui.and_then(|(handle, replay)| {
                crate::providers::wire_attach_pty(
                    store,
                    session_id,
                    handle.clone(),
                    Some(evidence.generation),
                    replay,
                )
                .map_err(|error| tracing::warn!(session = %session_id, %error, "codex TUI could not be rewired"))
                .ok()
                .map(|()| handle)
            })
        } else {
            spawn_codex_tui(
                store,
                session_id,
                evidence.generation,
                cwd,
                bin,
                &ws_url,
                model.as_deref(),
                effort.as_deref(),
                context_window,
                access,
                extras,
                child.is_shim(),
            )
        };

        (rx, drx, mrx, irx, arx, scrx, strx, policy, tui_pty)
    });
    let Some((
        mut rx,
        mut drx,
        mut mrx,
        mut irx,
        mut arx,
        mut scrx,
        mut status_rx,
        policy,
        tui_pty,
    )) = registration
    else {
        evidence.reason = DriverExit::Superseded;
        evidence.cleanup = child.cleanup().await;
        evidence.exit_status = child.exit_status();
        evidence.record("appserver_terminal");
        anyhow::ensure!(
            !evidence.cleanup.failed(),
            "superseded codex cleanup incomplete"
        );
        return Ok(());
    };
    aux.watch_access(policy.access.clone(), headless);

    let mut thread_id: Option<String> = resume_thread;
    // Whether our `thread/resume` has actually taken (we're receiving the thread's
    // live stream). The first resume can land before the TUI's thread is "running"
    // and fail, so we keep retrying until this flips true.
    let mut subscribed = false;
    let protocol_started = std::time::Instant::now();
    let mut readiness_logged = false;
    let mut pending_prompts: Vec<Prompt> = Vec::new();
    // id 1 = initialize, 2 = thread/resume, 100 = thread/loaded/list poll,
    // 101 = thread/start (headless); the user's turns take ids from 3 up.
    let mut req_id: u64 = 2;
    let mut rejoin: Option<Rejoin> = None;
    // Headless bootstrap: no TUI to discover — this client starts the thread.
    // Sent right behind `initialize` (the out task serializes them in order);
    // `handle_message` picks the thread id off the id-101 response (or the
    // `thread/started` notification) and flushes any early prompts.
    // Resume: rejoin the prior life's persisted thread instead — the id-2
    // response handler flips `subscribed`, exactly like a hybrid rejoin.
    if headless {
        // A headless session states its access to the app-server itself —
        // `sandbox` + `approvalPolicy` — instead of relying on the adapter
        // auto-accepting approval requests, which leaves codex's own sandbox
        // fully in force. RESUME MATTERS AS MUCH AS START: a resumed
        // thread never runs `thread/start`, so without the same params here a
        // resumed worker silently reverts to codex's own. Sessions at `ask`
        // send neither param and keep codex's resolved defaults.
        match (&thread_id, &fork) {
            (Some(tid), _) => {
                rejoin = Some(Rejoin::asked(std::time::Instant::now()));
                let _ = out_tx.send(thread_resume_request(
                    tid,
                    headless,
                    access,
                    policy.access.stated(),
                ));
            }
            // Same id-101 bootstrap as `thread/start`: the fork's response
            // names the NEW thread exactly as a start's does.
            (None, Some(fork)) => {
                let _ = out_tx.send(thread_fork_request(
                    fork,
                    cwd,
                    headless,
                    access,
                    policy.access.stated(),
                ));
            }
            (None, None) => {
                let _ = out_tx.send(thread_start_request(cwd, headless, access));
            }
        }
    }
    let mut cur_mode = if was_working {
        SessionMode::Responding
    } else {
        SessionMode::Input
    };
    let mut acc = UsageAcc::new();
    // OpenAI's wire never carries dollars; the token totals are cumulative,
    // so the status line prices them via the pricing table.
    acc.estimate_costs();
    // Codex's usage events never carry the model id — name it from the spawn
    // setting so the status line isn't blank (and the window-table fallback has
    // something to key on if the event omits `modelContextWindow`).
    acc.seed_model(model.as_deref());
    // The totals of a thread that goes on cover its earlier models too.
    let earlier = thread_id
        .clone()
        .or_else(|| fork.as_ref().map(|fork| fork.thread.clone()));
    if let Some(earlier) = earlier {
        let models = tokio::task::spawn_blocking(move || {
            crate::providers::codex_rollout::models_of_thread(&earlier)
        });
        acc.counted_under(models.await.unwrap_or_default());
    }
    // Server requests awaiting the user (approvals when not YOLO, and
    // questions), FIFO — the JSON-RPC request id plus the display fields. A
    // queue (not a single slot) so two requests arriving before the user
    // answers don't drop the first and deadlock the agent; only the head is
    // surfaced as the store's pending, and a decision or answer resolves that
    // head (see `resolve_approval` / `resolve_question`). YOLO answers
    // approvals inline and never parks one here.
    let mut requests = ServerRequests::default();
    // Role instructions to prepend to the first turn only (supervisors).
    let mut pending_instructions: Option<String> =
        facade.instructions.clone().filter(|_| !instructions_sent);
    // A model/effort switch requested before the thread is joined can't be sent
    // yet (there's no thread to update), but the HTTP call already returned 200 —
    // stash it here and apply it the instant we subscribe rather than dropping it.
    let mut pending_switch: Option<crate::session::ModelSwitch> = None;
    // `/persistent`: what to restore when Persistent mode is turned off.
    let mut persistent = super::persistent::Toggle::new(effort.as_deref());
    // The running turn (which `turn/interrupt` and `turn/steer` must name),
    // our requests in flight, and messages waiting for a turn to take them.
    let mut input = TurnInput {
        way: way.clone(),
        settings_update: aux.initialize_capabilities().is_some(),
        is_unjoined: rejoin.is_some(),
        ..Default::default()
    };
    // Which turn each of our messages landed in, for compact / revert / fork.
    let mut history = HistoryControls {
        way: way.clone(),
        ..Default::default()
    };
    for message in &doubted {
        history.expect(Prompt {
            uuid: message.id.clone(),
            text: message.text.clone(),
        });
    }
    let mut settled_since: Option<std::time::Instant> = None;
    let mut messages = super::messages::Messages::default();
    // The thread may be in the middle of a turn when we join it, or about to
    // begin one. What we do not hear of that is only in its rollout, like what
    // the source of a fork did after its chat was copied.
    if joins_running || fork.is_some() || is_unsettled(conv, session_id).await {
        input.settling.missed();
    }
    let mut asks_of_turn = joins_running;
    // What codex refused without asking, at a sandboxed access level.
    let mut refusals = super::refusals::Refusals::default();
    // The skills its composer offers on `/` (asked again, reloading, once
    // the skill roots land, and whenever codex says they changed).
    input.ask_skills(&out_tx, false);
    // A closed answer channel (session terminating) only disables
    // its arm; the input channel closing is what ends the driver.
    let mut answers_open = true;
    // Poll `thread/loaded/list` until the TUI's thread appears, then rejoin it —
    // retrying the resume until we're actually subscribed. Bounded by a deadline
    // so a TUI that never creates a thread (or died at startup) can't busy-poll
    // for the daemon's life.
    let mut discover = tokio::time::interval(std::time::Duration::from_millis(300));
    // If we can't rejoin the TUI's thread within this window, the ws path is up
    // but its thread protocol drifted — fall back to the rollout hybrid rather
    // than sit on an empty GUI. Generous enough for a slow TUI cold-start.
    let discover_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut needs_fallback = false;
    // Watch the TUI (the thread owner) for death: if it exits while the app-server
    // lives, the session is dead and must tear down rather than run against a
    // dead thread. try_wait is cheap; a coarse tick is fine.
    let mut upkeep = tokio::time::interval(std::time::Duration::from_secs(1));
    let mut tui_check = tokio::time::interval(std::time::Duration::from_secs(2));
    // MCP server health and running hooks (see `codex_status`).
    let mut live_status = crate::providers::codex_status::CodexStatus::default();
    // A respawned driver starts with no hook of its previous life running.
    crate::providers::claude_status::reset(store, session_id);
    let mut status_open = true;
    let slow = tokio::time::sleep(ANSWERS_SLOWLY);
    tokio::pin!(slow);
    let mut is_slow = false;

    let mut turns = crate::providers::yielding::Yielding::new();
    let reason = 'driver: loop {
        turns.let_others().await;
        let mut incoming: Option<ManagedPrompt> = None;
        tokio::select! {
            heard = hearing.next() => match heard {
                Ok(value) => {
                    // Our history controls' answers never reach the
                    // turn machinery; a confirmed revert cuts the shown
                    // conversation where the dropped turns began.
                    if let Some(cut) = history.settle(&value) {
                        if let Some(uuid) = cut {
                            let cut = store.with_generation(session_id, evidence.generation, || {
                                conv.truncate_before_user(session_id, &uuid);
                            });
                            if cut.is_none() { break 'driver DriverExit::Superseded; }
                        }
                        continue;
                    }
                    // Responses to the extras' own requests never reach the chat path.
                    match store.with_generation(session_id, evidence.generation, || {
                        aux.intercept(&value, store, conv, &out_tx, thread_id.as_deref())
                    }) {
                        None => break 'driver DriverExit::Superseded,
                        Some(true) => continue,
                        Some(false) => {}
                    }
                    let value = match &fork {
                        Some(fork) if thread_id.is_none() => super::tui::refuse_source(value, &fork.thread),
                        _ => value,
                    };
                    let method = value["method"].as_str().unwrap_or_default();
                    let params = &value["params"];
                    let of = params["threadId"].as_str();
                    let own = of.is_none() || of == thread_id.as_deref();
                    let turn_over = own && matches!(method, "turn/completed" | "turn/failed");
                    let turn = params.pointer("/turn/id").or_else(|| params.get("turnId"));
                    let turn = turn.and_then(Value::as_str).filter(|_| turn_over);
                    let mut heard_all = false;
                    if let Some(turn) = turn {
                        let settled = if input.settling.is_due(conv, session_id) {
                            Some(settle(conv, session_id, thread_id.as_deref(), &mut input.settling).await)
                        } else {
                            None
                        };
                        heard_all = input.settling.turn_over(turn, settled.as_ref().map(Option::as_ref));
                    }
                    let (mut torn, mut theirs) = (false, None);
                    if own {
                        torn = messages.is_torn(conv, session_id, method, params);
                        theirs = history.observe(method, params);
                    }
                    // One the user typed in the TUI.
                    let typed = theirs.filter(|sent| !headless && !conv.has_message(session_id, &sent.uuid));
                    let typed = typed.filter(|sent| !input.settling.has_message(conv, session_id, params, &sent.text));
                    let was_subscribed = subscribed;
                    let told = refusals.follow(&value, thread_id.as_deref(), policy.access.get());
                    conv.begin(Step::Said);
                    let applied = store.with_generation(session_id, evidence.generation, || {
                        if let Some(sent) = typed {
                            conv.push(session_id, vec![sent.echo()]);
                        }
                        if !told.before.is_empty() {
                            apply_updates(store, conv, session_id, told.before, &mut cur_mode, &mut acc);
                        }
                        if live_status.observe(&value, store, conv, session_id, thread_id.as_deref()) {
                            return;
                        }
                        let silent = torn.then(|| conv.silent(session_id));
                        handle_message(
                            &value, store, silent.as_ref().unwrap_or(conv), session_id, &out_tx,
                            &mut thread_id, &mut subscribed, &mut pending_prompts, &mut req_id,
                            &mut cur_mode, &mut acc, &policy, &mut requests, &mut input,
                            &mut pending_switch, headless,
                        );
                        if own && method == "item/completed" {
                            let rest = messages.rest(conv, session_id, params);
                            if !rest.is_empty() {
                                apply_updates(store, conv, session_id, rest, &mut cur_mode, &mut acc);
                            }
                        }
                        if !told.after.is_empty() {
                            apply_updates(store, conv, session_id, told.after, &mut cur_mode, &mut acc);
                        }
                    });
                    // Up to here the chat has all that is in the rollout: but
                    // for a message that Codex has not taken yet.
                    if let Some(turn) = turn.filter(|_| heard_all && history.expected.is_empty()) {
                        conv.heard(&turn_end(turn));
                    }
                    conv.end();
                    if applied.is_none() { break 'driver DriverExit::Superseded; }
                    rejoin.take_if(|_| subscribed);
                    let refused = rejoin.as_mut().and_then(|it| it.refused(&value, std::time::Instant::now()));
                    if let Some(why) = refused {
                        // Nobody tells how its turn goes on, but its file does.
                        if is_behind || was_working {
                            settle(conv, session_id, thread_id.as_deref(), &mut input.settling).await;
                            is_behind = false;
                            was_working &= is_unsettled(conv, session_id).await;
                        }
                        if store.with_generation(session_id, evidence.generation, || {
                            if !input.held.is_empty() {
                                crate::providers::say(conv, session_id, cannot_go_on(&why));
                            }
                            if !was_working {
                                apply_updates(store, conv, session_id, vec![AgentUpdate::Idle], &mut cur_mode, &mut acc);
                            }
                        }).is_none() { break 'driver DriverExit::Superseded; }
                    }
                    let joined = joins_running && subscribed && !was_subscribed;
                    if joined || own && method == "thread/reverted" {
                        settle(conv, session_id, thread_id.as_deref(), &mut input.settling).await;
                        is_behind = false;
                        // The engine may have gone before it showed them.
                        let lost = doubted.iter().filter(|m| !way.is_shown(conv, &m.id));
                        let lost = lost.map(|m| Prompt::of(Some(m.id.clone()), &m.text).echo());
                        let lost = lost.collect();
                        if store.with_generation(session_id, evidence.generation, || {
                            conv.push(session_id, lost);
                        }).is_none() { break 'driver DriverExit::Superseded; }
                    }
                    let answer = value["result"].is_object() && value["id"] == 2;
                    if answer && std::mem::take(&mut asks_of_turn) {
                        let turn = super::reattach::last_turn(&value["result"]["thread"]);
                        let told = turn.filter(|turn| match turn.ended_at {
                            Some(at) => picked_up && !store.knows_end(session_id, at),
                            None => true,
                        });
                        let nothing_ran = was_working && told.is_none();
                        if let Some(turn) = told {
                            let applied = store.with_generation(session_id, evidence.generation, || {
                                let _past = turn.past(store, session_id);
                                let silent = turn.is_shown(conv, session_id).then(|| conv.silent(session_id));
                                for frame in &turn.frames {
                                    handle_message(
                                        frame, store, silent.as_ref().unwrap_or(conv), session_id, &out_tx,
                                        &mut thread_id, &mut subscribed, &mut pending_prompts, &mut req_id,
                                        &mut cur_mode, &mut acc, &policy, &mut requests, &mut input,
                                        &mut pending_switch, headless,
                                    );
                                }
                            });
                            if applied.is_none() { break 'driver DriverExit::Superseded; }
                        }
                        if nothing_ran && store.with_generation(session_id, evidence.generation, || {
                            apply_updates(store, conv, session_id, vec![AgentUpdate::Idle], &mut cur_mode, &mut acc);
                        }).is_none() { break 'driver DriverExit::Superseded; }
                    }
                    // Refused, a hybrid asks again.
                    if answer || headless && value["id"] == 2 {
                        if let Some(replayed) = replayed.take() {
                            let _ = replayed.send(());
                        }
                    }
                    if store.with_generation(session_id, evidence.generation, || {
                        aux.observe(&value, store, conv, &out_tx, thread_id.as_deref(), subscribed);
                        aux.hold_goal(conv, &out_tx, thread_id.as_deref());
                    }).is_none() { break 'driver DriverExit::Superseded; }
                    if subscribed && !readiness_logged {
                        readiness_logged = true;
                        tracing::info!(session = %session_id, provider = "codex", stage = "thread_subscribed",
                            elapsed_ms = protocol_started.elapsed().as_millis() as u64, "spawn-timing");
                    }
                }
                Err(end) => break end,
            },
            () = &mut slow, if replayed.is_some() && !is_slow => {
                is_slow = true;
                settle(conv, session_id, thread_id.as_deref(), &mut input.settling).await;
            }
            // Drive discovery + rejoin until we're subscribed to the TUI's thread:
            // ask which threads are loaded (there's only ever one on this
            // per-session app-server) and (re)send `thread/resume` for it. The
            // first resume can precede the thread becoming "running", so we retry.
            // TUI-thread discovery is hybrid-only; headless started its own
            // thread and just waits for the id-101 response.
            _ = discover.tick(), if !subscribed && !needs_fallback && !headless => {
                if tokio::time::Instant::now() >= discover_deadline {
                    tracing::warn!(session = %session_id, "codex: couldn't rejoin the TUI thread in time; falling back to the rollout hybrid");
                    needs_fallback = true;
                    break DriverExit::DiscoveryExpired;
                } else {
                    match &thread_id {
                        None => {
                            let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": 100, "method": "thread/loaded/list", "params": {} }));
                        }
                        Some(tid) => {
                            let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "thread/resume", "params": { "threadId": tid } }));
                        }
                    }
                }
            },
            _ = tui_check.tick(), if tui_pty.is_some() => {
                if tui_pty.as_ref().is_some_and(|h| pty::has_exited(h)) {
                    tracing::info!(session = %session_id, "codex TUI exited; tearing down session");
                    break DriverExit::TuiExited;
                }
            },
            () = std::future::ready(()), if !is_behind && !held_back.is_empty() => {
                incoming = held_back.pop_front();
            }
            msg = rx.recv() => match msg {
                Some(prompt) if is_behind || !held_back.is_empty() => held_back.push_back(prompt),
                Some(prompt) => incoming = Some(prompt),
                None => break DriverExit::InputClosed, // managed input dropped → terminated
            },
            decision = drx.recv() => match decision {
                Some(decision) => {
                    let Some(steer) = store.with_generation(session_id, evidence.generation, || {
                        resolve_approval(store, session_id, &out_tx, &mut requests, &mut cur_mode, &decision, input.turns.running())
                    }) else { break DriverExit::Superseded; };
                    // A deny's note follows the bare `decline` as a steer into
                    // the turn, through the same path a typed message takes.
                    if let Some(text) = steer {
                        incoming = Some(ManagedPrompt { text, delivery: Delivery::Steer, sender: MessageSender::Human, uuid: None, images: Vec::new() });
                    }
                }
                None => break DriverExit::DecisionClosed,
            },
            answer = arx.recv(), if answers_open => match answer {
                Some(answer) => {
                    if store.with_generation(session_id, evidence.generation, || {
                        if let Some(notice) = resolve_question(store, session_id, &out_tx, &mut requests, &mut cur_mode, &answer, input.turns.running()) {
                            apply_updates(store, conv, session_id, vec![AgentUpdate::Notice(notice)], &mut cur_mode, &mut acc);
                        }
                    }).is_none() { break DriverExit::Superseded; }
                }
                None => answers_open = false,
            },
            // Time-based upkeep: lapse non-blocking questions, and never let a
            // message wait forever on a turn that went silent.
            now = upkeep.tick() => {
                let now = now.into_std();
                if store.with_generation(session_id, evidence.generation, || {
                    expire_parked(store, session_id, &out_tx, &mut requests, &mut cur_mode, now, input.turns.running());
                    if let Some(tid) = thread_id.as_deref() {
                        input.watchdog(now, &out_tx, &mut req_id, tid, &policy);
                        let waits = was_working || !input.held.is_empty();
                        if rejoin.as_mut().is_some_and(|it| it.asks_now(false, waits, now)) {
                            let _ = out_tx.send(thread_resume_request(tid, headless, policy.access.get(), policy.access.stated()));
                        }
                    }
                }).is_none() { break DriverExit::Superseded; }
                // A message it was sent before shows in the turn that took it.
                // While it is not joined, only its file says that the turn goes on.
                let is_at_work = input.turns.running() || rejoin.is_some() && was_working;
                let is_settled = !doubted.is_empty() && !is_behind && !is_at_work;
                settled_since = is_settled.then(|| settled_since.unwrap_or(now));
                if settled_since.is_some_and(|since| now - since >= TELLS_WITHIN) {
                    let left = way.left();
                    doubted.retain(|message| left.iter().any(|m| m.id == message.id));
                    let taken = unsent::on_record(&store.get(session_id), &doubted).await;
                    taken.iter().for_each(|id| way.got(id));
                    doubted.retain(|message| !taken.contains(&message.id));
                    history.expected.retain(|(id, _)| !doubted.iter().any(|m| m.id == *id));
                    unsent::doubt(conv, &way, "Codex", &std::mem::take(&mut doubted)).await;
                }
            },
            // An access switch rides on the next `turn/start`. Codex starts
            // some turns by itself (a goal's next step), so where it takes
            // settings from us the thread is told at once as well.
            // Elsewhere such a turn has to wait for the user's next message.
            _ = policy.access.changed(), if subscribed => {
                if let Some(tid) = thread_id.as_deref() {
                    if input.settings_update {
                        input.send_access(&out_tx, &mut req_id, tid, &policy);
                    }
                    aux.hold_goal(conv, &out_tx, thread_id.as_deref());
                    // One created at that level leaves the user's extra folders out.
                    if access != CodexAccess::Workspace {
                        aux.check_extra_folders(&out_tx);
                    }
                }
            },
            control = status_rx.recv(), if status_open => match control {
                Some(control) => live_status.request(&out_tx, thread_id.as_deref(), control),
                None => status_open = false,
            },
            intr = irx.recv() => match intr {
                Some(()) => {
                    // Only meaningful once we're subscribed to the TUI's
                    // thread; before that there is no turn to interrupt. A
                    // turn still starting is interrupted when its id arrives.
                    if let Some(tid) = thread_id.as_deref().filter(|_| subscribed) {
                        match input.turns.request_interrupt() {
                            Some(turn) => input.send_interrupt(&out_tx, &mut req_id, tid, &turn),
                            None => tracing::debug!(session = %session_id, "codex interrupt: no running turn yet"),
                        }
                    }
                }
                None => break DriverExit::InterruptClosed,
            },
            switch = mrx.recv() => match switch {
                Some(sw) => {
                    persistent.observe(sw.effort.as_deref());
                    // Settings live on the thread; partial params leave the
                    // rest untouched. The row's model follows codex: its
                    // `thread/settings/updated` notification (handled in
                    // `translate`), or the turn that took the switch.
                    match &thread_id {
                        Some(tid) if subscribed => {
                            switch_model(&out_tx, &mut req_id, tid, sw, &mut input);
                        }
                        // Not joined yet — stash it; `handle_message` applies it
                        // the moment the resume subscribes us to the thread.
                        _ => {
                            tracing::debug!(session = %session_id, "model switch requested before thread join — queued");
                            merge_pending_switch(&mut pending_switch, sw);
                        }
                    }
                }
                None => break DriverExit::ModelClosed,
            },
            control = scrx.recv() => {
                // A closed channel only means teardown is under way; the
                // input channel closing is what ends the driver.
                if let Some(control) = control {
                    if let Some(thread) = thread_id.clone().filter(|_| history.is_new(&control.action)) {
                        let turns = tokio::task::spawn_blocking(move || {
                            codex_turns(&crate::providers::codex_rollout::rollout_for_thread(&thread)?).ok()
                        });
                        history.learn(turns.await.ok().flatten().unwrap_or_default());
                    }
                    history.act(control, thread_id.as_deref().filter(|_| subscribed), &out_tx, &mut req_id);
                }
            },
            control = ctl_rx.recv(), if ctl_open => match control {
                Some(control) => aux.control(control, &out_tx, thread_id.as_deref().filter(|_| subscribed)),
                None => ctl_open = false,
            },
            stop = stop_rx.recv(), if stop_open => match stop {
                Some(stop) => aux.stop_task(stop, &out_tx, thread_id.as_deref().filter(|_| subscribed)),
                None => stop_open = false,
            },
            result = writer.join_next(), if hearing.is_empty() => break result.and_then(Result::ok).unwrap_or(DriverExit::WriterTaskFailed),
            status = child.exited(), if hearing.is_empty() => {
                break if status.is_ok() { DriverExit::ChildExited } else { DriverExit::ChildWaitFailed };
            }
        }
        // `/persistent` never reaches codex as text (the app-server has no
        // slash commands): it is an effort switch — see `persistent`.
        // `/persistent <prompt>` turns the mode on and sends the prompt.
        let incoming = match incoming {
            Some(prompt) => match super::persistent::parse(&prompt.text) {
                Some(command) => {
                    // A switch the next turn will carry is what the user sees
                    // as in force already.
                    let current = [&pending_switch, &input.next_switch]
                        .into_iter()
                        .find_map(|sw| sw.as_ref()?.effort.clone())
                        .or_else(|| acc.effort.clone())
                        .or_else(|| effort.clone());
                    let outcome = persistent.resolve(&command, current.as_deref());
                    if let Some(level) = outcome.effort {
                        let sw = crate::session::ModelSwitch {
                            model: None,
                            effort: Some(level),
                        };
                        match &thread_id {
                            Some(tid) if subscribed => {
                                switch_model(&out_tx, &mut req_id, tid, sw, &mut input);
                            }
                            _ => merge_pending_switch(&mut pending_switch, sw),
                        }
                    }
                    apply_updates(
                        store,
                        conv,
                        session_id,
                        vec![AgentUpdate::Notice(outcome.notice)],
                        &mut cur_mode,
                        &mut acc,
                    );
                    match command {
                        super::persistent::Command::EnableThen(text) => {
                            Some(ManagedPrompt { text, ..prompt })
                        }
                        super::persistent::Command::Toggle => {
                            way.got(prompt.uuid.as_deref().unwrap_or_default());
                            None
                        }
                    }
                }
                None => Some(prompt),
            },
            None => None,
        };
        // A user message, from either send channel. Echo it verbatim, but
        // prepend the role instructions (once) to what's actually sent.
        if let Some(ManagedPrompt {
            text,
            delivery,
            images,
            uuid,
            ..
        }) = incoming
        {
            // The echo's uuid names this message to Codex, and so to the
            // history controls and in the rollout (see `Prompt`).
            let mut prompt = Prompt::of(uuid, &text);
            let is_shown = way.is_shown(conv, &prompt.uuid);
            if store
                .with_generation(session_id, evidence.generation, || {
                    if !is_shown {
                        conv.push(session_id, vec![prompt.echo()]);
                    }
                    note_user_send(store, session_id, &mut cur_mode);
                    // The user's own words answer a refusal.
                    if crate::providers::from_the_user(&text) && refusals.forget() {
                        store.note_turn_blocked(session_id, None);
                    }
                })
                .is_none()
            {
                break DriverExit::Superseded;
            }
            prompt.text = with_instructions(&mut pending_instructions, text);
            history.expect(prompt.clone());
            match &thread_id {
                Some(tid) => {
                    input.submit_images(
                        &out_tx,
                        &mut req_id,
                        tid,
                        prompt,
                        images,
                        delivery,
                        &policy,
                    );
                    let now = std::time::Instant::now();
                    if rejoin
                        .as_mut()
                        .is_some_and(|it| it.asks_now(true, true, now))
                    {
                        let _ = out_tx.send(thread_resume_request(
                            tid,
                            headless,
                            policy.access.get(),
                            policy.access.stated(),
                        ));
                    }
                }
                // Thread not open yet — buffer the (already-wrapped) prompt;
                // the buffer is text, so images travel as path markers to the
                // uploads (the daemon's copies are not needed) — and say so.
                None => {
                    if !images.is_empty() {
                        crate::session::images::discard(&images);
                        apply_updates(
                            store,
                            conv,
                            session_id,
                            vec![AgentUpdate::Notice(MARKER_NOTICE.into())],
                            &mut cur_mode,
                            &mut acc,
                        );
                    }
                    prompt.text = crate::session::images::with_markers(prompt.text, &images);
                    pending_prompts.push(prompt)
                }
            }
        }
    };

    // A successor claims the generation and then replaces this driver's input
    // sender. If both have happened by the time the select wakes, it picks a
    // ready branch at random: the closed input (InputClosed) or one whose
    // generation check fails (Superseded). The closed channel is the more
    // precise account, so report it whichever branch ran.
    let reason = if reason == DriverExit::Superseded && rx.is_closed() && rx.is_empty() {
        DriverExit::InputClosed
    } else {
        reason
    };
    crate::providers::unless_leaving().await;
    evidence.reason = reason;
    let is_dropped = !needs_fallback
        && matches!(
            reason,
            DriverExit::WebsocketClose
                | DriverExit::WebsocketEof
                | DriverExit::WebsocketReadFailed
                | DriverExit::WebsocketWriteFailed
        )
        && tokio::time::timeout(EXITS_WITHIN, child.exited())
            .await
            .is_err();
    // It would wait for an answer that it cannot get any more.
    let goes_on = is_dropped && requests.queue.is_empty();
    if let Some(turn) = input.turns.active.clone().filter(|_| goes_on) {
        let of = (thread_id.as_deref(), turn.as_str());
        let settling = &mut input.settling;
        until_it_is_over(
            conv,
            session_id,
            of,
            settling,
            &mut child,
            &mut rx,
            &mut irx,
            &mut held_back,
        )
        .await;
    }
    // Messages still waiting for a turn go to the rollout fallback as text,
    // their images as markers to the uploads; the daemon's copies go now.
    let held_images = input.held.iter().any(|held| !held.images.is_empty());
    let held_prompts: Vec<Prompt> = if needs_fallback {
        input
            .held
            .drain(..)
            .map(|held| Prompt {
                text: crate::session::images::with_markers(held.prompt.text, &held.images),
                ..held.prompt
            })
            .collect()
    } else {
        Vec::new()
    };
    input.discard_images();
    // What comes now is refused.
    rx.close();
    while let Ok(prompt) = rx.try_recv() {
        held_back.push_back(prompt);
    }
    for prompt in &held_back {
        crate::session::images::discard(&prompt.images);
    }
    if needs_fallback {
        let _ = store.with_generation(session_id, evidence.generation, || {
            for ManagedPrompt { text, uuid, .. } in held_back {
                let mut prompt = Prompt::of(uuid, &text);
                if !way.is_shown(conv, &prompt.uuid) {
                    conv.push(session_id, vec![prompt.echo()]);
                }
                prompt.text = with_instructions(&mut pending_instructions, prompt.text);
                pending_prompts.push(prompt);
            }
        });
    } else if store.owns_generation(session_id, evidence.generation) {
        // The last of the chat, whatever comes of the agent now.
        if is_dropped {
            crate::providers::say(conv, session_id, DROPPED.into());
        }
        unsent::settle(store, conv, session_id).await;
        store.said_last_words(session_id);
    }

    // Tear down the ws attempt (app-server + the `--remote` TUI) before any
    // fallback, so the rollout path starts from a clean slate.
    writer.abort_all();
    // abort is idempotent even if the writer itself triggered teardown.
    evidence.cleanup = child.cleanup().await;
    evidence.exit_status = child.exit_status();
    evidence.record("appserver_terminal");
    if let Some(handle) = &tui_pty {
        let _ = pty::signal_child(handle, Signal::Sigkill);
    }

    if evidence.cleanup.failed() {
        anyhow::bail!(
            "codex owned app-server cleanup incomplete: {:?}",
            evidence.cleanup
        );
    }

    // The thread protocol drifted (ws up, but we never rejoined): degrade to the
    // rollout hybrid so the pane still works — carrying any prompts that were
    // buffered while waiting for the thread, so a message the GUI already shows
    // as sent still reaches the agent.
    if needs_fallback {
        // Anything still waiting for a turn has not reached the agent either.
        pending_prompts.extend(held_prompts);
        if held_images {
            apply_updates(
                store,
                conv,
                session_id,
                vec![AgentUpdate::Notice(MARKER_NOTICE.into())],
                &mut cur_mode,
                &mut acc,
            );
        }
        return run_rollout_fallback(
            store,
            shown,
            session_id,
            cwd,
            model,
            effort,
            context_window,
            bin,
            policy.access.get(),
            facade,
            extras,
            // Whatever the ws path had not yet delivered. `pending_prompts` are
            // already instruction-wrapped, so this is `None` once the first one
            // consumed the brief.
            pending_instructions,
            pending_prompts,
            // Hybrid-only: `needs_fallback` is set exclusively in the
            // TUI-thread discovery arm, which is gated on `!headless`.
            false,
            evidence,
            None,
        )
        .await;
    }
    if reason == DriverExit::ChildExited
        && evidence.exit_status.is_some_and(|status| !status.success())
    {
        anyhow::bail!("codex app-server exited unsuccessfully");
    }
    if matches!(
        reason,
        DriverExit::WebsocketReadFailed
            | DriverExit::WebsocketWriteFailed
            | DriverExit::WriterTaskFailed
            | DriverExit::OutboundClosed
            | DriverExit::ChildWaitFailed
    ) {
        anyhow::bail!("codex driver ended: {reason:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    /// The `wks-result` contract rides the role instructions, and the role
    /// instructions ride the FIRST prompt — once, never twice.
    #[test]
    fn role_instructions_ride_the_first_prompt_only() {
        let mut pending = Some("ROLE BRIEF".to_string());
        assert_eq!(
            with_instructions(&mut pending, "do the thing".into()),
            "ROLE BRIEF\n\ndo the thing"
        );
        assert_eq!(with_instructions(&mut pending, "next".into()), "next");
    }

    #[test]
    fn a_session_with_no_role_brief_sends_the_prompt_untouched() {
        assert_eq!(with_instructions(&mut None, "hi".into()), "hi");
    }

    #[test]
    fn skill_roots_request_is_sent_only_when_the_launcher_supplied_roots() {
        assert!(skill_roots_request(&[]).is_none());
        let sent = skill_roots_request(&["/h/.workspacer/agent-skills/v/workspacer/skills".into()])
            .expect("roots produce a request");
        assert_eq!(sent["method"], "skills/extraRoots/set");
        assert_eq!(sent["id"], SKILL_ROOTS_RPC_ID);
        assert_eq!(
            sent["params"]["extraRoots"],
            json!(["/h/.workspacer/agent-skills/v/workspacer/skills"])
        );
    }
}
