//! The native Codex TUI attached over `--remote`, and the app-server message
//! handling that runs beside it.

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::sync::mpsc;
use workspacer_kernel::CodexAccess;

use super::*;
use crate::providers::SpawnExtras;
use crate::providers::{apply_updates, AgentUpdate, UsageAcc};
use crate::session::state::{SessionMode, SubagentStatus};
use crate::session::{ConversationStore, Delivery, SessionStore};
use crate::wrapper::pty;

/// Launch the native Codex TUI in a PTY, connected over `--remote` to this
/// session's app-server. The TUI creates and owns the session's thread; the RPC
/// client rejoins it (see `run_session`), so the Term view and the RPC-driven GUI
/// are two views of one conversation. Best-effort: if it can't start, the GUI
/// still works and the Term is empty.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_codex_tui(
    store: &SessionStore,
    session_id: &str,
    generation: u64,
    cwd: &str,
    bin: &str,
    ws_url: &str,
    model: Option<&str>,
    effort: Option<&str>,
    context_window: Option<u64>,
    access: CodexAccess,
    extras: &SpawnExtras,
    // Under an agent shim, beside the app-server's own.
    shimmed: bool,
) -> Option<Arc<pty::PtyHandle>> {
    let mut argv = vec![bin.to_string(), "--remote".to_string(), ws_url.to_string()];
    // Model / reasoning effort are config overrides on the thread's creator;
    // so is the session's access level.
    argv.extend(codex_override_args(model, effort, context_window));
    argv.extend(access_args(access));
    argv.extend(args_within(access, &extras.extra_args));
    let record = shimmed.then(|| crate::agent_shim::EngineRecord {
        session_id: session_id.to_string(),
        provider: SHIM_PROVIDER.into(),
        transport: SHIM_TUI.into(),
        config: Value::Null,
    });
    match crate::providers::spawn_attach_pty_with(
        store,
        session_id,
        &argv,
        cwd,
        &extras.env,
        Some(generation),
        record.as_ref(),
    ) {
        Ok(h) => Some(h),
        Err(err) => {
            tracing::warn!(?err, session = %session_id, "codex TUI (--remote) failed; Term view unavailable");
            None
        }
    }
}

/// Poll the app-server's HTTP `/readyz` until it answers (or give up after ~10s).
pub(super) async fn wait_ready(http_base: &str) -> anyhow::Result<()> {
    let client = reqwest::Client::new();
    // The server is usually up in ~100 ms. A 200 ms poll noticed it at 400 or
    // 600 ms, on every spawn; poll finely for the same ten-second budget.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Ok(resp) = client.get(format!("{http_base}/readyz")).send().await {
            if resp.status().is_success() {
                return Ok(());
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    anyhow::bail!("codex app-server did not become ready in time")
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_message(
    value: &Value,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    thread_id: &mut Option<String>,
    subscribed: &mut bool,
    pending_prompts: &mut Vec<Prompt>,
    req_id: &mut u64,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    policy: &TurnPolicy,
    requests: &mut ServerRequests,
    input: &mut TurnInput,
    pending_switch: &mut Option<crate::session::ModelSwitch>,
    headless: bool,
) {
    // Track the running turn first: everything below (steering, a held
    // interrupt) needs its id.
    let held_interrupt = input.turns.observe(value, thread_id.as_deref());
    if let (Some(turn), Some(tid)) = (held_interrupt, thread_id.as_deref()) {
        input.send_interrupt(out_tx, req_id, tid, &turn);
    }
    handle_message_inner(
        value,
        store,
        conv,
        session_id,
        out_tx,
        thread_id,
        subscribed,
        pending_prompts,
        req_id,
        cur_mode,
        acc,
        policy,
        requests,
        input,
        pending_switch,
        headless,
    );
    match value.get("method").and_then(Value::as_str) {
        // The turn that read the images is over: their copies can go.
        Some("turn/completed" | "turn/failed") => input.reap_images(),
        Some("skills/changed") => input.ask_skills(out_tx, true),
        _ => {}
    }
    // Deliver whatever the turn state now allows: a held message steers into
    // a turn whose id just arrived, or starts the next turn once one ends.
    if let Some(tid) = thread_id.as_deref() {
        input.pump(out_tx, req_id, tid, policy);
    }
}

/// Flush prompts buffered before the thread existed, through the same steer
/// vs start rule as a live send.
pub(super) fn flush_pending_prompts(
    out_tx: &mpsc::UnboundedSender<Value>,
    req_id: &mut u64,
    thread_id: &str,
    pending_prompts: &mut Vec<Prompt>,
    input: &mut TurnInput,
    policy: &TurnPolicy,
) {
    for prompt in std::mem::take(pending_prompts) {
        input.submit(out_tx, req_id, thread_id, prompt, Delivery::Steer, policy);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_message_inner(
    value: &Value,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    thread_id: &mut Option<String>,
    subscribed: &mut bool,
    pending_prompts: &mut Vec<Prompt>,
    req_id: &mut u64,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    policy: &TurnPolicy,
    requests: &mut ServerRequests,
    input: &mut TurnInput,
    pending_switch: &mut Option<crate::session::ModelSwitch>,
    headless: bool,
) {
    // A response to one of our requests:
    //  - a user turn (`turn/start` / `turn/steer`), a live switch
    //    (`thread/settings/update`) or a `turn/interrupt`: tracked by id in
    //    `input`, so an ERROR to one is surfaced (or a refused steer is
    //    re-delivered) instead of dropped. Checked first, so a counter that
    //    climbs to 100/101 can never be mistaken for the bootstrap ids.
    //  - `thread/loaded/list` (id=100): `result.data` lists thread ids loaded in
    //    this per-session app-server — the one the TUI created. Rejoin it
    //    (`thread/resume`), which for a *running* thread subscribes us to its live
    //    stream so the GUI mirrors the TUI.
    //  - `thread/resume` (id=2): success means we're subscribed; an error (e.g. the
    //    thread wasn't "running" yet) is logged and the discover loop retries.
    //  - `thread/start` (id=101, headless only): we created the thread, so its
    //    success is both the thread id AND the subscription (the starter gets the
    //    live stream). Its failure is fatal for the pane — there is no TUI thread
    //    to fall back to — so surface it in the conversation.
    if value.get("id").is_some()
        && value.get("method").is_none()
        && (value.get("result").is_some() || value.get("error").is_some())
    {
        if value.get("id").and_then(Value::as_str) == Some(SKILL_ROOTS_RPC_ID) {
            // An older Codex without the method still runs; the launcher's
            // instruction line names the skill files, so this only costs native
            // discovery — say so instead of failing the session.
            if let Some(err) = value.get("error") {
                tracing::warn!(session = %session_id, error = %err,
                    "codex skills/extraRoots/set failed — Workspacer skills reach this session only through its instructions");
            }
            input.ask_skills(out_tx, true);
            return;
        }
        if let Some(asked) = value
            .get("id")
            .and_then(Value::as_str)
            .and_then(crate::session::slash_commands::codex_skills_answer)
        {
            if asked != input.skills_asked {
                return; // a stale answer: a newer ask is outstanding
            }
            match value.get("result") {
                Some(result) => {
                    let mut commands = crate::session::slash_commands::from_codex_skills(result);
                    commands.insert(0, super::persistent::slash_command());
                    store.set_slash_commands(session_id, commands);
                }
                None => {
                    tracing::debug!(session = %session_id, error = ?value.get("error"),
                        "codex skills/list failed — no skills in the composer menu");
                    store.set_slash_commands(session_id, vec![super::persistent::slash_command()]);
                }
            }
            return;
        }
        let id = value.get("id").and_then(Value::as_u64);
        if let Some(updates) = id.and_then(|id| input.on_response(id, value, session_id)) {
            if !updates.is_empty() {
                apply_updates(store, conv, session_id, updates, cur_mode, acc);
            }
            return;
        }
        if id == Some(1) {
            // `initialize` refused: nothing else on this connection will work,
            // and the user should see why rather than an empty pane.
            if let Some(err) = value.get("error") {
                tracing::error!(session = %session_id, error = %err, "codex initialize failed");
                let msg = error_message(Some(err)).unwrap_or_else(|| err.to_string());
                apply_updates(
                    store,
                    conv,
                    session_id,
                    vec![AgentUpdate::Error(format!(
                        "codex initialize failed: {msg}"
                    ))],
                    cur_mode,
                    acc,
                );
            }
            input.settling.talks_to(&value["result"]);
            return;
        }
        if id == Some(2) {
            if let Some(err) = value.get("error") {
                tracing::warn!(session = %session_id, error = %err, "codex thread/resume failed; retrying");
            } else {
                *subscribed = true;
                input.is_unjoined = false;
                tracing::info!(session = %session_id, thread = ?thread_id, "codex: rejoined thread — GUI stream subscribed");
                if let (Some(sw), Some(tid)) = (pending_switch.take(), thread_id.as_deref()) {
                    switch_model(out_tx, req_id, tid, sw, input);
                }
            }
        }
        // Only the ONE bootstrap `thread/start` uses id 101, and it completes
        // before any thread exists. Once a thread is established, an id-101
        // response can only be a user turn / live switch whose ever-incrementing
        // counter reached 101 — do NOT misroute it through the thread/start
        // handler (it would surface a spurious failure or re-capture a thread id).
        if id == Some(101) && thread_id.is_none() {
            if let Some(err) = value.get("error") {
                tracing::error!(session = %session_id, error = %err, "codex thread/start failed — headless session has no thread");
                apply_updates(
                    store,
                    conv,
                    session_id,
                    vec![AgentUpdate::Error(thread_failed(err))],
                    cur_mode,
                    acc,
                );
            } else if let Some(tid) = thread_id_of(value.get("result")) {
                *thread_id = Some(tid.clone());
                *subscribed = true;
                crate::providers::codex_rollout::record_thread(session_id, &tid);
                tracing::info!(session = %session_id, thread = %tid, "codex: headless thread started");
                if let Some(sw) = pending_switch.take() {
                    switch_model(out_tx, req_id, tid.as_str(), sw, input);
                }
                flush_pending_prompts(out_tx, req_id, &tid, pending_prompts, input, policy);
            }
            return;
        }
        if thread_id.is_none() {
            if let Some(tid) = value
                .get("result")
                .and_then(|r| r.get("data"))
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
            {
                *thread_id = Some(tid.to_string());
                crate::providers::codex_rollout::record_thread(session_id, tid);
                tracing::info!(session = %session_id, thread = %tid, "codex: discovered TUI thread, resuming");
                let _ = out_tx.send(json!({
                    "jsonrpc": "2.0", "id": 2, "method": "thread/resume",
                    "params": { "threadId": tid }
                }));
                // Flush any prompts that arrived before the thread was found.
                flush_pending_prompts(out_tx, req_id, tid, pending_prompts, input, policy);
            }
        }
        return;
    }

    let Some(method) = value.get("method").and_then(Value::as_str) else {
        return;
    };
    let params = value.get("params").cloned().unwrap_or(Value::Null);

    // Headless belt-and-braces: if the id-101 response shape didn't carry the
    // thread id (wire drift), the `thread/started` notification names it.
    // Hybrid must NOT take this path — there the notification just means the
    // TUI's thread exists, not that we're subscribed to its stream.
    if headless && thread_id.is_none() && method == "thread/started" {
        if let Some(tid) = thread_id_of(Some(&params)) {
            *thread_id = Some(tid.clone());
            *subscribed = true;
            crate::providers::codex_rollout::record_thread(session_id, &tid);
            tracing::info!(session = %session_id, thread = %tid, "codex: headless thread started (via notification)");
            if let Some(sw) = pending_switch.take() {
                switch_model(out_tx, req_id, tid.as_str(), sw, input);
            }
            flush_pending_prompts(out_tx, req_id, &tid, pending_prompts, input, policy);
        }
    }

    // Receiving any turn/item stream event proves the resume took, even if we
    // missed its response — stop the discover/retry loop.
    if !*subscribed && (method.starts_with("turn/") || method.starts_with("item/")) {
        *subscribed = true;
        input.is_unjoined = false;
        if let (Some(sw), Some(tid)) = (pending_switch.take(), thread_id.as_deref()) {
            switch_model(out_tx, req_id, tid, sw, input);
        }
    }

    let mut updates = translate(method, &params);
    // What a subagent says is for its own chat, and its turns are not ours.
    let theirs = params.get("threadId").and_then(Value::as_str);
    let is_ours =
        theirs.is_none_or(|theirs| thread_id.as_deref().is_none_or(|ours| ours == theirs));
    if !is_ours {
        updates.retain(|update| {
            matches!(
                update,
                AgentUpdate::Subagent(_) | AgentUpdate::PermissionPending { .. }
            )
        });
    }
    if !headless
        && *subscribed
        && goes_on_elsewhere(value, store, session_id, thread_id.as_deref(), input)
    {
        crate::providers::say(conv, session_id, ELSEWHERE.into());
    }
    let mut told = Vec::new();
    if is_ours {
        let settling = &mut input.settling;
        told = settling.known(method, &params, &mut updates);
        told.extend(settling.slip_in(conv, session_id, (method, &params), &mut updates));
    }
    if !told.is_empty() {
        let silent = conv.silent(session_id);
        apply_updates(store, &silent, session_id, told, cur_mode, acc);
    }
    // Approval cards must NOT flow through `apply_updates`: the store's pending
    // is a single slot, so a second request would overwrite the displayed card
    // while the decision channel answers FIFO — the user could approve a command
    // whose card they never saw. Strip the card fields out here and park them
    // WITH the request id below; only the queue head is ever surfaced.
    let mut approval_card: Option<(Option<String>, Option<String>, Value)> = None;
    updates.retain(|u| match u {
        AgentUpdate::PermissionPending {
            tool, summary, raw, ..
        } => {
            approval_card = Some((tool.clone(), summary.clone(), raw.clone()));
            false
        }
        _ => true,
    });
    if !updates.is_empty() {
        apply_updates(store, conv, session_id, updates, cur_mode, acc);
    }

    match method {
        // The server answered or cleared one of its requests (answered
        // elsewhere — the hybrid TUI — or voided by a turn start, completion
        // or interrupt): its card must go, or the user is left answering a
        // request that no longer exists.
        "serverRequest/resolved" => {
            if let Some(rid) = params.get("requestId").filter(|v| !v.is_null()) {
                let running = input.turns.running();
                drop_parked(store, session_id, requests, cur_mode, running, |r| {
                    &r.id == rid
                });
            }
        }
        // The turn is over, and with it every request it raised — even when
        // its `serverRequest/resolved` is missed — and every request of the
        // same thread (one turn at a time: an older one is stale). The `Idle`
        // above already released the card, so a request still parked (another
        // thread's) must be put back on it. Legacy `turn/failed` alike.
        "turn/completed" | "turn/failed" if !requests.queue.is_empty() => {
            let ended = params
                .pointer("/turn/id")
                .or_else(|| params.get("turnId"))
                .and_then(Value::as_str);
            let thread = params.get("threadId").and_then(Value::as_str);
            requests.queue.retain(|r| {
                let of_turn = ended.is_some() && r.turn_id.as_deref() == ended;
                let of_thread = thread.is_some() && r.thread_id.as_deref() == thread;
                !(of_turn || of_thread)
            });
            if let Some(head) = requests.queue.front() {
                surface_parked(store, session_id, cur_mode, head);
            }
        }
        _ => {}
    }

    // Server→client *requests* (they carry an id) must be answered or the
    // agent blocks — headless answers every one, including methods we do not
    // implement; hybrid leaves what we cannot show to the TUI.
    if value.get("id").is_some_and(|id| !id.is_null()) {
        handle_server_request(
            value,
            method,
            &params,
            approval_card,
            store,
            conv,
            session_id,
            out_tx,
            cur_mode,
            acc,
            policy,
            requests,
            headless,
        );
    }
}

const ELSEWHERE: &str = "This terminal went on to another Codex conversation. What is said there \
     is not shown or saved in this chat. To go on with this one, pick it with /resume in the terminal.";

/// Whether `value` tells that the user left our thread for another one, with
/// `/new`, `/fork` or `/resume` in the terminal. Codex names every thread that
/// begins, and every one that works, to all that are connected to it; those of
/// subagents too.
fn goes_on_elsewhere(
    value: &Value,
    store: &SessionStore,
    session_id: &str,
    ours: Option<&str>,
    input: &TurnInput,
) -> bool {
    let params = &value["params"];
    let theirs = match value["method"].as_str() {
        Some("thread/started") if params["thread"]["parentThreadId"].is_null() => {
            params["thread"]["id"].as_str()
        }
        // While our turn runs, the terminal cannot leave it.
        Some("thread/status/changed")
            if params["status"]["type"] == "active" && !input.turns.running() =>
        {
            params["threadId"].as_str()
        }
        _ => None,
    };
    let (Some(ours), Some(theirs)) = (ours, theirs) else {
        return false;
    };
    let is_subagent = |id: &str| {
        store.get(session_id).is_some_and(|state| {
            let mut agents = state.subagents.iter();
            agents.any(|agent| agent.id == id || agent.status == SubagentStatus::Running)
        })
    };
    ours != theirs && !is_subagent(theirs)
}

/// The thread id wherever a `thread/start` result or `thread/started`
/// notification carries it: `{threadId}`, `{thread_id}`, or `{thread: {id}}`.
/// `pub(crate)` so daemon::heartbeat's throwaway app-server run shares it.
pub(crate) fn thread_id_of(v: Option<&Value>) -> Option<String> {
    let v = v?;
    v.get("threadId")
        .or_else(|| v.get("thread_id"))
        .or_else(|| v.get("thread").and_then(|t| t.get("id")))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Why the session has no thread, in the chat. An app-server that does not
/// know `thread/fork` names it in its refusal; the source is never resumed
/// in its place, which would write to it.
fn thread_failed(err: &Value) -> String {
    let said = err.to_string();
    if said.contains("thread/fork") {
        return "This version of Codex cannot continue a copy of a conversation. \
                Update Codex, then try again. The original was not changed."
            .into();
    }
    format!("codex thread/start failed: {said}")
}

/// What gives a fork its thread, the id-101 answer or `thread/started`,
/// refused when it names the source itself: a turn there would write to the
/// conversation being copied.
pub(super) fn refuse_source(value: Value, source: &str) -> Value {
    let named = if value["method"] == "thread/started" {
        thread_id_of(value.get("params"))
    } else if value["id"] == 101 {
        thread_id_of(value.get("result"))
    } else {
        None
    };
    if named.as_deref() == Some(source) {
        return serde_json::json!({ "jsonrpc": "2.0", "id": 101,
            "error": { "message": "thread/fork answered with the original" } });
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    #[test]
    fn thread_id_of_reads_every_wire_shape() {
        assert_eq!(
            thread_id_of(Some(&json!({ "threadId": "a" }))).as_deref(),
            Some("a")
        );
        assert_eq!(
            thread_id_of(Some(&json!({ "thread_id": "b" }))).as_deref(),
            Some("b")
        );
        assert_eq!(
            thread_id_of(Some(&json!({ "thread": { "id": "c" } }))).as_deref(),
            Some("c")
        );
        assert!(thread_id_of(Some(&json!({ "other": 1 }))).is_none());
    }

    #[test]
    fn a_fork_codex_cannot_make_says_so() {
        let old =
            json!({ "code": -32600, "message": "Invalid request: unknown variant `thread/fork`" });
        assert!(thread_failed(&old).contains("Update Codex"));
        assert!(thread_failed(&json!({ "message": "boom" })).contains("thread/start failed"));
        // An answer naming the source is a refusal, never its new home.
        let same = json!({ "id": 101, "result": { "thread": { "id": "src" } } });
        assert!(refuse_source(same.clone(), "src")["error"].is_object());
        assert_eq!(refuse_source(same.clone(), "other"), same);
        for params in [
            json!({ "thread": { "id": "src" } }),
            json!({ "threadId": "src" }),
        ] {
            let started = json!({ "method": "thread/started", "params": params });
            assert!(refuse_source(started.clone(), "src")["error"].is_object());
            assert_eq!(refuse_source(started.clone(), "other"), started);
        }
    }
}
