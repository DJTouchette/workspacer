//! Provider adapters for non-Claude coding agents. See
//! docs/multi-agent-providers.md.
//!
//! Each adapter drives an agent's native machine interface (OpenCode's
//! `serve` HTTP+SSE, Codex's `app-server` JSON-RPC) and translates its events
//! into claudemon's existing session model — `SessionState` (mode / pending),
//! the conversation delta stream, and the status line (model / usage / cost) —
//! so the hub bus, renderer, and Fleet Deck observe every provider identically
//! to a Claude session.
//!
//! The translation is split into a *pure* per-provider layer (native event →
//! [`AgentUpdate`]s, unit-tested) and a shared *apply* layer ([`apply_updates`])
//! that drives the stores. The live process/transport clients live in each
//! provider module.

pub mod acp;
pub mod acp_agent;
pub mod adapter;
pub mod antigravity;
pub mod antigravity_artifacts;
pub mod antigravity_usage;
pub mod claude_pty;
pub(crate) mod claude_status;
pub mod claude_stream;
pub mod codex;
pub mod codex_rollout;
pub(crate) mod codex_status;
pub(crate) mod codex_terminal_logs;
pub mod codex_usage;
pub mod copilot;
pub mod copilot_usage;
pub(crate) mod elicitation;
mod models;
pub mod opencode;
pub mod pi;
pub(crate) mod port;
mod spawn;
#[cfg(test)]
mod tests;
mod updates;
mod usage_acc;
mod yielding;

/// Workspacer MCP facade wiring for a managed supervisor: the facade MCP server
/// URL to register with the provider, and the launch's role instructions (a
/// system prompt where the provider has one, else prepended to the agent's
/// first turn: see `adapter::ProviderAdapter::prepends_instructions`). Both
/// `None` for a normal (non-supervisor) agent.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Facade {
    pub mcp_url: Option<String>,
    pub instructions: Option<String>,
}

pub(crate) use models::cached_or_refresh;
pub use models::{persist_models_at, ModelInfo};
pub(crate) use spawn::reattach_pty;
#[cfg(test)]
pub(crate) use spawn::spawn_attach_pty;
pub use spawn::SpawnExtras;
pub(crate) use spawn::{spawn_attach_pty_with, wire_attach_pty};
pub use updates::{apply_updates, conversation_item, AgentUpdate};
pub(crate) use updates::{note_user_send, plan_from_value, set_mode};
pub use usage_acc::UsageAcc;
pub(crate) use usage_acc::{rate_limits_from, WindowReading};

/// Parse a Codex `RateLimitSnapshot` — camelCase on the app-server wire
/// (`usedPercent`/`windowDurationMins`/`resetsAt`), snake_case in rollout
/// `event_msg`s (`used_percent`/`window_minutes`/`resets_at`) — into a
/// [`AgentUpdate::RateLimits`]. Each window is bucketed by its duration (≤12h →
/// the 5h slot, longer → the 7d slot), falling back to primary→5h /
/// secondary→7d when the duration is absent.
/// Open ANOTHER tool's SQLite database for reading — Codex's `state_5.sqlite`,
/// Copilot's `session-store.db`. Never ours; `store::Db` owns that one.
///
/// Read-only and WAL-aware FIRST, `immutable=1` only as a fallback, and the
/// order is load-bearing rather than a preference. `immutable=1` tells SQLite
/// to ignore the write-ahead log entirely, which is attractive (no locking, no
/// contention with the running CLI) and quietly catastrophic: measured
/// 2026-08-28, an immutable read of Copilot's `session-store.db` returned
/// **zero** `assistant_usage_events` rows while a WAL-aware read of the same
/// file returned all 56 — its 167 KB main file had last checkpointed two days
/// earlier and every event lived in a 3.3 MB uncheckpointed WAL. A UI shown
/// that zero would have reported "you have used nothing", which is the exact
/// class of lie this whole data layer exists to stop.
///
/// So: take the WAL. Concurrent readers are what WAL mode is for and they do
/// not block the writing CLI. The immutable fallback stays for the case that
/// genuinely needs it — a database on a read-only mount, where the `-shm` file
/// cannot be created — and a caller that gets it should treat missing rows as
/// unknown rather than as zero.
pub(crate) fn open_foreign_sqlite_readonly(path: &std::path::Path) -> Option<rusqlite::Connection> {
    if !path.is_file() {
        return None;
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI;
    let display = path.display();
    rusqlite::Connection::open_with_flags(format!("file:{display}?mode=ro"), flags)
        .or_else(|_| {
            rusqlite::Connection::open_with_flags(
                format!("file:{display}?mode=ro&immutable=1"),
                flags,
            )
        })
        .ok()
}

/// Context window size (tokens) for well-known model families, used when the
/// provider's own events don't report one. `None` for a model no row covers,
/// and the context meter simply doesn't render — a missing meter beats a wrong
/// one.
///
/// The KNOWLEDGE moved out from under this function: the hand-rolled
/// `if m.contains(...)` chain that used to live here was one of five parallel
/// window tables in this repo, and it disagreed with two of the others about
/// `gpt-5-codex`. It is now a call into [`crate::session::windows`], which is
/// pinned to contracts/model-context-windows.json alongside its TypeScript and
/// Go twins. The function survives because the call sites do.
pub fn context_window_for(model: &str) -> Option<u64> {
    crate::session::windows::window_for(model)
}

/// Window implied by a model string the session was *asked* for — the alias the
/// user picked (`opus[1m]`), not a concrete provider id. Claude Code strips the
/// `[1m]` marker from the `model` it writes into the transcript, so the request
/// is the only carrier of a 1M choice until the provider reports a window.
///
/// Deliberately narrower than [`context_window_for`]: it answers only "was 1M
/// asked for", and `None` means "says nothing", NOT "200k".
pub fn requested_context_window_for(model: &str) -> Option<u64> {
    crate::session::windows::requested_window_for(model)
}

/// Pick up an agent a previous engine left running under a shim, by the
/// provider and transport recorded beside it. `None` when this engine has no
/// driver for that kind (the shim then stops its agent once its orphan
/// timeout passes). The receiver resolves once the journal is replayed and the
/// chat has all else that the last engine left on record.
pub fn reattach_session(
    store: crate::session::SessionStore,
    conv: crate::session::ConversationStore,
    found: crate::agent_shim::Found,
    companion: Option<crate::agent_shim::Found>,
) -> Option<tokio::sync::oneshot::Receiver<()>> {
    match (
        found.record.provider.as_str(),
        found.record.transport.as_str(),
    ) {
        ("codex", "appserver" | "fallback") => {
            Some(codex::reattach_session(store, conv, found, companion))
        }
        ("opencode", "serve") => Some(opencode::reattach_session(store, conv, found, companion)),
        ("claude", "stream") => Some(claude_stream::reattach_session(store, conv, found)),
        ("antigravity", "acp") => Some(antigravity::reattach_session(store, conv, found)),
        ("acp", "acp") => Some(acp_agent::reattach_session(store, conv, found)),
        ("pi", "rpc") => Some(pi::reattach_session(store, conv, found)),
        ("pi", "tui") => Some(pi::reattach_tui_session(store, conv, found)),
        (crate::daemon::spawn::NATIVE_PTY_PROVIDER, "pty") => Some(
            crate::daemon::spawn::reattach_native_pty(store, conv, found, Vec::new()),
        ),
        _ => None,
    }
}

/// Whether picking up such an agent takes an answer of its own, not only what
/// its shim kept.
pub fn must_answer(provider: &str, transport: &str) -> bool {
    matches!(
        (provider, transport),
        ("opencode", "serve") | ("codex", "appserver")
    )
}

/// Whether the state of such an agent's shim holds something the chat still
/// lacks when both died ([`Found::dead`]): what the agent said, or messages it
/// never got.
///
/// [`Found::dead`]: crate::agent_shim::Found::dead
pub fn leaves_words(provider: &str, transport: &str) -> bool {
    matches!(
        (provider, transport),
        ("acp" | "antigravity", "acp")
            | ("pi", "rpc" | "tui")
            | ("copilot", "turn")
            | ("opencode", "serve")
    )
}

/// What the chat of an agent that died with its shim says after the last of
/// what it said.
pub(crate) const CUT_OFF: &str = "The agent was cut off here: it stopped together with Workspacer.";

/// What a session says when its running agent cannot be picked up. (Why is in
/// the log.)
pub(crate) const OUT_OF_REACH: &str =
    "the agent was left running by the previous engine, but could not be reached; start the session again";

/// `count` messages of the user's, in what a chat says became of them.
pub(crate) fn last_messages(count: usize) -> String {
    match count {
        1 => "the last message".to_owned(),
        n => format!("the last {n} messages"),
    }
}

/// What the chat says when the agent stopped before it got its last `unread`
/// messages.
pub(crate) fn stopped_before(label: &str, unread: usize) -> Option<String> {
    let what = last_messages(unread);
    (unread > 0).then(|| format!("{label} stopped before it got {what}."))
}

/// What the chat says when an agent that still runs will not get its last
/// `unread` messages.
pub(crate) fn never_got(label: &str, unread: usize) -> Option<String> {
    let what = last_messages(unread);
    (unread > 0).then(|| format!("{label} did not get {what}. Send again what you still need."))
}

/// The messages that a driver whose session was ended had not come to. None is
/// taken in after them, which nobody would read.
pub(crate) fn left_in<T>(
    messages: &mut tokio::sync::mpsc::UnboundedReceiver<T>,
) -> impl Iterator<Item = T> + '_ {
    messages.close();
    std::iter::from_fn(|| messages.try_recv().ok())
}

/// Before a connection that broke is taken for an agent that is gone: when the
/// runtime goes away its tasks end in any order, and an engine that leaves its
/// agents running must stop none for it. A task that waits then goes too.
pub(crate) async fn unless_leaving() {
    if crate::agent_shim::detaching() {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// How long an agent may take to start before the chat says that it is slow.
pub(crate) const SLOW_START: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) fn still_starting(label: &str) -> String {
    format!("{label} is still starting. It gets the message when it is ready.")
}

/// How a TUI begins the title it gives its terminal.
pub(crate) const TITLE: &[u8] = b"\x1b]0;";

/// Wait until the TUI whose `output` this is takes what is typed: while it
/// starts it shows its editor, but a message submitted there stays in it. Pi and
/// Codex give their terminal a title once that is over.
pub(crate) async fn started(mut output: tokio::sync::broadcast::Receiver<Vec<u8>>) {
    let mut shown = Vec::new();
    loop {
        match output.recv().await {
            Ok(chunk) => shown.extend(chunk),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
        if find(&shown, TITLE).is_some() {
            return;
        }
        // A title may come in two chunks.
        shown.drain(..shown.len().saturating_sub(TITLE.len()));
    }
}

/// What the chat says when a message waits because an Enter would answer the
/// question that a TUI has on its screen with `answer`.
pub(crate) fn asks_something(label: &str, answer: &str) -> String {
    format!(
        "{label} asks something in its terminal (“{answer}” is one answer). \
         It gets the message when you have answered there."
    )
}

/// What the chat says when a message waits for a TUI that shows no prompt.
pub(crate) fn shows_no_prompt(label: &str) -> String {
    format!(
        "{label} does not show its prompt. It gets the message when it does: \
         look in its terminal if that takes long."
    )
}

/// What the chat says when a message goes to a TUI that never said it is up.
pub(crate) fn unready(label: &str) -> String {
    format!(
        "{label} did not say that it is ready. The message was typed into its terminal: \
         look there if nothing happens."
    )
}

pub(crate) fn find(bytes: &[u8], what: &[u8]) -> Option<usize> {
    bytes.windows(what.len()).position(|at| at == what)
}

/// [`CUT_OFF`], unless the chat has it at its end: an engine that was killed right
/// after it said so leaves the next one the same agent to find.
pub(crate) fn cut_off(
    conv: &crate::session::ConversationStore,
    session_id: &str,
) -> Option<AgentUpdate> {
    (!conv.ends_in_notice(session_id, CUT_OFF)).then(|| AgentUpdate::Notice(CUT_OFF.into()))
}

/// Put a notice of the driver's into the chat, unless that has it at its end
/// (see [`cut_off`]).
pub(crate) fn say(conv: &crate::session::ConversationStore, session_id: &str, notice: String) {
    if conv.ends_in_notice(session_id, &notice) {
        return;
    }
    conv.push(
        session_id,
        vec![
            crate::session::conversation::ConversationItem::AssistantNotice {
                text: notice,
                notice: true,
                timestamp: updates::now_rfc3339(),
            },
        ],
    );
}

/// Whether the chat holds `text` among the agent's words or its driver's.
pub(crate) fn says(conv: &crate::session::ConversationStore, session_id: &str, text: &str) -> bool {
    use crate::session::conversation::ConversationItem as Item;
    let (_, items) = conv.snapshot(session_id).unwrap_or_default();
    items.iter().any(|item| match item {
        Item::AssistantText { text: said, .. } | Item::AssistantNotice { text: said, .. } => {
            said.contains(text)
        }
        _ => false,
    })
}

/// An agent could not even be started: the chat gets the `messages` for it,
/// and why it has none of them.
pub(crate) async fn failed_to_start(
    store: &crate::session::SessionStore,
    conv: &crate::session::ConversationStore,
    session_id: &str,
    label: &str,
    error: &anyhow::Error,
    mut messages: tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    let mut updates: Vec<_> = left_in(&mut messages).map(AgentUpdate::UserText).collect();
    let unread = updates.len();
    updates.push(AgentUpdate::Error(format!(
        "{label} did not start: {error:#}"
    )));
    updates.extend(stopped_before(label, unread).map(AgentUpdate::Notice));
    updates.push(AgentUpdate::Idle);
    let mut mode = crate::session::state::SessionMode::Responding;
    apply_updates(
        store,
        conv,
        session_id,
        updates,
        &mut mode,
        &mut UsageAcc::new(),
    );
    save_chat(conv, session_id).await;
}

/// The turn of `label`'s that ended with the stop reason `reason` fell short:
/// the ones that mean it stopped before an answer, as ACP and the model APIs
/// spell them. An ordinary end and a stop by the user say nothing.
pub(crate) fn cut_short(label: &str, reason: &str) -> Option<AgentUpdate> {
    Some(AgentUpdate::CutShort(match reason {
        "refusal" => format!("{label} refused to continue this turn."),
        "max_tokens" | "length" => {
            format!("{label} stopped: the turn reached its token limit.")
        }
        "max_turn_requests" => {
            format!("{label} stopped: the turn reached its limit of model requests.")
        }
        _ => return None,
    }))
}

/// Wait until the chat is on disk: the only other copy of what was just taken
/// in is about to go.
pub(crate) async fn save_chat(conv: &crate::session::ConversationStore, session_id: &str) {
    if conv.is_saved(session_id) {
        let conv = conv.clone();
        let _ = tokio::task::spawn_blocking(move || conv.flush_chats(CHAT_LIMIT)).await;
    }
}

/// How long that waits for a disk that does not write.
const CHAT_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a shim runs a companion of a session's main agent process (the
/// TUI attached to Codex's app-server), reattached with that process.
pub fn is_companion_shim(provider: &str, transport: &str) -> bool {
    matches!(
        (provider, transport),
        ("codex", "tui") | ("opencode", "attach")
    )
}

/// Revive a session that had no agent process between turns (see
/// [`crate::agent_shim::Dormant`]), with the shim of the turn it was running,
/// if any. `None` when this engine has no driver for its provider.
pub fn revive_dormant(
    store: crate::session::SessionStore,
    conv: crate::session::ConversationStore,
    found: crate::agent_shim::FoundDormant,
    turn: Option<crate::agent_shim::Found>,
) -> Option<tokio::sync::oneshot::Receiver<()>> {
    match found.record.provider.as_str() {
        "copilot" => Some(copilot::revive_session(store, conv, found, turn)),
        _ => None,
    }
}

/// Whether `text` sent to an agent is the user's own words, not the hub's or
/// another agent's (as the hub words them: its `sessions::user_request`).
pub(crate) fn from_the_user(text: &str) -> bool {
    const NOT_THE_USER: [&str; 7] = [
        "[fleet]",
        "[supervisor]",
        "[Message from the assistant on",
        "[pull request] New review comments on ",
        "[pull request] Updates on ",
        "[ticket] Updates on ",
        "[ticket proposal] The user decided on ",
    ];
    let text = text.trim_start();
    !NOT_THE_USER.iter().any(|mark| text.starts_with(mark))
}
