//! Codex background terminals: unified-exec processes promoted into the
//! session's background-task list, with their output kept in a bounded log.

use std::path::PathBuf;

use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::session::background_tasks::{self as bg, BackgroundTask};
use crate::session::SessionStore;

use super::{now_ms, Extras, Inflight, Terminal};

/// Bytes of a not-yet-backgrounded terminal's output kept in memory.
const MAX_BUFFERED: usize = 256 * 1024;
/// Bytes one background terminal's log may grow to on disk.
const MAX_LOG: u64 = 8 * 1024 * 1024;
/// Bytes all of one session's terminal logs may grow to together.
pub(super) const MAX_SESSION_LOGS: u64 = 32 * 1024 * 1024;
/// Task type the background-task list shows for a Codex terminal — the same
/// kind as a Claude background shell, so clients render it the same way.
const TERMINAL_TASK_TYPE: &str = "local_bash";

/// A background-task id for a Codex terminal: `codex-<processId>` when that
/// is a plain id, else derived from the item id.
pub(super) fn terminal_task_id(process_id: &str, item_id: &str) -> String {
    let candidate = format!("codex-{process_id}");
    if bg::valid_task_id(&candidate) {
        return candidate;
    }
    let clean: String = item_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(50)
        .collect();
    format!(
        "codex-{}",
        if clean.is_empty() { "terminal" } else { &clean }
    )
}

impl Extras {
    // ── background terminals ────────────────────────────────────────────

    pub(super) fn item_started(&mut self, params: &Value, store: &SessionStore) {
        let Some(item) = params.get("item") else {
            return;
        };
        if item.get("type").and_then(Value::as_str) != Some("commandExecution") {
            return;
        }
        let source = item.get("source").and_then(Value::as_str).unwrap_or("");
        let (Some(id), Some(process)) = (
            item.get("id").and_then(Value::as_str),
            item.get("processId").and_then(Value::as_str),
        ) else {
            return;
        };
        // A `write_stdin` poll is its own item naming an existing process:
        // that process is being driven in the background.
        if source == "unifiedExecInteraction" {
            let key = self
                .terminals
                .values()
                .find(|t| t.process_id == process)
                .map(|t| t.item_id.clone());
            if let Some(key) = key {
                self.promote(&key, store);
            }
            return;
        }
        if !source.is_empty() && source != "unifiedExecStartup" {
            return;
        }
        self.terminals.insert(
            id.to_string(),
            Terminal {
                item_id: id.to_string(),
                process_id: process.to_string(),
                command: item
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                task_id: terminal_task_id(process, id),
                promoted: false,
                buffered: String::new(),
                log: None,
                logged: 0,
            },
        );
    }

    pub(super) fn output_delta(&mut self, params: &Value) {
        let (Some(item), Some(delta)) = (
            params.get("itemId").and_then(Value::as_str),
            params.get("delta").and_then(Value::as_str),
        ) else {
            return;
        };
        let Some(t) = self.terminals.get_mut(item) else {
            return;
        };
        if t.promoted {
            append_log(t, delta, &mut self.logged_total);
        } else if t.buffered.len() < MAX_BUFFERED {
            let room = MAX_BUFFERED - t.buffered.len();
            let mut end = delta.len().min(room);
            while !delta.is_char_boundary(end) {
                end -= 1;
            }
            t.buffered.push_str(&delta[..end]);
        }
    }

    pub(super) fn promote(&mut self, item_id: &str, store: &SessionStore) {
        let Some(t) = self.terminals.get_mut(item_id) else {
            return;
        };
        if t.promoted {
            return;
        }
        t.promoted = true;
        if let Some(root) = &self.log_root {
            let log = root.join(format!("{}.output", t.task_id));
            let room = MAX_SESSION_LOGS.saturating_sub(self.logged_total);
            let mut keep = t.buffered.len().min(room as usize);
            while !t.buffered.is_char_boundary(keep) {
                keep -= 1;
            }
            let opened =
                crate::providers::codex_terminal_logs::ensure_private_dir(root).and_then(|_| {
                    // A finished terminal whose process id was reused left its
                    // (our own) log behind; a new one starts fresh.
                    let _ = std::fs::remove_file(&log);
                    crate::providers::codex_terminal_logs::create(
                        &log,
                        &t.buffered.as_bytes()[..keep],
                    )
                });
            match opened {
                Ok(()) => {
                    t.logged = keep as u64;
                    self.logged_total += keep as u64;
                    t.log = Some(log);
                }
                Err(error) => {
                    tracing::warn!(session = %self.session_id, path = %log.display(), %error,
                    "codex background terminal: cannot write its log")
                }
            }
        }
        t.buffered = String::new();
        let (task_id, command, has_log) = (t.task_id.clone(), t.command.clone(), t.log.clone());
        let now = now_ms();
        store.update_managed_background_tasks(&self.session_id, |tasks| {
            if let Some(task) = tasks.iter_mut().find(|task| task.id == task_id) {
                if task.is_running() {
                    return false;
                }
                // The same process id reused by a later terminal.
                tasks.retain(|task| task.id != task_id);
            }
            let mut task = BackgroundTask::new(&task_id, TERMINAL_TASK_TYPE, now);
            task.description = (!command.is_empty()).then(|| command.clone());
            task.tool_use_id = Some(item_id.to_string());
            task.has_output = has_log.is_some();
            task.output_file = has_log;
            tasks.push(task);
            let before: Vec<(String, Option<PathBuf>)> = tasks
                .iter()
                .map(|t| (t.id.clone(), t.output_file.clone()))
                .collect();
            bg::retain_bounded(tasks, now);
            // An evicted row's log goes with it.
            for (id, file) in before {
                if let Some(file) = file.filter(|_| !tasks.iter().any(|t| t.id == id)) {
                    let _ = std::fs::remove_file(file);
                }
            }
            true
        });
    }

    pub(super) fn item_completed(&mut self, params: &Value, store: &SessionStore) {
        let Some(item) = params.get("item") else {
            return;
        };
        if item.get("type").and_then(Value::as_str) != Some("commandExecution") {
            return;
        }
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return;
        };
        let Some(t) = self.terminals.remove(id) else {
            return;
        };
        if !t.promoted {
            return;
        }
        let exit = item.get("exitCode").and_then(Value::as_i64);
        let status = match item.get("status").and_then(Value::as_str) {
            Some("failed") | Some("declined") => "failed",
            _ if exit.is_some_and(|c| c != 0) => "failed",
            _ => "completed",
        };
        let now = now_ms();
        store.update_managed_background_tasks(&self.session_id, |tasks| {
            let Some(task) = tasks.iter_mut().find(|task| task.id == t.task_id) else {
                return false;
            };
            if !task.is_running() {
                return false;
            }
            task.status = status.into();
            task.ended_at = Some(now);
            task.summary = exit.map(|c| format!("exit code {c}"));
            true
        });
    }

    pub(super) fn terminals_listed(
        &mut self,
        result: &Value,
        store: &SessionStore,
        out_tx: &mpsc::UnboundedSender<Value>,
        thread_id: Option<&str>,
    ) {
        let listed = result
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for row in &listed {
            let (Some(item), Some(process)) = (
                row.get("itemId").and_then(Value::as_str),
                row.get("processId").and_then(Value::as_str),
            ) else {
                continue;
            };
            if !self.terminals.contains_key(item) {
                // Started before we subscribed: known only from the list.
                self.terminals.insert(
                    item.to_string(),
                    Terminal {
                        item_id: item.to_string(),
                        process_id: process.to_string(),
                        command: row
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        task_id: terminal_task_id(process, item),
                        promoted: false,
                        buffered: String::new(),
                        log: None,
                        logged: 0,
                    },
                );
            }
            self.promote(item, store);
        }
        if let (Some(cursor), Some(tid)) =
            (result.get("nextCursor").and_then(Value::as_str), thread_id)
        {
            self.send(
                out_tx,
                "thread/backgroundTerminals/list",
                json!({ "threadId": tid, "cursor": cursor }),
                Inflight::TerminalsList,
            );
        }
    }
}

fn append_log(t: &mut Terminal, delta: &str, session_total: &mut u64) {
    let Some(path) = &t.log else {
        return;
    };
    if t.logged >= MAX_LOG || *session_total >= MAX_SESSION_LOGS {
        return;
    }
    if crate::providers::codex_terminal_logs::append(path, delta.as_bytes()).is_ok() {
        t.logged += delta.len() as u64;
        *session_total += delta.len() as u64;
    }
}
