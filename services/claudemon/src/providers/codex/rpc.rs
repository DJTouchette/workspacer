//! JSON-RPC request builders: `thread/start|resume|fork` and
//! `turn/start|steer|interrupt`, with the sandbox/approval policy they carry.

use std::sync::Arc;

use serde_json::{json, Value};
use workspacer_kernel::CodexAccess;

use super::turns::Prompt;
use crate::session::codex_access::LiveCodexAccess;

/// Codex's own words for one access level: the sandbox a thread or a turn
/// runs in, and whether Codex asks to go past it.
///
/// `thread/start` and its siblings take a bare `SandboxMode` string under
/// `sandbox`; `turn/start` and `thread/settings/update` take a tagged
/// `SandboxPolicy` object under `sandboxPolicy`. Same concept, two shapes, both
/// read off the generated JSON schema (`codex app-server generate-json-schema
/// --out …`; levels checked against 0.180).
pub(super) struct Posture {
    pub(super) sandbox_mode: &'static str,
    /// The `SandboxPolicy` tag. Every field beside it keeps Codex's default,
    /// which for `workspaceWrite` is the thread's folder and the temp folder,
    /// without network.
    sandbox_policy: &'static str,
    pub(super) approval: &'static str,
    /// Approvals go to the user. Codex may otherwise hand them to a reviewing
    /// model (`auto_review`), which would let a read-only session change files
    /// that nobody was asked about.
    pub(super) user_reviews: bool,
}

/// The posture that spells `access`.
pub(super) fn posture(access: CodexAccess) -> Posture {
    let (sandbox_mode, sandbox_policy, approval) = match access {
        CodexAccess::ReadOnly => ("read-only", "readOnly", "on-request"),
        CodexAccess::Workspace => ("workspace-write", "workspaceWrite", "never"),
        // Only stated once a session has left another level: the default it
        // started with is unknown, so this is Codex's ordinary posture.
        CodexAccess::Ask => ("workspace-write", "workspaceWrite", "on-request"),
        CodexAccess::Full => ("danger-full-access", "dangerFullAccess", "never"),
    };
    Posture {
        sandbox_mode,
        sandbox_policy,
        approval,
        user_reviews: access == CodexAccess::ReadOnly,
    }
}

impl Posture {
    /// State this posture on a `turn/start` or `thread/settings/update`.
    fn stamp(&self, params: &mut Value) {
        params["sandboxPolicy"] = json!({ "type": self.sandbox_policy });
        params["approvalPolicy"] = json!(self.approval);
        if self.user_reviews {
            params["approvalsReviewer"] = json!("user");
        }
    }
}

/// State a *headless* thread's access as it is created (`thread/start`,
/// `thread/fork`) or rejoined (`thread/resume`).
///
/// `ask` states nothing, which is the whole point of the split: such a session
/// must keep whatever codex's own config resolves for its cwd, untouched. Only
/// where its thread was once at another level (`stated`) is it named: codex
/// gives a thread it resumes or forks that sandbox again, and may go on with
/// its goal before any `turn/start` could say otherwise.
///
/// Hybrid never states anything: there the native TUI creates the thread and
/// carries the level in its own argv ([`access_args`]), so it is real at the
/// source and ours would be redundant.
fn state_thread_access(params: &mut Value, headless: bool, access: CodexAccess, stated: bool) {
    if !headless || (access == CodexAccess::Ask && !stated) {
        return;
    }
    let posture = posture(access);
    params["sandbox"] = json!(posture.sandbox_mode);
    params["approvalPolicy"] = json!(posture.approval);
    if posture.user_reviews {
        params["approvalsReviewer"] = json!("user");
    }
    if access == CodexAccess::Workspace {
        own_folder_only(params);
    }
}

/// The user's own `[sandbox_workspace_write]` may open more. Codex reads it as
/// the thread is created; no later request takes it back.
fn own_folder_only(params: &mut Value) {
    params["config"] = json!({
        "sandbox_workspace_write.network_access": false,
        "sandbox_workspace_write.writable_roots": [],
    });
}

/// The headless bootstrap `thread/start` (id 101) — this client creates the
/// thread, so the access has to be stated here.
///
/// `workspace` starts read only and its first `turn/start` opens the folder:
/// codex records a folder as trusted in the user's configuration when a thread
/// starts there able to write, which gives every later session in it more.
pub(super) fn thread_start_request(cwd: &str, headless: bool, access: CodexAccess) -> Value {
    let mut params = json!({ "cwd": cwd });
    if headless && access == CodexAccess::Workspace {
        params["sandbox"] = json!("read-only");
        params["approvalPolicy"] = json!("never");
        own_folder_only(&mut params);
    } else {
        state_thread_access(&mut params, headless, access, false);
    }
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
    access: CodexAccess,
    stated: bool,
) -> Value {
    let mut params = json!({ "threadId": fork.thread, "cwd": cwd });
    if let Some(turn) = &fork.last_turn_id {
        params["lastTurnId"] = json!(turn);
    }
    state_thread_access(&mut params, headless, access, stated);
    json!({ "jsonrpc": "2.0", "id": 101, "method": "thread/fork", "params": params })
}

/// The headless `thread/resume` (id 2) — the resume path skips `thread/start`
/// entirely, so it needs the same overrides or a resumed worker comes back at
/// another level than it had.
pub(super) fn thread_resume_request(
    thread_id: &str,
    headless: bool,
    access: CodexAccess,
    stated: bool,
) -> Value {
    let mut params = json!({ "threadId": thread_id });
    state_thread_access(&mut params, headless, access, stated);
    json!({ "jsonrpc": "2.0", "id": 2, "method": "thread/resume", "params": params })
}

/// The sandbox/approval posture this session stamps on every `turn/start`.
///
/// The level is the live `/permission-mode` state (the same cell the store
/// switches). Until a session has been at any level but `ask` we send NO
/// sandbox or approval params at all, so it keeps codex's own resolved defaults
/// and is never widened by us. From then on we own the posture and must state
/// it explicitly in *every* direction: a `yolo → ask` switch that only cleared
/// the adapter's auto-accept would leave the thread sitting at
/// `danger-full-access` while the UI reported `ask`.
///
/// Turn-scoped rather than live because a sandbox only governs what a turn
/// *executes*, and codex applies `turn/start`'s override "for this turn and
/// subsequent turns". A switch lands on the next turn.
///
/// Hybrid stamps nothing, ever — see [`state_thread_access`].
pub(super) struct TurnPolicy {
    pub(super) headless: bool,
    pub(super) access: Arc<LiveCodexAccess>,
    /// Plan-mode state (`collaborationMode`, experimental opt-in) — see
    /// `extras::stamp_turn`. Rides on hybrid turns too.
    pub(super) collaboration: Option<Arc<crate::session::codex_controls::CollaborationShared>>,
}

impl TurnPolicy {
    pub(super) fn new(headless: bool, access: Arc<LiveCodexAccess>) -> Self {
        Self {
            headless,
            access,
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
        self.access.get() == CodexAccess::Full
    }

    /// What a `turn/start` states, or `None` to state nothing. Reads the live
    /// level, so it reflects a switch made since the last turn.
    pub(super) fn turn_posture(&self) -> Option<Posture> {
        (self.headless && self.access.stated()).then(|| posture(self.access.get()))
    }
}

/// The `thread/settings/update` that states the live level at once, for turns
/// codex starts by itself (goals, reviews). `None` when there is nothing to
/// state.
pub(super) fn access_update_request(
    id: u64,
    thread_id: &str,
    policy: &TurnPolicy,
) -> Option<Value> {
    let mut params = json!({ "threadId": thread_id });
    policy.turn_posture()?.stamp(&mut params);
    Some(json!({
        "jsonrpc": "2.0", "id": id, "method": "thread/settings/update", "params": params
    }))
}

/// The argv that starts a Codex terminal at `access`.
pub(super) fn access_args(access: CodexAccess) -> Vec<String> {
    let owned = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    match access {
        CodexAccess::Ask => Vec::new(),
        CodexAccess::Full => owned(&["--dangerously-bypass-approvals-and-sandbox"]),
        CodexAccess::ReadOnly | CodexAccess::Workspace => {
            let posture = posture(access);
            let mut args = owned(&[
                "--sandbox",
                posture.sandbox_mode,
                "--ask-for-approval",
                posture.approval,
            ]);
            if posture.user_reviews {
                args.extend(owned(&["-c", "approvals_reviewer=\"user\""]));
            }
            if access == CodexAccess::Workspace {
                // The user's own `[sandbox_workspace_write]` may open more.
                args.extend(owned(&[
                    "-c",
                    "sandbox_workspace_write.network_access=false",
                    "-c",
                    "sandbox_workspace_write.writable_roots=[]",
                ]));
            }
            args
        }
    }
}

/// A profile's extra argv, without what would contradict a sandboxed level.
/// Codex also refuses `--sandbox` twice, so leaving one in would not start.
pub(super) fn args_within(access: CodexAccess, args: &[String]) -> Vec<String> {
    if !access.is_sandboxed() {
        return args.to_vec();
    }
    const FLAGS: [&str; 3] = [
        "--dangerously-bypass-approvals-and-sandbox",
        "--yolo",
        "--full-auto",
    ];
    const WITH_VALUE: [&str; 5] = ["--sandbox", "-s", "--ask-for-approval", "-a", "--add-dir"];
    const KEYS: [&str; 6] = [
        "sandbox_mode",
        "sandbox_workspace_write",
        "approval_policy",
        "approvals_reviewer",
        "default_permissions",
        "permissions",
    ];
    let contradicts = |setting: &str| {
        let key = setting.split('=').next().unwrap_or("").trim();
        let root = key.split('.').next().unwrap_or("").trim_matches('"');
        KEYS.contains(&root)
    };
    let mut kept = Vec::with_capacity(args.len());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let name = arg.split('=').next().unwrap_or(arg);
        if FLAGS.contains(&name) {
            continue;
        }
        if WITH_VALUE.contains(&name) {
            if name == arg {
                rest.next();
            }
            continue;
        }
        // `-sread-only`, `-anever`: clap takes a short flag's value glued on.
        if !arg.starts_with("--")
            && (arg.starts_with("-s") || arg.starts_with("-a"))
            && arg.len() > 2
        {
            continue;
        }
        if arg == "-c" || arg == "--config" {
            match rest.next() {
                Some(setting) if contradicts(setting) => {}
                Some(setting) => kept.extend([arg.clone(), setting.clone()]),
                None => kept.push(arg.clone()),
            }
            continue;
        }
        let glued = arg
            .strip_prefix("--config=")
            .or_else(|| arg.strip_prefix("-c").filter(|_| !arg.starts_with("--")));
        if glued.is_some_and(contradicts) {
            continue;
        }
        kept.push(arg.clone());
    }
    kept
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
    turn_start_request_with(id, thread_id, &text.into(), &[], policy)
}

/// The two levels there were before the sandboxed ones, for tests.
#[cfg(test)]
pub(super) fn full_if(yolo: bool) -> CodexAccess {
    CodexAccess::requested(None, yolo)
}

/// A turn policy for tests (shared by the rpc and driver suites).
#[cfg(test)]
pub(super) fn policy_for(headless: bool, yolo: bool) -> TurnPolicy {
    TurnPolicy::new(headless, LiveCodexAccess::new(full_if(yolo)))
}

/// [`turn_start_request`] with attached uploads as `localImage` items.
pub(super) fn turn_start_request_with(
    id: u64,
    thread_id: &str,
    prompt: &Prompt,
    images: &[crate::session::images::ImageInput],
    policy: &TurnPolicy,
) -> Value {
    let mut params = json!({
        "threadId": thread_id,
        "clientUserMessageId": prompt.uuid,
        "input": crate::session::images::codex_input(&prompt.text, images)
    });
    if let Some(posture) = policy.turn_posture() {
        posture.stamp(&mut params);
    }
    super::extras::stamp_turn(&mut params, policy.collaboration.as_deref());
    json!({ "jsonrpc": "2.0", "id": id, "method": "turn/start", "params": params })
}

/// `turn/steer`: add input to the RUNNING turn. `expectedTurnId` is a
/// precondition the server checks.
/// Attached uploads ride as `localImage` items ahead of the text.
pub(super) fn turn_steer_request_with(
    id: u64,
    thread_id: &str,
    turn_id: &str,
    prompt: &Prompt,
    images: &[crate::session::images::ImageInput],
) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "turn/steer",
        "params": {
            "threadId": thread_id,
            "expectedTurnId": turn_id,
            "clientUserMessageId": prompt.uuid,
            "input": crate::session::images::codex_input(&prompt.text, images)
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

    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use tokio::process::Command;

    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    #[test]
    fn thread_fork_request_bootstraps_like_a_start() {
        let fork = CodexFork {
            thread: "src".into(),
            last_turn_id: Some("t1".into()),
        };
        let req = thread_fork_request(&fork, "/w", true, CodexAccess::Full, false);
        assert_eq!(req["method"], "thread/fork");
        assert_eq!(req["id"], 101, "the id-101 handler captures the new thread");
        assert_eq!(req["params"]["threadId"], "src");
        assert_eq!(req["params"]["lastTurnId"], "t1");
        assert_eq!(req["params"]["cwd"], "/w");
        assert_eq!(
            req["params"]["sandbox"],
            thread_start_request("/w", true, CodexAccess::Full)["params"]["sandbox"]
        );
        let whole = thread_fork_request(
            &CodexFork {
                thread: "src".into(),
                last_turn_id: None,
            },
            "/w",
            true,
            CodexAccess::Ask,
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
        send(&mut w, thread_start_request(&cwd, true, full_if(yolo))).await?;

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
        let req = thread_start_request("/tmp/wt", true, CodexAccess::Full);
        assert_eq!(req["method"], "thread/start");
        assert_eq!(req["params"]["cwd"], "/tmp/wt");
        assert_eq!(req["params"]["sandbox"], "danger-full-access");
        assert_eq!(req["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn headless_unbypassed_thread_start_sends_neither_param() {
        let req = thread_start_request("/tmp/wt", true, CodexAccess::Ask);
        // Byte-for-byte what we sent before the bypass existed: codex keeps
        // whatever its own config resolves for this cwd.
        assert_eq!(req["params"], json!({ "cwd": "/tmp/wt" }));
    }

    #[test]
    fn hybrid_thread_start_is_untouched_even_when_bypassed() {
        // Hybrid's bypass is real at the source (the thread-owning TUI carries
        // `--dangerously-bypass-approvals-and-sandbox`); ours must not intrude.
        assert_eq!(
            thread_start_request("/tmp/wt", false, CodexAccess::Full)["params"],
            json!({ "cwd": "/tmp/wt" })
        );
    }

    /// The resume path skips `thread/start` entirely — without this a resumed
    /// bypassed worker silently comes back sandboxed.
    #[test]
    fn headless_bypassed_thread_resume_carries_the_same_override() {
        let req = thread_resume_request("th_1", true, CodexAccess::Full, false);
        assert_eq!(req["method"], "thread/resume");
        assert_eq!(req["params"]["threadId"], "th_1");
        assert_eq!(req["params"]["sandbox"], "danger-full-access");
        assert_eq!(req["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn headless_unbypassed_thread_resume_sends_neither_param() {
        assert_eq!(
            thread_resume_request("th_1", true, CodexAccess::Ask, false)["params"],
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
        let live = LiveCodexAccess::new(full_if(true));
        let p = TurnPolicy::new(true, live.clone());
        assert_eq!(
            turn_start_request(1, "th", "a", &p)["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );

        // yolo → ask: re-tighten explicitly, rather than leaving the thread at
        // danger-full-access while the UI reports "ask".
        live.set(full_if(false));
        let req = turn_start_request(2, "th", "b", &p);
        assert_eq!(
            req["params"]["sandboxPolicy"],
            json!({ "type": "workspaceWrite" })
        );
        assert_eq!(req["params"]["approvalPolicy"], "on-request");

        // …and back again.
        live.set(full_if(true));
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
        let live = LiveCodexAccess::new(full_if(false));
        let p = TurnPolicy::new(true, live.clone());
        let mut sent = turn_start_request(1, "th", "a", &p)["params"].take();
        assert!(sent["clientUserMessageId"].take().is_string());
        assert_eq!(
            sent,
            json!({ "threadId": "th", "clientUserMessageId": null,
                "input": [ { "type": "text", "text": "a" } ] })
        );

        // Granted live: now — and only now — we own the posture, in both
        // directions, because we can no longer restore the unknown default.
        live.set(full_if(true));
        assert_eq!(
            turn_start_request(2, "th", "b", &p)["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );
        live.set(full_if(false));
        assert_eq!(
            turn_start_request(3, "th", "c", &p)["params"]["sandboxPolicy"],
            json!({ "type": "workspaceWrite" })
        );
    }

    // ── The sandboxed levels ───────────────────────────────────────────────

    /// Start, resume, fork, turn and settings update of a headless session all
    /// say the same thing, whichever level it is at.
    #[test]
    fn a_sandboxed_level_is_stated_everywhere_a_headless_session_can_say_it() {
        let fork = CodexFork {
            thread: "src".into(),
            last_turn_id: None,
        };
        for (access, mode, policy, approval, reviewer) in [
            (
                CodexAccess::ReadOnly,
                "read-only",
                "readOnly",
                "on-request",
                json!("user"),
            ),
            (
                CodexAccess::Workspace,
                "workspace-write",
                "workspaceWrite",
                "never",
                Value::Null,
            ),
        ] {
            for req in [
                thread_resume_request("th", true, access, true),
                thread_fork_request(&fork, "/w", true, access, true),
            ] {
                assert_eq!(req["params"]["sandbox"], mode);
                assert_eq!(req["params"]["approvalPolicy"], approval);
                assert_eq!(req["params"]["approvalsReviewer"], reviewer);
            }
            let live = TurnPolicy::new(true, LiveCodexAccess::new(access));
            for req in [
                turn_start_request(1, "th", "a", &live),
                access_update_request(2, "th", &live).unwrap(),
            ] {
                // Nothing beside the tag: extra roots and network stay off
                // whatever the user's own Codex configuration opens.
                assert_eq!(req["params"]["sandboxPolicy"], json!({ "type": policy }));
                assert_eq!(req["params"]["approvalPolicy"], approval);
                assert_eq!(req["params"]["approvalsReviewer"], reviewer);
            }
            assert!(!live.bypassing(), "its approvals are not auto-accepted");
        }
    }

    #[test]
    fn a_new_thread_never_starts_able_to_write_at_a_sandboxed_level() {
        for (access, approval) in [
            (CodexAccess::ReadOnly, "on-request"),
            (CodexAccess::Workspace, "never"),
        ] {
            let params = &thread_start_request("/w", true, access)["params"];
            assert_eq!(params["sandbox"], "read-only");
            assert_eq!(params["approvalPolicy"], approval);
        }
        let own = CodexAccess::Workspace;
        for request in [
            thread_start_request("/w", true, own),
            thread_resume_request("th", true, own, true),
        ] {
            assert_eq!(
                request["params"]["config"],
                json!({"sandbox_workspace_write.network_access": false,
                    "sandbox_workspace_write.writable_roots": []})
            );
        }
    }

    #[test]
    fn ask_is_stated_on_a_thread_that_was_at_another_level() {
        let params = &thread_resume_request("th", true, CodexAccess::Ask, true)["params"];
        assert_eq!(params["sandbox"], "workspace-write");
        assert_eq!(params["approvalPolicy"], "on-request");
    }

    #[test]
    fn a_switch_to_a_sandboxed_level_reaches_the_next_turn() {
        let live = LiveCodexAccess::new(CodexAccess::Full);
        let policy = TurnPolicy::new(true, live.clone());
        live.set(CodexAccess::ReadOnly);
        let req = turn_start_request(1, "th", "a", &policy);
        assert_eq!(
            req["params"]["sandboxPolicy"],
            json!({ "type": "readOnly" })
        );
        assert_eq!(req["params"]["approvalPolicy"], "on-request");
    }

    #[test]
    fn a_terminal_carries_the_level_in_its_argv() {
        assert!(access_args(CodexAccess::Ask).is_empty());
        assert_eq!(
            access_args(CodexAccess::Full),
            ["--dangerously-bypass-approvals-and-sandbox"]
        );
        assert_eq!(
            access_args(CodexAccess::ReadOnly),
            [
                "--sandbox",
                "read-only",
                "--ask-for-approval",
                "on-request",
                "-c",
                "approvals_reviewer=\"user\""
            ]
        );
        assert_eq!(
            access_args(CodexAccess::Workspace),
            [
                "--sandbox",
                "workspace-write",
                "--ask-for-approval",
                "never",
                "-c",
                "sandbox_workspace_write.network_access=false",
                "-c",
                "sandbox_workspace_write.writable_roots=[]"
            ]
        );
    }

    #[test]
    fn a_profile_cannot_argue_with_a_sandboxed_level() {
        let args: Vec<String> = [
            "-p",
            "work",
            "--sandbox",
            "danger-full-access",
            "-anever",
            "--dangerously-bypass-approvals-and-sandbox",
            "--add-dir=/etc",
            "-c",
            "sandbox_workspace_write.network_access=true",
            "--config=approval_policy=\"never\"",
            "-capprovals_reviewer=\"auto_review\"",
            "-c",
            "model=\"gpt-5.5\"",
            "--search",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            args_within(CodexAccess::Workspace, &args),
            ["-p", "work", "-c", "model=\"gpt-5.5\"", "--search"]
        );
        for untouched in [CodexAccess::Ask, CodexAccess::Full] {
            assert_eq!(args_within(untouched, &args), args);
        }
    }
}
