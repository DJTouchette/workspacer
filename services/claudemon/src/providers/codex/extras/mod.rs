//! Codex app-server extras beside the chat loop in `codex.rs`: background
//! terminals, plan (collaboration) mode, review, thread goals, thread naming
//! and Windows sandbox readiness.
//!
//! Kept out of `codex.rs` on purpose: the chat driver's turn/approval state
//! machine does not depend on any of this, and none of it may stall it. The
//! driver hands every ws message to [`Extras::intercept`] (our own responses,
//! consumed) and [`Extras::observe`] (everything else, read-only for the chat
//! path), and routes the session's [`CodexControl`] / task-stop channels here.
//!
//! Every request this module sends uses a STRING id (`wks-extras-<n>`), so it
//! can never collide with the driver's numeric turn ids, and every one is
//! optional: an error — a build without the method (real Codex answers
//! `-32600 "Invalid request: unknown variant …"`; `-32601` is the JSON-RPC
//! spelling), or "requires experimentalApi capability" without the opt-in —
//! only marks that feature
//! unavailable (or answers the caller with the reason). Nothing here waits on
//! a reply inside the driver loop.
//!
//! Experimental pieces (`thread/backgroundTerminals/*`,
//! `collaborationMode/list`, `turn/start.collaborationMode`) are used only
//! when the session was spawned with the `codex.experimentalApi` opt-in,
//! which is also what makes the driver send `capabilities.experimentalApi`
//! on `initialize`.

mod terminals;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use crate::providers::AgentUpdate;
use crate::session::codex_access::LiveCodexAccess;
use crate::session::codex_controls::{
    CodexControl, CodexGoal, CodexOp, CollaborationShared, WindowsSandboxStatus,
};
use crate::session::store::ManagedTaskStop;
use crate::session::{ConversationStore, SessionStore};

/// Prefix of every request id this module mints.
const ID_PREFIX: &str = "wks-extras-";
/// Longest Codex error text relayed to a caller (Codex's own refusal of an
/// unknown method lists every method it knows — kilobytes).
const MAX_ERROR_TEXT: usize = 300;

/// Pure additions to `codex::translate`: review-mode items and Codex's
/// proposed plan (`plan` items, plan collaboration mode).
pub(super) fn translate(method: &str, params: &Value) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    let Some(item) = params.get("item") else {
        return out;
    };
    let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
    let text = |key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    match (method, ty) {
        ("item/started", "enteredReviewMode") => {
            let what = text("review").unwrap_or("the current changes");
            out.push(AgentUpdate::Notice(format!("Codex review started: {what}")));
        }
        // `exitedReviewMode` arrives as started+completed; the completed one
        // carries the final review — Codex's overall explanation plus one
        // bullet per finding, already rendered as plain text.
        ("item/completed", "exitedReviewMode") => {
            out.push(AgentUpdate::Notice("Codex review finished".into()));
            if let Some(review) = text("review") {
                out.push(AgentUpdate::AssistantText(review.to_string()));
            }
        }
        // The completed plan item is authoritative (its deltas may not
        // concatenate to it), so only it is rendered.
        ("item/completed", "plan") => {
            if let Some(plan) = text("text") {
                out.push(AgentUpdate::AssistantText(format!(
                    "\n\n**Proposed plan**\n\n{plan}"
                )));
            }
        }
        _ => {}
    }
    out
}

/// Stamp `collaborationMode` on a `turn/start` when plan mode is (or was)
/// selected. Never sends anything for a session that never chose plan mode,
/// so a session without the opt-in keeps Codex's own defaults untouched.
pub(super) fn stamp_turn(params: &mut Value, collaboration: Option<&CollaborationShared>) {
    let Some(c) = collaboration.filter(|c| c.is_available()) else {
        return;
    };
    let plan = c.is_plan();
    if !plan && !c.engaged.load(Ordering::Relaxed) {
        return;
    }
    // `settings.model` is required by Codex; without it the turn would be
    // refused, so the mode is skipped (and logged) instead.
    let Some(model) = c.model.lock().unwrap().clone() else {
        tracing::warn!(
            "codex plan mode: no model known for the thread; turn sent without collaborationMode"
        );
        return;
    };
    let current = c.effort.lock().unwrap().clone().map(Value::String);
    let effort = if plan {
        c.plan_effort.lock().unwrap().clone().or(current)
    } else {
        current
    };
    params["collaborationMode"] = json!({
        "mode": if plan { "plan" } else { "default" },
        "settings": {
            "model": model,
            "reasoning_effort": effort.unwrap_or(Value::Null),
            // null = Codex's built-in instructions for the selected mode.
            "developer_instructions": Value::Null,
        }
    });
    if plan {
        c.engaged.store(true, Ordering::Relaxed);
    }
}

/// What one of our in-flight requests was for.
enum Inflight {
    Control {
        method: &'static str,
        op: CodexOp,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    TaskStop {
        task_id: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    GoalGet,
    GoalHold,
    ExtraFolders,
    CollaborationList,
    Readiness,
    TerminalsList,
}

/// A unified-exec process Codex started for this thread. It becomes a row
/// in the session's background-task list once it is proven to be
/// backgrounded: still running when its turn ends, written to with
/// `write_stdin` (`terminalInteraction`), or listed by
/// `thread/backgroundTerminals/list`.
struct Terminal {
    item_id: String,
    process_id: String,
    command: String,
    task_id: String,
    promoted: bool,
    /// Output seen before promotion, flushed into the log when promoted.
    buffered: String,
    log: Option<PathBuf>,
    logged: u64,
}

pub(super) struct Extras {
    session_id: String,
    cwd: String,
    experimental: bool,
    windows: bool,
    next_id: u64,
    inflight: HashMap<String, Inflight>,
    collaboration: Arc<CollaborationShared>,
    /// Terminals by Codex item id.
    terminals: HashMap<String, Terminal>,
    goal_requested: bool,
    goal_active: bool,
    headless: bool,
    /// This session's own log directory (see `codex_terminal_logs`); `None`
    /// when the platform names no local data dir (logs are then not kept).
    log_root: Option<PathBuf>,
    /// Bytes written to this session's logs, against [`MAX_SESSION_LOGS`].
    logged_total: u64,
    /// The live access level: a session with full access does not run in Codex's
    /// Windows sandbox, so its readiness is not news.
    access: Option<Arc<LiveCodexAccess>>,
    /// The Windows sandbox notice was posted (at most once per session).
    sandbox_noticed: bool,
    /// The bootstrap `thread/start` (id 101) result was taken.
    started_seen: bool,
    /// The world-writable warning was posted (at most once per session).
    writable_noticed: bool,
}

impl Drop for Extras {
    /// The driver is ending: its background terminals died with its
    /// app-server, and their logs go with them.
    fn drop(&mut self) {
        if let Some(dir) = &self.log_root {
            crate::providers::codex_terminal_logs::remove_session(dir);
        }
    }
}

/// The JSON-RPC error's text, worded for a person.
fn rpc_error(method: &str, err: &Value) -> String {
    let code = err.get("code").and_then(Value::as_i64);
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unknown error");
    let lower = message.to_ascii_lowercase();
    // Real Codex answers a method it does not know with -32600 "Invalid
    // request: unknown variant `X`, expected one of …" (its whole method
    // list); -32601 / "method not found" is the JSON-RPC spelling.
    if code == Some(-32601)
        || lower.contains("method not found")
        || lower.contains("unknown variant")
    {
        format!("this Codex build does not support {method}")
    } else if message.contains("experimentalApi") {
        format!("{method} needs the codex.experimentalApi opt-in")
    } else {
        let mut end = message.len().min(MAX_ERROR_TEXT);
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        let ellipsis = if end < message.len() { "…" } else { "" };
        format!("{method} failed: {}{ellipsis}", &message[..end])
    }
}

fn now_ms() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64 / 1_000_000
}

impl Extras {
    pub(super) fn new(
        session_id: &str,
        cwd: &str,
        experimental: bool,
        collaboration: Arc<CollaborationShared>,
    ) -> Self {
        Self {
            session_id: session_id.to_string(),
            cwd: cwd.to_string(),
            experimental,
            windows: cfg!(windows),
            next_id: 0,
            inflight: HashMap::new(),
            collaboration,
            terminals: HashMap::new(),
            goal_requested: false,
            goal_active: false,
            headless: false,
            log_root: crate::providers::codex_terminal_logs::root()
                .map(|root| root.join(session_id)),
            logged_total: 0,
            access: None,
            sandbox_noticed: false,
            started_seen: false,
            writable_noticed: false,
        }
    }

    /// Share the session's live access level (registered after `new`).
    /// `headless`: this client's turns carry the level, not a terminal's.
    pub(super) fn watch_access(&mut self, access: Arc<LiveCodexAccess>, headless: bool) {
        self.access = Some(access);
        self.headless = headless;
    }

    /// Whether a turn this client does not start itself (a review, a goal's
    /// next step) would run at a higher level than the session's.
    fn thread_has_more(&self) -> bool {
        self.headless
            && self
                .access
                .as_ref()
                .is_some_and(|access| access.thread_has_more())
    }

    fn own_folder_only(&self) -> bool {
        self.access
            .as_ref()
            .is_some_and(|access| access.get() == workspacer_kernel::CodexAccess::Workspace)
    }

    /// A thread keeps the extra folders of the user's own configuration when
    /// it is switched to own folder only: codex has no request that takes them
    /// back. Say so if there are any.
    pub(super) fn check_extra_folders(&mut self, out_tx: &mpsc::UnboundedSender<Value>) {
        if self.headless && self.own_folder_only() {
            let params = json!({ "cwd": self.cwd });
            self.send(out_tx, "config/read", params, Inflight::ExtraFolders);
        }
    }

    /// Pause an active goal that would go on at a level taken away.
    pub(super) fn hold_goal(
        &mut self,
        conv: &ConversationStore,
        out_tx: &mpsc::UnboundedSender<Value>,
        thread_id: Option<&str>,
    ) {
        if !self.goal_active || !self.thread_has_more() {
            return;
        }
        let Some(tid) = thread_id else { return };
        // Until codex says it is active again.
        self.goal_active = false;
        self.send(
            out_tx,
            "thread/goal/set",
            json!({ "threadId": tid, "status": "paused" }),
            Inflight::GoalHold,
        );
        self.notice(
            conv,
            "The goal is paused: it would have gone on with the access this session had before. \
             The new access applies from your next message; resume the goal after that."
                .into(),
        );
    }

    fn bypassed(&self) -> bool {
        self.access
            .as_ref()
            .is_some_and(|access| access.get() == workspacer_kernel::CodexAccess::Full)
    }

    #[cfg(test)]
    pub(super) fn with_platform(mut self, windows: bool, log_root: PathBuf) -> Self {
        self.windows = windows;
        self.log_root = Some(log_root);
        self
    }

    /// `initialize.params.capabilities`, when the opt-in asks for it.
    pub(super) fn initialize_capabilities(&self) -> Option<Value> {
        self.experimental
            .then(|| json!({ "experimentalApi": true }))
    }

    fn send(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        method: &str,
        params: Value,
        purpose: Inflight,
    ) {
        self.next_id += 1;
        let id = format!("{ID_PREFIX}{}", self.next_id);
        self.inflight.insert(id.clone(), purpose);
        let mut request = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if !params.is_null() {
            request["params"] = params;
        }
        let _ = out_tx.send(request);
    }

    /// Requests that need no thread, sent right behind `initialize`.
    pub(super) fn startup(&mut self, out_tx: &mpsc::UnboundedSender<Value>) {
        if self.windows {
            self.send(
                out_tx,
                "windowsSandbox/readiness",
                Value::Null,
                Inflight::Readiness,
            );
        }
        // Without the opt-in plan mode stays unavailable and the snapshot
        // says nothing, rather than advertise a toggle that cannot work.
        if self.experimental {
            self.send(
                out_tx,
                "collaborationMode/list",
                json!({}),
                Inflight::CollaborationList,
            );
        }
    }

    fn ours(params: &Value, thread_id: Option<&str>) -> bool {
        match (params.get("threadId").and_then(Value::as_str), thread_id) {
            (Some(theirs), Some(ours)) => theirs == ours,
            _ => true,
        }
    }

    fn notice(&self, conv: &ConversationStore, text: String) {
        if let Some(item) = crate::providers::conversation_item(&AgentUpdate::Notice(text)) {
            conv.push(&self.session_id, vec![item]);
        }
    }

    /// Consume a response to one of OUR requests. Returns false for
    /// everything else, which the chat driver handles as before.
    pub(super) fn intercept(
        &mut self,
        value: &Value,
        store: &SessionStore,
        conv: &ConversationStore,
        out_tx: &mpsc::UnboundedSender<Value>,
        thread_id: Option<&str>,
    ) -> bool {
        if value.get("method").is_some() {
            return false;
        }
        let Some(id) = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| id.starts_with(ID_PREFIX))
        else {
            return false;
        };
        let Some(purpose) = self.inflight.remove(id) else {
            return true;
        };
        let result = match (value.get("error"), value.get("result")) {
            (Some(err), _) => Err(err.clone()),
            (None, Some(result)) => Ok(result.clone()),
            (None, None) => Ok(Value::Null),
        };
        match purpose {
            Inflight::Control { method, op, reply } => {
                let outcome = match result {
                    Err(err) => Err(rpc_error(method, &err)),
                    Ok(result) => {
                        self.applied(&op, &result, store);
                        Ok(result)
                    }
                };
                let _ = reply.send(outcome);
            }
            Inflight::TaskStop { task_id, reply } => {
                let outcome =
                    match result {
                        Err(err) => Err(rpc_error("thread/backgroundTerminals/terminate", &err)),
                        Ok(result)
                            if result.get("terminated").and_then(Value::as_bool) == Some(false) =>
                        {
                            Err("Codex reports no running terminal by that id".to_string())
                        }
                        Ok(_) => {
                            let now = now_ms();
                            store.update_managed_background_tasks(&self.session_id, |tasks| {
                                match tasks.iter_mut().find(|t| t.id == task_id && t.is_running()) {
                                    Some(task) => {
                                        task.status = "stopped".into();
                                        task.ended_at = Some(now);
                                        true
                                    }
                                    None => false,
                                }
                            });
                            Ok(())
                        }
                    };
                let _ = reply.send(outcome);
            }
            Inflight::GoalGet => match result {
                Ok(result) => {
                    let goal = result.get("goal").and_then(CodexGoal::from_wire);
                    self.set_goal(store, goal);
                    self.hold_goal(conv, out_tx, thread_id);
                }
                Err(err) => tracing::debug!(session = %self.session_id, error = %err,
                    "codex thread/goal/get unavailable — no goal on the snapshot"),
            },
            Inflight::ExtraFolders => {
                let extra = result
                    .ok()
                    .and_then(|result| {
                        let set =
                            result.pointer("/config/sandbox_workspace_write/writable_roots")?;
                        let set = set.as_array()?.iter().filter_map(Value::as_str);
                        Some(set.collect::<Vec<_>>().join(", "))
                    })
                    .filter(|extra| !extra.is_empty() && self.own_folder_only());
                if let Some(extra) = extra {
                    self.notice(
                        conv,
                        format!(
                            "Your Codex configuration also lets this session change files in {extra}. \
                             A session started or forked at Own folder only leaves that out."
                        ),
                    );
                }
            }
            Inflight::GoalHold => {
                if let Err(err) = result {
                    tracing::warn!(session = %self.session_id, error = %err, "codex goal pause refused");
                    self.notice(
                        conv,
                        "Codex did not pause the goal. Stop the agent to end its turns at the earlier access."
                            .into(),
                    );
                }
            }
            Inflight::CollaborationList => match result {
                Ok(result) => self.collaboration_listed(&result, store),
                Err(err) => tracing::info!(session = %self.session_id, error = %err,
                    "codex collaborationMode/list unavailable — plan mode off for this session"),
            },
            Inflight::Readiness => match result {
                Ok(result) => self.readiness(&result, store, conv),
                Err(err) => tracing::debug!(session = %self.session_id, error = %err,
                    "codex windowsSandbox/readiness unavailable"),
            },
            Inflight::TerminalsList => match result {
                Ok(result) => self.terminals_listed(&result, store, out_tx, thread_id),
                Err(err) => tracing::debug!(session = %self.session_id, error = %err,
                    "codex thread/backgroundTerminals/list unavailable"),
            },
        }
        true
    }

    /// Reflect a successful control on the snapshot at once, so a client
    /// that issued it sees the change without waiting for the notification.
    fn applied(&mut self, op: &CodexOp, result: &Value, store: &SessionStore) {
        match op {
            CodexOp::SetGoal { .. } => {
                if let Some(goal) = result.get("goal").and_then(CodexGoal::from_wire) {
                    self.set_goal(store, Some(goal));
                }
            }
            CodexOp::ClearGoal => self.set_goal(store, None),
            CodexOp::SetThreadName { name } => self.set_thread_name(store, Some(name.clone())),
            CodexOp::WindowsSandboxSetup { .. } => {
                if result.get("started").and_then(Value::as_bool) != Some(false) {
                    store.set_windows_sandbox(
                        &self.session_id,
                        Some(WindowsSandboxStatus {
                            ready: false,
                            status: "settingUp".into(),
                            detail: None,
                        }),
                    );
                }
            }
            CodexOp::Review { .. } => {}
        }
    }

    fn set_goal(&mut self, store: &SessionStore, goal: Option<CodexGoal>) {
        self.goal_active = goal.as_ref().is_some_and(|goal| goal.status == "active");
        store.set_goal(&self.session_id, goal);
    }

    fn set_thread_name(&self, store: &SessionStore, name: Option<String>) {
        let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        store.set_thread_name(&self.session_id, name);
    }

    fn collaboration_listed(&mut self, result: &Value, store: &SessionStore) {
        let presets = result
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(plan) = presets
            .iter()
            .find(|p| p.get("mode").and_then(Value::as_str) == Some("plan"))
        else {
            tracing::info!(session = %self.session_id, "codex offers no plan collaboration mode");
            return;
        };
        if let Some(effort) = plan.get("reasoning_effort") {
            *self.collaboration.plan_effort.lock().unwrap() = Some(effort.clone());
        }
        self.collaboration.available.store(true, Ordering::Relaxed);
        let mode = if self.collaboration.is_plan() {
            "plan"
        } else {
            "default"
        };
        store.offer_collaboration_mode(&self.session_id, mode);
    }

    fn readiness(&mut self, result: &Value, store: &SessionStore, conv: &ConversationStore) {
        let status = result
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let ready = status == "ready";
        let previous = store
            .get(&self.session_id)
            .and_then(|s| s.windows_sandbox)
            .map(|w| w.ready);
        store.record_windows_sandbox_readiness(&self.session_id, ready, status.clone());
        // Only a session that really runs in Codex's Windows sandbox (not
        // bypassed) hears about it, and only once.
        if !ready && previous != Some(false) && !self.bypassed() && !self.sandbox_noticed {
            self.sandbox_noticed = true;
            let what = match status.as_str() {
                "notConfigured" => "is not set up",
                "updateRequired" => "needs an update",
                _ => "is not ready",
            };
            self.notice(
                conv,
                format!(
                    "Codex's Windows sandbox {what} ({status}). Sandboxed commands may fail until setup runs — start Windows sandbox setup for this session."
                ),
            );
        } else if ready && previous == Some(false) {
            self.notice(conv, "Codex's Windows sandbox is ready.".into());
        }
    }

    /// Read-only pass over every ws message (after the chat driver).
    pub(super) fn observe(
        &mut self,
        value: &Value,
        store: &SessionStore,
        conv: &ConversationStore,
        out_tx: &mpsc::UnboundedSender<Value>,
        thread_id: Option<&str>,
        subscribed: bool,
    ) {
        // Once we hold the thread, fetch its goal (once per driver life).
        if subscribed && !self.goal_requested {
            if let Some(tid) = thread_id {
                self.goal_requested = true;
                self.send(
                    out_tx,
                    "thread/goal/get",
                    json!({ "threadId": tid }),
                    Inflight::GoalGet,
                );
            }
        }
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            // Our thread/start (101) / thread/resume (2) result carries the
            // thread's name, model and effort.
            // Id 101 is the bootstrap thread/start only once: a user turn's
            // ever-climbing id can reach it later, so it is taken at most
            // once and only when it carries a thread (like codex.rs's
            // `thread_id.is_none()` guard). Turn ids start at 3, so id 2 is
            // always a thread/resume.
            if let Some(result) = value.get("result").filter(|r| r.get("thread").is_some()) {
                match value.get("id").and_then(Value::as_u64) {
                    Some(2) => self.thread_result(result, store),
                    Some(101) if !self.started_seen => {
                        self.started_seen = true;
                        self.thread_result(result, store);
                    }
                    _ => {}
                }
            }
            return;
        };
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        if !Self::ours(&params, thread_id) {
            return;
        }
        match method {
            "thread/name/updated" => {
                let name = params
                    .get("threadName")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.set_thread_name(store, name);
            }
            "thread/goal/updated" => {
                if let Some(goal) = params.get("goal").and_then(CodexGoal::from_wire) {
                    self.set_goal(store, Some(goal));
                    self.hold_goal(conv, out_tx, thread_id);
                }
            }
            "thread/goal/cleared" => self.set_goal(store, None),
            "thread/settings/updated" => {
                let settings = params.get("threadSettings").unwrap_or(&Value::Null);
                if let Some(model) = settings.get("model").and_then(Value::as_str) {
                    *self.collaboration.model.lock().unwrap() = Some(model.to_string());
                }
                if let Some(effort) = settings.get("effort").and_then(Value::as_str) {
                    *self.collaboration.effort.lock().unwrap() = Some(effort.to_string());
                }
                // The thread's own collaboration mode — ours, or one the TUI
                // switched — is the truth the next turn starts from.
                self.remote_mode(settings.get("collaborationMode"), store);
            }
            "windows/worldWritableWarning" => self.world_writable(&params, store, conv),
            "windowsSandbox/setupCompleted" => self.setup_completed(&params, store, conv, out_tx),
            "item/started" => self.item_started(&params, store),
            "item/completed" => self.item_completed(&params, store),
            "item/commandExecution/outputDelta" => self.output_delta(&params),
            "item/commandExecution/terminalInteraction" => {
                let item = params.get("itemId").and_then(Value::as_str).unwrap_or("");
                let process = params.get("processId").and_then(Value::as_str);
                let key = self
                    .terminals
                    .values()
                    .find(|t| t.item_id == item || Some(t.process_id.as_str()) == process)
                    .map(|t| t.item_id.clone());
                if let Some(key) = key {
                    self.promote(&key, store);
                }
            }
            // A process still running when its turn is over IS a background
            // terminal. With the opt-in, Codex's own list reconciles the rest.
            "turn/completed" => {
                let running: Vec<String> = self
                    .terminals
                    .values()
                    .filter(|t| !t.promoted)
                    .map(|t| t.item_id.clone())
                    .collect();
                for key in running {
                    self.promote(&key, store);
                }
                if self.experimental {
                    if let Some(tid) = thread_id {
                        self.send(
                            out_tx,
                            "thread/backgroundTerminals/list",
                            json!({ "threadId": tid }),
                            Inflight::TerminalsList,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// Fold a collaboration mode Codex reports for the thread (a resume
    /// restores the persisted one; `thread/settings/updated` carries it on
    /// every change) into the plan-mode state, so a thread already in plan
    /// mode stays in it — and leaving it is sent explicitly.
    fn remote_mode(&mut self, mode: Option<&Value>, store: &SessionStore) {
        let Some(kind) = mode.and_then(|m| m.get("mode")).and_then(Value::as_str) else {
            return;
        };
        let plan = kind == "plan";
        self.collaboration.set_plan(plan);
        // The thread already holds this mode: plan → later non-plan turns must
        // say "default"; default → nothing needs saying.
        self.collaboration.engaged.store(plan, Ordering::Relaxed);
        if let Some(effort) = mode
            .and_then(|m| m.pointer("/settings/reasoning_effort"))
            .and_then(Value::as_str)
        {
            if plan {
                *self.collaboration.plan_effort.lock().unwrap() = Some(json!(effort));
            }
        }
        // Without the opt-in the toggle is unavailable: only a thread that
        // really is in plan mode (switched in the TUI) is worth showing.
        let label = match (plan, self.collaboration.is_available()) {
            (true, _) => Some("plan"),
            (false, true) => Some("default"),
            (false, false) => None,
        };
        store.set_collaboration_mode(&self.session_id, label);
    }

    fn thread_result(&mut self, result: &Value, store: &SessionStore) {
        let mode = result
            .get("collaborationMode")
            .or_else(|| result.pointer("/thread/collaborationMode"))
            .or_else(|| result.pointer("/threadSettings/collaborationMode"))
            .cloned();
        self.remote_mode(mode.as_ref(), store);
        if let Some(model) = result.get("model").and_then(Value::as_str) {
            *self.collaboration.model.lock().unwrap() = Some(model.to_string());
        }
        if let Some(effort) = result.get("reasoningEffort").and_then(Value::as_str) {
            *self.collaboration.effort.lock().unwrap() = Some(effort.to_string());
        }
        if let Some(name) = result
            .get("thread")
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str)
        {
            self.set_thread_name(store, Some(name.to_string()));
        }
    }

    fn world_writable(&mut self, params: &Value, store: &SessionStore, conv: &ConversationStore) {
        let paths: Vec<&str> = params
            .get("samplePaths")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(5)
            .collect();
        let extra = params
            .get("extraCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let detail = if params.get("failedScan").and_then(Value::as_bool) == Some(true) {
            "Codex could not finish scanning for world-writable folders".to_string()
        } else {
            let mut d = format!(
                "world-writable folders the sandbox cannot protect: {}",
                paths.join(", ")
            );
            if extra > 0 {
                d.push_str(&format!(" (+{extra} more)"));
            }
            d
        };
        store.record_windows_sandbox_warning(&self.session_id, detail.clone());
        if !self.bypassed() && !self.writable_noticed {
            self.writable_noticed = true;
            self.notice(conv, format!("Windows sandbox warning: {detail}."));
        }
    }

    fn setup_completed(
        &mut self,
        params: &Value,
        store: &SessionStore,
        conv: &ConversationStore,
        out_tx: &mpsc::UnboundedSender<Value>,
    ) {
        if params.get("success").and_then(Value::as_bool) == Some(true) {
            // Codex's word on readiness, not ours.
            self.send(
                out_tx,
                "windowsSandbox/readiness",
                Value::Null,
                Inflight::Readiness,
            );
            return;
        }
        let error = params
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("setup did not complete")
            .to_string();
        store.set_windows_sandbox(
            &self.session_id,
            Some(WindowsSandboxStatus {
                ready: false,
                status: "setupFailed".into(),
                detail: Some(error.clone()),
            }),
        );
        self.notice(
            conv,
            format!("Codex's Windows sandbox setup failed: {error}"),
        );
    }

    /// `sessions.taskStop` for a Codex terminal.
    pub(super) fn stop_task(
        &mut self,
        stop: ManagedTaskStop,
        out_tx: &mpsc::UnboundedSender<Value>,
        thread_id: Option<&str>,
    ) {
        let Some(t) = self.terminals.values().find(|t| t.task_id == stop.task_id) else {
            let _ = stop
                .reply
                .send(Err("Codex has no running terminal by that id".into()));
            return;
        };
        if !self.experimental {
            let _ = stop.reply.send(Err(
                "stopping a Codex background terminal needs the codex.experimentalApi opt-in (thread/backgroundTerminals/terminate is experimental)".into(),
            ));
            return;
        }
        let Some(tid) = thread_id else {
            let _ = stop
                .reply
                .send(Err("the Codex thread is not joined yet".into()));
            return;
        };
        let params = json!({ "threadId": tid, "processId": t.process_id });
        self.send(
            out_tx,
            "thread/backgroundTerminals/terminate",
            params,
            Inflight::TaskStop {
                task_id: stop.task_id,
                reply: stop.reply,
            },
        );
    }

    /// One `CodexControl` from the HTTP API.
    pub(super) fn control(
        &mut self,
        control: CodexControl,
        out_tx: &mpsc::UnboundedSender<Value>,
        thread_id: Option<&str>,
    ) {
        let CodexControl { op, reply } = control;
        if let CodexOp::WindowsSandboxSetup { mode } = &op {
            if !self.windows {
                let _ = reply.send(Err(
                    "Windows sandbox setup applies only to Codex running on Windows".into(),
                ));
                return;
            }
            let params = json!({ "mode": mode, "cwd": self.cwd });
            self.send(
                out_tx,
                "windowsSandbox/setupStart",
                params,
                Inflight::Control {
                    method: "windowsSandbox/setupStart",
                    op,
                    reply,
                },
            );
            return;
        }
        let Some(tid) = thread_id else {
            let _ = reply.send(Err("the Codex thread is not joined yet".into()));
            return;
        };
        let starts_turns = match &op {
            CodexOp::Review { .. } => true,
            CodexOp::SetGoal { status, .. } => {
                status.as_deref().is_none_or(|status| status == "active")
            }
            _ => false,
        };
        if starts_turns && self.thread_has_more() {
            let _ = reply.send(Err(
                "the access chosen for this session applies from your next message, and this would run at the earlier one: send a message first".into(),
            ));
            return;
        }
        let (method, params) = match &op {
            CodexOp::Review { target, delivery } => {
                let mut p = json!({ "threadId": tid, "target": target });
                if let Some(d) = delivery {
                    p["delivery"] = json!(d);
                }
                ("review/start", p)
            }
            CodexOp::SetGoal {
                objective,
                status,
                token_budget,
            } => {
                let mut p = json!({ "threadId": tid });
                if let Some(o) = objective {
                    p["objective"] = json!(o);
                }
                if let Some(s) = status {
                    p["status"] = json!(s);
                }
                if let Some(b) = token_budget {
                    p["tokenBudget"] = json!(b);
                }
                ("thread/goal/set", p)
            }
            CodexOp::ClearGoal => ("thread/goal/clear", json!({ "threadId": tid })),
            CodexOp::SetThreadName { name } => {
                ("thread/name/set", json!({ "threadId": tid, "name": name }))
            }
            CodexOp::WindowsSandboxSetup { .. } => unreachable!("handled above"),
        };
        self.send(
            out_tx,
            method,
            params,
            Inflight::Control { method, op, reply },
        );
    }
}

/// Seed the shared plan-mode state with the spawn's model and effort.
pub(super) fn collaboration_seed(
    model: Option<&str>,
    effort: Option<&str>,
) -> Arc<CollaborationShared> {
    let shared = CollaborationShared::default();
    *shared.model.lock().unwrap() = model.map(str::to_owned);
    *shared.effort.lock().unwrap() = effort.map(str::to_owned);
    Arc::new(shared)
}

#[cfg(test)]
mod tests;

/// End to end through `codex::run_session` against a scripted stand-in
/// app-server: the extras ride the real driver loop, and a server that knows
/// none of their methods (answering the way real Codex does) leaves the chat
/// path untouched.
#[cfg(all(test, unix))]
mod driver_tests;

/// Plan-mode state that outlives a driver, error hygiene, notice noise and
/// log lifetime.
#[cfg(test)]
mod lifetime_tests;
