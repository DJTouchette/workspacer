//! The PTY hub: wrapper and PTY-child registration, the per-session output
//! ring and byte broadcast, bracketed-paste tracking, terminal geometry, and
//! the PTY permission-mode switch that reads the footer off the screen.

use super::*;

/// The PTY-side plumbing of every session that has a terminal: the wrapper
/// handle that reaches the child's stdin, the live in-daemon PTY child, the
/// output ring and its byte broadcast, bracketed-paste state and the last
/// known grid. Owned by [`SessionStore`]; keyed by session id.
#[derive(Clone, Default)]
pub(super) struct PtyHub {
    pub(super) wrappers: Arc<DashMap<String, WrapperHandle>>,
    pub(super) buffers: Arc<DashMap<String, Arc<Mutex<OutputBuffer>>>>,
    pub(super) bytes_tx: Arc<DashMap<String, broadcast::Sender<Vec<u8>>>>,
    /// Live in-daemon PTY children, keyed by session_id, so daemon shutdown can
    /// kill them (they have no `kill_on_drop`, unlike the managed providers'
    /// tokio children) and their exit can be reaped. Without this, quitting the
    /// launcher orphans every `claude` PTY it spawned.
    pub(super) ptys: Arc<DashMap<String, Arc<crate::wrapper::pty::PtyHandle>>>,
    /// Bracketed-paste (DECSET 2004) state per session, tracked from the PTY
    /// output stream in [`Self::record_output`]. `send_message_now` frames
    /// chat as a bracketed paste; if the TUI has paste mode *off* (cold-start
    /// trust/OAuth screens), the markers would land as literal text — so the
    /// flush holds while this is explicitly `false` and reschedules when the
    /// enable sequence appears. `None` (never observed) does not gate.
    pub(super) paste_modes: Arc<DashMap<String, PasteModeTracker>>,
    /// Last-known PTY size (cols, rows) per session — set at spawn/register and
    /// on `/resize`. The live permission-mode switch reconstructs the screen
    /// from the output ring with `vt100`, which needs the real grid to place
    /// the footer rows correctly.
    pub(super) term_sizes: Arc<DashMap<String, (u16, u16)>>,
    /// The composers of the Claude terminals launched here. One that runs in a
    /// wrapper's own terminal has none: what is typed there is not seen.
    pub(super) composers: Arc<DashMap<String, super::composer::Composer>>,
    /// Those of them where a person may have put a draft aside (Ctrl-S), which
    /// Claude brings back after any message.
    pub(super) drafts_aside: Arc<DashSet<String>>,
    /// When a message last went in behind a draft that was put aside, until the
    /// screen shows that it is back.
    pub(super) behind_draft_at: Arc<DashMap<String, tokio::time::Instant>>,
    /// What a person types while a message goes in, to be written right after.
    pub(super) held_keys: Arc<DashMap<String, VecDeque<Vec<u8>>>>,
}

impl PtyHub {
    /// Make sure a session has an output ring and a byte channel, keeping
    /// existing ones (a resume or a hybrid attach must not cut off viewers).
    pub(super) fn ensure_output(&self, session_id: &str) {
        self.buffers
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(OutputBuffer::new(OUTPUT_BUFFER_CAP))));
        self.bytes_tx
            .entry(session_id.to_string())
            .or_insert_with(|| broadcast::channel(BYTE_BROADCAST_CAPACITY).0);
    }

    /// Drop a session's input wrapper, output ring and byte channel.
    pub(super) fn release_io(&self, session_id: &str) {
        self.wrappers.remove(session_id);
        self.buffers.remove(session_id);
        self.bytes_tx.remove(session_id);
        self.composers.remove(session_id);
        self.drafts_aside.remove(session_id);
        self.held_keys.remove(session_id);
        self.behind_draft_at.remove(session_id);
    }
}

pub(super) const OUTPUT_BUFFER_CAP: usize = 256 * 1024; // 256 KiB per session
pub(super) const BYTE_BROADCAST_CAPACITY: usize = 1024;
/// Shift+Tab presses a permission-mode switch may make before concluding the
/// target mode isn't in this session's cycle. Claude Code cycles at most four
/// modes, so six covers a full loop with slack for a double-draw.
pub(super) const MODE_MAX_PRESSES: u32 = 6;
/// How often the mode switch re-reads the screen while waiting for the footer
/// to react to a press.
pub(super) const MODE_POLL_MS: u64 = 50;
/// How long a press may go without an observable footer change before the
/// switch gives up (`Unverified`). TUI redraw after Shift+Tab is near-instant;
/// this is generous slack for a loaded machine.
pub(super) const MODE_CHANGE_TIMEOUT_MS: u64 = 1200;
/// Terminal size assumed for sessions whose size was never reported.
pub(super) const DEFAULT_TERM_SIZE: (u16, u16) = (80, 24);
/// Upper bound on a reported PTY grid. `screen_permission_mode` rebuilds the
/// session's screen with `vt100::Parser::new(rows, cols, 0)`, which eagerly
/// allocates `cols * rows` cells — so an unvalidated `65535x65535` from any of
/// the three reporting paths (`/resize`, wrapper Register, spawn) turns one
/// request into a multi-gigabyte allocation. No real terminal is anywhere near
/// this; clamping (rather than rejecting) keeps an oversized report harmless
/// instead of failing a resize the child itself accepted.
pub(super) const MAX_TERM_SIZE: (u16, u16) = (1000, 500);

/// Tracks the child's bracketed-paste (DECSET 2004) state from its output
/// stream. `enabled` is `None` until either toggle sequence has been seen.
/// `tail` holds the last few bytes of the previous chunk so a toggle sequence
/// split across chunk boundaries is still recognized.
#[derive(Default)]
pub(super) struct PasteModeTracker {
    pub(super) enabled: Option<bool>,
    tail: Vec<u8>,
}

pub(super) const PASTE_ON: &[u8] = b"\x1b[?2004h";
pub(super) const PASTE_OFF: &[u8] = b"\x1b[?2004l";

impl PasteModeTracker {
    /// Scan a chunk (prefixed with the retained tail) for the *last* paste
    /// toggle it contains and update `enabled`. Returns the new state when a
    /// toggle was seen in this chunk.
    pub(super) fn scan(&mut self, chunk: &[u8]) -> Option<bool> {
        let mut hay = std::mem::take(&mut self.tail);
        hay.extend_from_slice(chunk);
        let last_on = find_last(&hay, PASTE_ON);
        let last_off = find_last(&hay, PASTE_OFF);
        let seen = match (last_on, last_off) {
            (Some(on), Some(off)) => Some(on > off),
            (Some(_), None) => Some(true),
            (None, Some(_)) => Some(false),
            (None, None) => None,
        };
        if seen.is_some() {
            self.enabled = seen;
        }
        // Keep one sequence-length-minus-one of tail for boundary spanning.
        let keep = hay.len().min(PASTE_ON.len() - 1);
        self.tail = hay[hay.len() - keep..].to_vec();
        seen
    }
}

pub(super) fn find_last(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

/// Per-session ring buffer of raw PTY bytes the child has produced so far.
#[derive(Default)]
pub struct OutputBuffer {
    bytes: VecDeque<u8>,
    cap: usize,
}

impl OutputBuffer {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            bytes: VecDeque::with_capacity(cap.min(8192)),
            cap,
        }
    }

    pub(super) fn push(&mut self, chunk: &[u8]) {
        if chunk.len() >= self.cap {
            self.bytes.clear();
            let tail = &chunk[chunk.len() - self.cap..];
            self.bytes.extend(tail.iter().copied());
            return;
        }
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(self.cap);
        self.bytes.drain(..overflow);
        self.bytes.extend(chunk.iter().copied());
    }

    pub(super) fn snapshot(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }
}

/// Handle the daemon keeps for each connected wrapper. Sending into `tx`
/// reaches the wrapper's WebSocket and ultimately the child's stdin / signals.
#[derive(Clone)]
pub struct WrapperHandle {
    pub tx: mpsc::UnboundedSender<WrapperMessage>,
}

impl SessionStore {
    /// Register a spawned PTY child so it can be killed on daemon shutdown and
    /// reaped on exit.
    pub fn register_pty(&self, session_id: &str, handle: Arc<crate::wrapper::pty::PtyHandle>) {
        self.pty.ptys.insert(session_id.to_string(), handle);
    }

    /// The registered PTY handle for a session, if any. Test/diagnostic accessor.
    pub fn pty_handle(&self, session_id: &str) -> Option<Arc<crate::wrapper::pty::PtyHandle>> {
        self.pty.ptys.get(session_id).map(|h| h.clone())
    }

    /// Reap the caller's own PTY child, and clear the registry slot only if it
    /// still holds that child.
    ///
    /// Ownership is by handle identity rather than generation because the reader
    /// task already holds its `Arc` — and because it must reap its child either
    /// way. A previous life's reader reaching EOF after a restart still needs to
    /// collect its zombie; what it must not do is remove and SIGKILL the
    /// successor's child, which is exactly what keying on the id alone did.
    pub fn reap_pty_owned(&self, session_id: &str, mine: &Arc<crate::wrapper::pty::PtyHandle>) {
        self.pty
            .ptys
            .remove_if(session_id, |_, live| Arc::ptr_eq(live, mine));
        self.reap_handle(mine.clone());
    }

    /// Reap and forget a PTY child after its reader loop ended. Usually the reader
    /// stopped because the child exited (EOF) and `wait()` returns immediately —
    /// but the reader can also break on a transient read *error* while the child
    /// is still alive. To avoid blocking a runtime worker on `wait()` in that case
    /// (and starving `signal_child`/`has_exited`, which take the same mutex), reap
    /// on the blocking pool and kill first if the child hasn't already exited.
    pub(super) fn reap_handle(&self, handle: Arc<crate::wrapper::pty::PtyHandle>) {
        // Already exited (the common EOF path) → reaped right away; a reader
        // that broke while the child lives kills it first.
        tokio::task::spawn_blocking(move || handle.reap_blocking());
    }

    /// Kill every live in-daemon PTY child. Called on daemon shutdown so the
    /// `claude` processes it spawned don't outlive the daemon (and the launcher).
    ///
    /// When detaching (see [`crate::agent_shim::detaching`]), terminal agents
    /// under a shim are left running for a later engine to reattach.
    pub fn kill_all_ptys(&self) {
        let detaching = crate::agent_shim::detaching();
        for entry in self.pty.ptys.iter() {
            if detaching && entry.value().is_shim() {
                continue;
            }
            let _ =
                crate::wrapper::pty::signal_child(entry.value(), crate::protocol::Signal::Sigkill);
        }
    }

    /// Final sweep after the embedded runtime has stopped all provider tasks.
    /// Called only on the backend owner thread, never on the UI/executor.
    pub(crate) fn reap_shutdown_ptys(&self) {
        self.kill_all_ptys();
        let detaching = crate::agent_shim::detaching();
        for entry in self.pty.ptys.iter() {
            if detaching && entry.value().is_shim() {
                continue;
            }
            entry.value().reap_blocking();
        }
    }

    /// Attach a wrapper's control channel to a session. First registration
    /// wins: while another wrapper (or an in-daemon PTY spawn, which shares this
    /// map) still holds the id, a second Register is refused with `None` rather
    /// than silently taking over. `/wrapper/:id` is unauthenticated, so without
    /// this any local process could name a live session's id and become the
    /// destination for every subsequent input/signal/resize — the same hijack
    /// the bus router's first-registration-wins guard closes. Ownership is
    /// released the moment the incumbent's channel drops (`deregister_wrapper`,
    /// or the sender closing when its pump task ends), so a genuine reconnect
    /// after the old socket dies still registers cleanly.
    pub fn register_wrapper(
        &self,
        session_id: &str,
        cwd: &str,
        handle: WrapperHandle,
    ) -> Option<SessionState> {
        if let Some(live) = self.pty.wrappers.get(session_id) {
            if !live.tx.is_closed() {
                return None;
            }
        }
        // Treat wrapper registration as a synthetic SessionStart so the state
        // machine produces the same observable behavior as hook-driven starts.
        let synthetic = HookEvent {
            event: "SessionStart".to_string(),
            session_id: session_id.to_string(),
            cwd: Some(cwd.to_string()),
            timestamp: None,
            payload: serde_json::Map::new(),
        };
        let state = self.ingest(synthetic);
        self.pty.wrappers.insert(session_id.to_string(), handle);
        self.pty
            .buffers
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(OutputBuffer::new(OUTPUT_BUFFER_CAP))));
        let (tx, _) = broadcast::channel(BYTE_BROADCAST_CAPACITY);
        self.pty.bytes_tx.insert(session_id.to_string(), tx);
        // Fresh child, unknown terminal state — a stale paste-mode reading from
        // a previous life of this session id must not gate (or ungate) sends.
        self.pty.paste_modes.remove(session_id);
        Some(state)
    }

    pub fn deregister_wrapper(&self, session_id: &str) {
        self.pty.release_io(session_id);
        let synthetic = HookEvent {
            event: "SessionEnd".to_string(),
            session_id: session_id.to_string(),
            cwd: None,
            timestamp: None,
            payload: serde_json::Map::new(),
        };
        let _ = self.ingest(synthetic);
        // Sweep the per-session auxiliary maps so they don't accrue a permanent
        // entry per session across spawn/stop churn (drop_pending_spawn does the
        // same). Done after the SessionEnd ingest so anything it touches (e.g.
        // the flush epoch) is cleared too. `states` is intentionally kept — the
        // session lingers as a resumable Stopped row.
        self.input_since.remove(session_id);
        self.flush_epochs.remove(session_id);
        self.client_input_at.remove(session_id);
        self.pty.paste_modes.remove(session_id);
        self.pty.term_sizes.remove(session_id);
    }

    /// Attach a PTY wrapper to an already-registered (managed) session so its
    /// terminal input (`POST /sessions/:id/input`) reaches the child and its
    /// output flows through `record_output` onto the byte stream. Used by hybrid
    /// agents (e.g. OpenCode `attach`) that pair a structured GUI adapter with a
    /// live TUI in a PTY — the GUI and Term are then two views of one session.
    /// The byte buffer + channel already exist from `register_managed`; this just
    /// adds the input wrapper (and is defensive about the buffer/channel).
    pub fn attach_pty(&self, session_id: &str, handle: WrapperHandle) {
        self.pty.wrappers.insert(session_id.to_string(), handle);
        self.pty.ensure_output(session_id);
    }

    pub fn wrapper(&self, session_id: &str) -> Option<WrapperHandle> {
        self.pty.wrappers.get(session_id).map(|h| h.clone())
    }

    /// Record the session's PTY size — called at spawn/register and on
    /// `/resize` so screen reconstruction uses the real grid. Every reporting
    /// path funnels through here, so this is the one place the grid is clamped
    /// to [`MAX_TERM_SIZE`] before anything allocates against it.
    pub fn note_term_size(&self, session_id: &str, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        let (max_cols, max_rows) = MAX_TERM_SIZE;
        self.pty.term_sizes.insert(
            session_id.to_string(),
            (cols.min(max_cols), rows.min(max_rows)),
        );
    }

    pub(crate) fn term_size(&self, session_id: &str) -> (u16, u16) {
        self.pty
            .term_sizes
            .get(session_id)
            .map(|s| *s)
            .unwrap_or(DEFAULT_TERM_SIZE)
    }

    /// The session's current permission mode as shown by its TUI footer,
    /// reconstructed from the output ring buffer. `None` when the session has
    /// no output buffer (no wrapper ever attached).
    pub async fn screen_permission_mode(&self, session_id: &str) -> Option<PermissionMode> {
        let bytes = self.output_snapshot(session_id).await?;
        let (cols, rows) = self.term_size(session_id);
        let mut parser = vt100::Parser::new(rows, cols, 0);
        parser.process(&bytes);
        Some(classify_screen(&parser.screen().contents()))
    }

    /// Wait for the footer's mode classification to move off `prev` after a
    /// Shift+Tab press. Polls the reconstructed screen every [`MODE_POLL_MS`]
    /// for up to [`MODE_CHANGE_TIMEOUT_MS`]; `None` = no observable change.
    pub(super) async fn await_mode_change(
        &self,
        session_id: &str,
        prev: PermissionMode,
    ) -> Option<PermissionMode> {
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(MODE_CHANGE_TIMEOUT_MS);
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(MODE_POLL_MS)).await;
            if let Some(mode) = self.screen_permission_mode(session_id).await {
                if mode != prev {
                    return Some(mode);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
        }
    }

    /// Switch a live PTY session's permission mode without a restart, the way
    /// a human would: press Shift+Tab (the TUI's mode cycle) and watch the
    /// footer marker until the target mode is showing. Every press is verified
    /// against the reconstructed screen, so the loop stops on the target,
    /// detects a full cycle without it (`Unavailable` — conveniently already
    /// back at the starting mode), and never sprays blind keystrokes
    /// (`Unverified` after one unacknowledged press).
    ///
    /// Only `Input`/`Responding` sessions are eligible: while a dialog is up
    /// (`Approval`/`Question`) Shift+Tab could act on the dialog instead.
    pub async fn set_permission_mode(
        &self,
        session_id: &str,
        target: PermissionMode,
    ) -> Result<PermissionMode, PermissionSwitchError> {
        if self.is_managed(session_id) {
            return Err(PermissionSwitchError::Managed);
        }
        let Some(mode) = self.states.get(session_id).map(|s| s.mode) else {
            return Err(PermissionSwitchError::NoSession);
        };
        if !matches!(mode, SessionMode::Input | SessionMode::Responding) {
            return Err(PermissionSwitchError::Busy(mode));
        }
        let Some(handle) = self.wrapper(session_id) else {
            return Err(PermissionSwitchError::NoWrapper);
        };
        let Some(start) = self.screen_permission_mode(session_id).await else {
            return Err(PermissionSwitchError::NoWrapper);
        };
        if start == target {
            return Ok(start);
        }
        let mut current = start;
        for _ in 0..MODE_MAX_PRESSES {
            if handle
                .tx
                .send(WrapperMessage::Input {
                    bytes: B64.encode(b"\x1b[Z"),
                })
                .is_err()
            {
                return Err(PermissionSwitchError::NoWrapper);
            }
            let Some(next) = self.await_mode_change(session_id, current).await else {
                return Err(PermissionSwitchError::Unverified(current));
            };
            current = next;
            if current == target {
                return Ok(current);
            }
            if current == start {
                return Err(PermissionSwitchError::Unavailable(current));
            }
        }
        Err(PermissionSwitchError::Unavailable(current))
    }

    pub async fn record_output(&self, session_id: &str, chunk: &[u8]) {
        self.note_sign(session_id);
        // Track the child's bracketed-paste state. When the TUI (re-)enables
        // paste mode — the strongest available signal that its composer is
        // mounted and accepting input — release any messages held behind the
        // paste-mode gate in `schedule_pending_flush`.
        let toggled_on = {
            let mut tracker = self
                .pty
                .paste_modes
                .entry(session_id.to_string())
                .or_default();
            tracker.scan(chunk) == Some(true)
        };
        if toggled_on && self.states.get(session_id).map(|s| s.mode) == Some(SessionMode::Input) {
            self.schedule_pending_flush(session_id);
        }
        // Hold the buffer lock across both the ring-buffer push and the
        // broadcast send so a concurrent snapshot_and_subscribe can't see a
        // chunk in the snapshot *and* receive it again via the broadcast.
        let Some(buf) = self.pty.buffers.get(session_id).map(|e| e.clone()) else {
            return;
        };
        let tx = self.pty.bytes_tx.get(session_id).map(|e| e.clone());
        let mut guard = buf.lock().await;
        guard.push(chunk);
        if let Some(tx) = tx {
            let _ = tx.send(chunk.to_vec());
        }
    }

    /// Codex output may have waited on the buffer mutex while superseded. Lock
    /// the buffer first, then check ownership and publish synchronously. No
    /// generation transaction waits on this async mutex (registration only
    /// installs buffer Arcs), so this introduces no reverse blocking edge.
    pub(crate) async fn record_output_owned(
        &self,
        session_id: &str,
        chunk: &[u8],
        generation: u64,
    ) {
        self.note_sign(session_id);
        let Some(buf) = self.pty.buffers.get(session_id).map(|e| e.clone()) else {
            return;
        };
        let mut buffer = buf.lock().await;
        self.with_generation(session_id, generation, || {
            if self
                .get(session_id)
                .is_none_or(|s| s.mode == SessionMode::Stopped)
            {
                return;
            }
            let toggled_on = {
                let mut tracker = self
                    .pty
                    .paste_modes
                    .entry(session_id.to_string())
                    .or_default();
                tracker.scan(chunk) == Some(true)
            };
            if toggled_on && self.states.get(session_id).map(|s| s.mode) == Some(SessionMode::Input)
            {
                self.schedule_pending_flush(session_id);
            }
            buffer.push(chunk);
            if let Some(tx) = self.pty.bytes_tx.get(session_id) {
                let _ = tx.send(chunk.to_vec());
            }
        });
    }

    pub async fn output_snapshot(&self, session_id: &str) -> Option<Vec<u8>> {
        let buf = self.pty.buffers.get(session_id).map(|e| e.clone())?;
        let snapshot = buf.lock().await.snapshot();
        Some(snapshot)
    }

    pub fn subscribe_bytes(&self, session_id: &str) -> Option<broadcast::Receiver<Vec<u8>>> {
        self.pty.bytes_tx.get(session_id).map(|e| e.subscribe())
    }

    /// How many read along what the session's terminal says.
    pub fn byte_readers(&self, session_id: &str) -> usize {
        let tx = self.pty.bytes_tx.get(session_id);
        tx.map_or(0, |tx| tx.receiver_count())
    }

    /// Atomically take a snapshot of the ring buffer and subscribe to live
    /// bytes. The buffer mutex is held across both operations, and
    /// `record_output` holds the same mutex across its push+broadcast, so the
    /// returned snapshot and receiver are gap-free and duplicate-free: any
    /// chunk written before this call is in the snapshot only; any chunk
    /// written after is delivered via the receiver only.
    pub async fn snapshot_and_subscribe(
        &self,
        session_id: &str,
    ) -> Option<(Vec<u8>, broadcast::Receiver<Vec<u8>>)> {
        let buf = self.pty.buffers.get(session_id).map(|e| e.clone())?;
        let tx = self.pty.bytes_tx.get(session_id).map(|e| e.clone())?;
        let guard = buf.lock().await;
        let snapshot = guard.snapshot();
        let rx = tx.subscribe();
        drop(guard);
        Some((snapshot, rx))
    }
}
