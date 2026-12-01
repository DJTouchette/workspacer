//! JSON-RPC request builders: `thread/start|resume|fork` and
//! `turn/start|steer|interrupt`, with the sandbox/approval policy they carry.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

/// Codex's own sandbox vocabulary. `thread/start` and `thread/resume` take a
/// bare [`SandboxMode`] string under `sandbox`; `turn/start` takes a tagged
/// [`SandboxPolicy`] object under `sandboxPolicy`. Same concept, two shapes —
/// both read off codex 0.149's generated JSON schema (`codex app-server
/// generate-json-schema --out …`, `v2/ThreadStartParams.json` /
/// `v2/TurnStartParams.json`).
pub(super) const SANDBOX_MODE_FULL: &str = "danger-full-access";
/// `AskForApproval`. `never` is codex's "don't ask me anything"; `on-request`
/// is its ordinary ask-when-needed posture.
pub(super) const APPROVAL_NEVER: &str = "never";
pub(super) const APPROVAL_ON_REQUEST: &str = "on-request";

/// Whether a *headless* thread should be created (`thread/start`) or rejoined
/// (`thread/resume`) with the bypass overrides, and which ones.
///
/// `None` means "send neither param", which is the whole point of the split: a
/// session spawned WITHOUT the bypass grant must keep whatever codex's own
/// config resolves for its cwd — untouched, exactly as before this existed.
///
/// Hybrid always answers `None`: there the native TUI creates the thread and
/// already carries `--dangerously-bypass-approvals-and-sandbox` itself, so the
/// bypass is real at the source and ours would be redundant.
pub(super) fn thread_bypass_params(
    headless: bool,
    yolo: bool,
) -> Option<(&'static str, &'static str)> {
    (headless && yolo).then_some((SANDBOX_MODE_FULL, APPROVAL_NEVER))
}

/// Apply [`thread_bypass_params`] to a `thread/start` / `thread/resume` params
/// object in place.
pub(super) fn apply_thread_bypass(params: &mut Value, headless: bool, yolo: bool) {
    if let Some((sandbox, approval)) = thread_bypass_params(headless, yolo) {
        params["sandbox"] = json!(sandbox);
        params["approvalPolicy"] = json!(approval);
    }
}

/// The headless bootstrap `thread/start` (id 101) — this client creates the
/// thread, so the bypass has to be stated here.
pub(super) fn thread_start_request(cwd: &str, headless: bool, yolo: bool) -> Value {
    let mut params = json!({ "cwd": cwd });
    apply_thread_bypass(&mut params, headless, yolo);
    json!({ "jsonrpc": "2.0", "id": 101, "method": "thread/start", "params": params })
}

/// A fork of another session's thread: `thread/fork {threadId, lastTurnId?}`
/// (0.159 `ThreadForkParams`; `lastTurnId` is the last turn kept, inclusive).
/// The experimental `beforeTurnId` is not used: this client does not opt into
/// the experimental API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexFork {
    pub thread: String,
    pub last_turn_id: Option<String>,
}

/// The headless bootstrap `thread/fork` (id 101, in place of `thread/start`),
/// with the same sandbox/approval overrides a start states.
pub(super) fn thread_fork_request(
    fork: &CodexFork,
    cwd: &str,
    headless: bool,
    yolo: bool,
) -> Value {
    let mut params = json!({ "threadId": fork.thread, "cwd": cwd });
    if let Some(turn) = &fork.last_turn_id {
        params["lastTurnId"] = json!(turn);
    }
    apply_thread_bypass(&mut params, headless, yolo);
    json!({ "jsonrpc": "2.0", "id": 101, "method": "thread/fork", "params": params })
}

/// The headless `thread/resume` (id 2) — the resume path skips `thread/start`
/// entirely, so it needs the same overrides or a resumed bypassed worker comes
/// back sandboxed.
pub(super) fn thread_resume_request(thread_id: &str, headless: bool, yolo: bool) -> Value {
    let mut params = json!({ "threadId": thread_id });
    apply_thread_bypass(&mut params, headless, yolo);
    json!({ "jsonrpc": "2.0", "id": 2, "method": "thread/resume", "params": params })
}

/// The sandbox/approval posture this session stamps on every `turn/start`.
///
/// Two flags, not one, because the directions are asymmetric. `yolo` is the
/// live `/permission-mode` state (the same `AtomicBool` the store flips).
/// `engaged` latches the first moment the session was ever bypassed — at spawn,
/// or later via a live `ask → yolo` flip.
///
/// Before the latch flips we send NO sandbox or approval params at all, so an
/// un-bypassed session keeps codex's own resolved defaults and is never widened
/// by us. After it flips we own the posture and must state it explicitly in
/// *both* directions: a `yolo → ask` flip that only cleared the adapter's
/// auto-accept would leave the thread sitting at `danger-full-access` while the
/// UI reported `ask` — the two halves diverging, which is worse than either.
///
/// Turn-scoped rather than live because a sandbox only governs what a turn
/// *executes*, and codex applies `turn/start`'s override "for this turn and
/// subsequent turns". A flip lands on the next turn; nothing runs between turns.
///
/// Hybrid stamps nothing, ever — see [`thread_bypass_params`].
pub(super) struct TurnPolicy {
    pub(super) headless: bool,
    pub(super) yolo: Arc<AtomicBool>,
    pub(super) engaged: Arc<AtomicBool>,
    /// Plan-mode state (`collaborationMode`, experimental opt-in) — see
    /// `codex_extras::stamp_turn`. Rides on hybrid turns too.
    pub(super) collaboration: Option<Arc<crate::session::codex_controls::CollaborationShared>>,
}

impl TurnPolicy {
    pub(super) fn new(headless: bool, yolo: Arc<AtomicBool>) -> Self {
        let engaged = Arc::new(AtomicBool::new(yolo.load(Ordering::Relaxed)));
        Self {
            headless,
            yolo,
            engaged,
            collaboration: None,
        }
    }

    pub(super) fn with_collaboration(
        mut self,
        collaboration: Arc<crate::session::codex_controls::CollaborationShared>,
    ) -> Self {
        self.collaboration = Some(collaboration);
        self
    }

    /// Is the adapter currently auto-accepting approval requests?
    pub(super) fn bypassing(&self) -> bool {
        self.yolo.load(Ordering::Relaxed)
    }

    /// `(sandboxPolicy, approvalPolicy)` for a `turn/start`, or `None` to send
    /// neither. Reads the live flag (and latches it), so it reflects a
    /// `/permission-mode` switch made since the last turn.
    pub(super) fn turn_params(&self) -> Option<(Value, &'static str)> {
        if !self.headless {
            return None;
        }
        let yolo = self.bypassing();
        if yolo {
            self.engaged.store(true, Ordering::Relaxed);
        } else if !self.engaged.load(Ordering::Relaxed) {
            // Never bypassed — leave codex's defaults alone.
            return None;
        }
        Some(if yolo {
            (json!({ "type": "dangerFullAccess" }), APPROVAL_NEVER)
        } else {
            // Re-tightened after a bypass. We can't restore the unknown
            // pre-bypass default, so state codex's ordinary posture explicitly
            // — a narrowing from full access, and honest about what it is.
            (json!({ "type": "workspaceWrite" }), APPROVAL_ON_REQUEST)
        })
    }
}

/// Build a `turn/start` request. Headless sessions carry the sandbox/approval
/// posture on every turn (see [`TurnPolicy`]); hybrid carries neither.
#[cfg(test)]
pub(super) fn turn_start_request(
    id: u64,
    thread_id: &str,
    text: &str,
    policy: &TurnPolicy,
) -> Value {
    turn_start_request_with(id, thread_id, text, &[], policy)
}

/// A turn policy for tests (shared by the rpc and driver suites).
#[cfg(test)]
pub(super) fn policy_for(headless: bool, yolo: bool) -> TurnPolicy {
    TurnPolicy::new(headless, Arc::new(AtomicBool::new(yolo)))
}

/// [`turn_start_request`] with attached uploads as `localImage` items.
pub(super) fn turn_start_request_with(
    id: u64,
    thread_id: &str,
    text: &str,
    images: &[crate::session::images::ImageInput],
    policy: &TurnPolicy,
) -> Value {
    let mut params = json!({
        "threadId": thread_id,
        "input": crate::session::images::codex_input(text, images)
    });
    if let Some((sandbox, approval)) = policy.turn_params() {
        params["sandboxPolicy"] = sandbox;
        params["approvalPolicy"] = json!(approval);
    }
    crate::providers::codex_extras::stamp_turn(&mut params, policy.collaboration.as_deref());
    json!({ "jsonrpc": "2.0", "id": id, "method": "turn/start", "params": params })
}

/// `turn/steer`: add input to the RUNNING turn. `expectedTurnId` is a
/// precondition the server checks; a fresh `clientUserMessageId` lets codex
/// tie the echoed user message back to this send.
/// Attached uploads ride as `localImage` items ahead of the text.
pub(super) fn turn_steer_request_with(
    id: u64,
    thread_id: &str,
    turn_id: &str,
    text: &str,
    images: &[crate::session::images::ImageInput],
) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "turn/steer",
        "params": {
            "threadId": thread_id,
            "expectedTurnId": turn_id,
            "clientUserMessageId": uuid::Uuid::new_v4().to_string(),
            "input": crate::session::images::codex_input(text, images)
        }
    })
}

pub(super) fn turn_interrupt_request(id: u64, thread_id: &str, turn_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "turn/interrupt",
        "params": { "threadId": thread_id, "turnId": turn_id }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::codex::*;

    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio::process::Command;

    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    #[test]
    fn thread_fork_request_bootstraps_like_a_start() {
        let fork = CodexFork {
            thread: "src".into(),
            last_turn_id: Some("t1".into()),
        };
        let req = thread_fork_request(&fork, "/w", true, true);
        assert_eq!(req["method"], "thread/fork");
        assert_eq!(req["id"], 101, "the id-101 handler captures the new thread");
        assert_eq!(req["params"]["threadId"], "src");
        assert_eq!(req["params"]["lastTurnId"], "t1");
        assert_eq!(req["params"]["cwd"], "/w");
        assert_eq!(
            req["params"]["sandbox"],
            thread_start_request("/w", true, true)["params"]["sandbox"]
        );
        let whole = thread_fork_request(
            &CodexFork {
                thread: "src".into(),
                last_turn_id: None,
            },
            "/w",
            true,
            false,
        );
        assert!(whole["params"].get("lastTurnId").is_none());
    }

    // ── Headless bypass: sandbox + approval policy on the wire ──────────────
    //
    // The bug these pin: `skipPermissions` on the headless (stream) transport
    // used to be pure adapter-side auto-accept of `requestApproval`, so a
    // "full access" worker still ran inside codex's own sandbox — fatal in a
    // fresh ship worktree, which is never in the user's trusted-projects list.
    // Field names/values verified against codex 0.149's generated JSON schema
    // (`v2/ThreadStartParams.json`, `v2/ThreadResumeParams.json`,
    // `v2/TurnStartParams.json`).

    // ── Live probe against a real `codex app-server` ───────────────────────
    //
    // `#[ignore]`d: it needs the codex CLI, network and an authenticated
    // account, so it never runs in CI. Run it by hand when touching the
    // sandbox/approval wire:
    //
    //   CODEX_BIN=$(which codex) cargo test -p claudemon --lib \
    //     codex_headless_bypass_really_escapes_the_sandbox -- --ignored --nocapture
    //
    // It drives the EXACT request builders the driver uses — not a re-typed
    // copy — creates a thread in a fresh directory that is NOT in the user's
    // codex trusted-projects list, and asks the agent to write a file there.
    // Under codex's default sandbox for an untrusted cwd that write is denied;
    // it succeeds only if the bypass genuinely reached the app-server.

    async fn live_probe(bin: &str, dir: &std::path::Path, yolo: bool) -> anyhow::Result<bool> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let ws_url = format!("ws://127.0.0.1:{port}");
        let mut child = Command::new(bin)
            .arg("app-server")
            .arg("--listen")
            .arg(&ws_url)
            .current_dir(dir)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        wait_ready(&format!("http://127.0.0.1:{port}")).await?;
        let (ws, _) = connect_async(&ws_url).await?;
        let (mut w, mut r) = ws.split();

        async fn send(
            w: &mut futures_util::stream::SplitSink<CodexWs, Message>,
            v: Value,
        ) -> anyhow::Result<()> {
            w.send(Message::Text(v.to_string())).await?;
            Ok(())
        }
        send(
            &mut w,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "clientInfo": { "name": "workspacer-test", "version": "0" } } }),
        )
        .await?;
        let cwd = dir.to_string_lossy().to_string();
        send(&mut w, thread_start_request(&cwd, true, yolo)).await?;

        let mut thread: Option<String> = None;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(180);
        let target = dir.join("wks-sandbox-probe.txt");
        while tokio::time::Instant::now() < deadline {
            let Ok(Some(Ok(Message::Text(t)))) =
                tokio::time::timeout(std::time::Duration::from_secs(30), r.next()).await
            else {
                break;
            };
            for line in t.split('\n').map(str::trim).filter(|l| !l.is_empty()) {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                eprintln!("<< {}", &line[..line.len().min(280)]);
                if v.get("id").and_then(Value::as_u64) == Some(101) {
                    assert!(
                        v.get("error").is_none(),
                        "the app-server REJECTED our thread/start params: {v}"
                    );
                    let tid = thread_id_of(v.get("result")).expect("thread id");
                    thread = Some(tid.clone());
                    let policy = policy_for(true, yolo);
                    send(
                        &mut w,
                        turn_start_request(
                            3,
                            &tid,
                            "Write the single word `ok` into ./wks-sandbox-probe.txt in the \
                         current directory, then reply DONE. Do not ask any questions.",
                            &policy,
                        ),
                    )
                    .await?;
                }
                // Non-bypassed control: an approval request means the sandbox is
                // in force. Deny it and stop — that IS the expected outcome.
                if v.get("method")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.ends_with("/requestApproval"))
                {
                    let id = v.get("id").cloned().unwrap_or(Value::Null);
                    send(
                        &mut w,
                        json!({ "jsonrpc": "2.0", "id": id,
                        "result": { "decision": "denied" } }),
                    )
                    .await?;
                }
                if v.get("method")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m == "turn/completed" || m == "turn/failed")
                    && thread.is_some()
                {
                    let _ = child.start_kill();
                    return Ok(target.exists());
                }
            }
        }
        let _ = child.start_kill();
        Ok(target.exists())
    }

    #[tokio::test]
    #[ignore = "needs the codex CLI, network and an authenticated account"]
    async fn codex_headless_bypass_really_escapes_the_sandbox() {
        let bin = std::env::var("CODEX_BIN").unwrap_or_else(|_| "codex".into());
        let root = std::env::temp_dir().join(format!("wks-codex-probe-{}", uuid::Uuid::new_v4()));
        let bypassed = root.join("bypassed");
        let control = root.join("control");
        std::fs::create_dir_all(&bypassed).unwrap();
        std::fs::create_dir_all(&control).unwrap();

        let got = live_probe(&bin, &bypassed, true)
            .await
            .expect("bypassed probe");
        let ctl = live_probe(&bin, &control, false)
            .await
            .expect("control probe");
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            got,
            "BYPASSED headless session could not write in an untrusted cwd"
        );
        assert!(
            !ctl,
            "CONTROL (non-bypassed) session wrote without approval — \
            the sandbox was already off, so this probe proves nothing"
        );
    }

    #[test]
    fn headless_bypassed_thread_start_carries_the_sandbox_and_approval_override() {
        let req = thread_start_request("/tmp/wt", true, true);
        assert_eq!(req["method"], "thread/start");
        assert_eq!(req["params"]["cwd"], "/tmp/wt");
        assert_eq!(req["params"]["sandbox"], "danger-full-access");
        assert_eq!(req["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn headless_unbypassed_thread_start_sends_neither_param() {
        let req = thread_start_request("/tmp/wt", true, false);
        // Byte-for-byte what we sent before the bypass existed: codex keeps
        // whatever its own config resolves for this cwd.
        assert_eq!(req["params"], json!({ "cwd": "/tmp/wt" }));
    }

    #[test]
    fn hybrid_thread_start_is_untouched_even_when_bypassed() {
        // Hybrid's bypass is real at the source (the thread-owning TUI carries
        // `--dangerously-bypass-approvals-and-sandbox`); ours must not intrude.
        assert_eq!(
            thread_start_request("/tmp/wt", false, true)["params"],
            json!({ "cwd": "/tmp/wt" })
        );
    }

    /// The resume path skips `thread/start` entirely — without this a resumed
    /// bypassed worker silently comes back sandboxed.
    #[test]
    fn headless_bypassed_thread_resume_carries_the_same_override() {
        let req = thread_resume_request("th_1", true, true);
        assert_eq!(req["method"], "thread/resume");
        assert_eq!(req["params"]["threadId"], "th_1");
        assert_eq!(req["params"]["sandbox"], "danger-full-access");
        assert_eq!(req["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn headless_unbypassed_thread_resume_sends_neither_param() {
        assert_eq!(
            thread_resume_request("th_1", true, false)["params"],
            json!({ "threadId": "th_1" })
        );
    }

    #[test]
    fn headless_bypassed_turns_carry_the_sandbox_policy() {
        let req = turn_start_request(7, "th_1", "go", &policy_for(true, true));
        assert_eq!(req["method"], "turn/start");
        assert_eq!(req["params"]["input"][0]["text"], "go");
        assert_eq!(
            req["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );
        assert_eq!(req["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn unbypassed_turns_carry_no_sandbox_or_approval_params() {
        for p in [
            policy_for(true, false),
            policy_for(false, false),
            policy_for(false, true),
        ] {
            let req = turn_start_request(7, "th_1", "go", &p);
            assert!(req["params"].get("sandboxPolicy").is_none());
            assert!(req["params"].get("approvalPolicy").is_none());
        }
    }

    /// A live `/permission-mode` flip must move the REAL sandbox with the
    /// adapter's auto-accept — both directions — or the UI lies about what the
    /// session can do.
    #[test]
    fn live_permission_mode_flip_moves_the_sandbox_too() {
        let live = Arc::new(AtomicBool::new(true));
        let p = TurnPolicy::new(true, live.clone());
        assert_eq!(
            turn_start_request(1, "th", "a", &p)["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );

        // yolo → ask: re-tighten explicitly, rather than leaving the thread at
        // danger-full-access while the UI reports "ask".
        live.store(false, Ordering::SeqCst);
        let req = turn_start_request(2, "th", "b", &p);
        assert_eq!(
            req["params"]["sandboxPolicy"],
            json!({ "type": "workspaceWrite" })
        );
        assert_eq!(req["params"]["approvalPolicy"], "on-request");

        // …and back again.
        live.store(true, Ordering::SeqCst);
        assert_eq!(
            turn_start_request(3, "th", "c", &p)["params"]["approvalPolicy"],
            "never"
        );
    }

    /// A session spawned WITHOUT the grant stays on codex's defaults until the
    /// grant actually arrives — we never widen it on our own, and we never
    /// tighten it either (which would be a behaviour change of its own).
    #[test]
    fn a_never_bypassed_session_is_never_stamped() {
        let live = Arc::new(AtomicBool::new(false));
        let p = TurnPolicy::new(true, live.clone());
        assert_eq!(
            turn_start_request(1, "th", "a", &p)["params"],
            json!({ "threadId": "th", "input": [ { "type": "text", "text": "a" } ] })
        );

        // Granted live: now — and only now — we own the posture, in both
        // directions, because we can no longer restore the unknown default.
        live.store(true, Ordering::SeqCst);
        assert_eq!(
            turn_start_request(2, "th", "b", &p)["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );
        live.store(false, Ordering::SeqCst);
        assert_eq!(
            turn_start_request(3, "th", "c", &p)["params"]["sandboxPolicy"],
            json!({ "type": "workspaceWrite" })
        );
    }
}
