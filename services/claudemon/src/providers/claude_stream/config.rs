//! Spawn configuration and CLI protocol facts: [`SpawnConfig`], the
//! `system/init`-learned [`CliProtocol`], the user-message frame it shapes,
//! env-var defaults, and the cached `claude --version` probe.

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::process::Command;

use crate::providers::Facade;
use crate::session::store::{Delivery, MessageSender};

/// Spawn-time settings for a stream session (the `/sessions/spawn-managed`
/// payload slice this driver consumes). Serializable because an agent shim
/// records it, so a later engine can drive the same CLI again.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SpawnConfig {
    pub session_id: String,
    pub cwd: String,
    /// Resolved `claude` binary (falls back to `"claude"` upstream).
    pub bin: String,
    pub model: Option<String>,
    /// Reasoning-effort level (`--effort <level>`: `low`/`medium`/`high`/
    /// `xhigh`/`max`). Applied at spawn; a live change rides the CLI's
    /// `apply_flag_settings {effortLevel}` control request instead (see the
    /// model-switch arm of the driver loop).
    pub effort: Option<String>,
    /// Claude's own `--permission-mode` vocabulary (`acceptEdits`, `plan`, …).
    pub permission_mode: Option<String>,
    /// Resume this prior session id (`--resume <id>`) instead of pinning a
    /// fresh one (`--session-id <session_id>`).
    pub resume: Option<String>,
    /// With `resume`: fork it into this NEW session (`--fork-session`, pinned
    /// to `session_id`) instead of continuing the original.
    pub fork_session: bool,
    /// With `fork_session`: keep the source's history only up to and
    /// including this transcript entry uuid (`--resume-session-at`).
    pub resume_at: Option<String>,
    /// Extra argv appended verbatim (escape hatch for new CLI flags).
    pub extra_args: Vec<String>,
    /// Extra env vars merged on top of the daemon's environment (e.g. a Claude
    /// profile's `CLAUDE_CONFIG_DIR`) — same semantics as the PTY spawn's `env`.
    pub env: HashMap<String, String>,
    /// Skip approvals at the source (`--dangerously-skip-permissions`) AND
    /// auto-answer any `can_use_tool` that still arrives.
    pub yolo: bool,
    pub facade: Facade,
    /// This session goes on in a copy of a conversation started outside
    /// Workspacer (see `daemon::outside`): every launch of it says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside: Option<crate::daemon::outside::Source>,
}

/// The protocol facts that decide which optional stream-json fields we may
/// send, learned from the `system/init` frame, plus the uuids we stamped on
/// our own user messages so an interrupt receipt can be matched against them.
#[derive(Debug, Default)]
pub struct CliProtocol {
    /// `claude_code_version`, as `(major, minor, patch)`.
    pub(super) version: Option<(u32, u32, u32)>,
    /// `system/init.capabilities` (CLI ≥ 2.1.205); empty until init or on an
    /// older CLI.
    pub(super) capabilities: Vec<String>,
    /// Most recent user-message uuids we sent, oldest first, bounded by
    /// [`SENT_UUIDS_KEPT`].
    pub(super) sent: VecDeque<SentMessage>,
    /// Whether a `system/init` has been seen at all. Until then nothing is
    /// known about the CLI — not even whether a turn is running — so no
    /// optional field is sent and nothing is interrupted (see [`user_frame`]).
    pub(super) observed_init: bool,
    /// We just interrupted an older CLI on behalf of a `now` message and wrote
    /// that message right behind it. The aborted turn's `result` is then not
    /// the end of work — our message's turn follows — so its Idle is
    /// swallowed instead of flashing the session idle (see `handle_line`).
    pub(super) fallback_interrupt_owed: bool,
    /// The model and effort the CLI confirmed switching to since its launch:
    /// with them, a fork runs exactly as this session does (see [`super::ask`]).
    pub(super) live_model: Option<String>,
    pub(super) live_effort: Option<String>,
}

/// The first CLI whose `priority: "now"` + `origin: {kind: "human"}` moves
/// background-capable work aside instead of only interrupting (Agent SDK
/// reference, `SDKUserMessage.priority`).
pub(super) const PRIORITY_NOW_MIN_VERSION: (u32, u32, u32) = (2, 1, 286);

/// How many sent uuids an interrupt receipt can be matched against.
pub(super) const SENT_UUIDS_KEPT: usize = 64;

/// A user message we wrote to the CLI.
#[derive(Debug)]
pub(super) struct SentMessage {
    uuid: String,
    mid_turn: bool,
}

impl CliProtocol {
    pub(in crate::providers) fn observe_init(&mut self, init: &Value) {
        self.observed_init = true;
        if let Some(version) = init
            .get("claude_code_version")
            .and_then(Value::as_str)
            .and_then(parse_cli_version)
        {
            self.version = Some(version);
        }
        if let Some(caps) = init.get("capabilities").and_then(Value::as_array) {
            self.capabilities = caps
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
    }

    pub(in crate::providers) fn has_capability(&self, name: &str) -> bool {
        self.capabilities.iter().any(|c| c == name)
    }

    /// Whether `priority` / `origin` on a user message mean what we intend.
    ///
    /// The version is the primary gate: a parseable `claude_code_version`
    /// decides on its own. Only when the version is missing or unparseable
    /// does the `interrupt_send_now_v1` capability vouch for it — it is not in
    /// the published SDK reference, but CLI 2.1.299's init frame advertises it
    /// (observed live 2026-10-13, beside `interrupt_receipt_v1`,
    /// `interrupt_cancel_queued_v1` and `msg_lifecycle_v1`), and its bundled
    /// description is the send-now behaviour itself.
    pub(super) fn priority_supported(&self) -> bool {
        match self.version {
            Some(version) => version >= PRIORITY_NOW_MIN_VERSION,
            None => self.has_capability("interrupt_send_now_v1"),
        }
    }

    /// Whether `uuid` names a message we sent (within [`SENT_UUIDS_KEPT`]).
    pub(in crate::providers) fn sent_by_us(&self, uuid: &str) -> bool {
        self.sent.iter().any(|s| s.uuid == uuid)
    }

    /// Whether that message was written while a turn was already running.
    pub(in crate::providers) fn sent_mid_turn(&self, uuid: &str) -> bool {
        self.sent.iter().any(|s| s.uuid == uuid && s.mid_turn)
    }

    /// Note a message as it is written; `mid_turn` is whether a turn was
    /// running just before it (never for one that starts or resumes a
    /// session).
    pub(in crate::providers) fn remember_sent(&mut self, uuid: String, mid_turn: bool) {
        if self.sent.len() == SENT_UUIDS_KEPT {
            self.sent.pop_front();
        }
        self.sent.push_back(SentMessage { uuid, mid_turn });
    }

    /// The uuids in an interrupt receipt list that are messages WE sent; the
    /// CLI may list uuids it enqueued itself (scheduled triggers), which are
    /// not ours to reason about.
    pub(in crate::providers) fn ours(&self, list: Option<&Value>) -> Vec<String> {
        list.and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|u| self.sent_by_us(u))
            .map(str::to_owned)
            .collect()
    }
}

/// `"2.1.296"` (tolerating a `-suffix`) → `(2, 1, 296)`.
pub(in crate::providers) fn parse_cli_version(raw: &str) -> Option<(u32, u32, u32)> {
    let core = raw.trim().split(['-', '+', ' ']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// One chat message as a stream-json user frame, and whether the CLI must be
/// interrupted first for it to land the way `delivery` asks.
///
/// Every frame carries a fresh `uuid` (interrupt receipts name messages by
/// it). On a CLI that understands priorities, `steer` is an explicit
/// `priority: "next"` and `now` is `priority: "now"` — plus
/// `origin: {kind: "human"}` only when a person sent it; an agent's `now`
/// must not claim to be the user. On a CLI known NOT to understand them both
/// fields are omitted (absent priority already means "next") and `now` on a
/// busy session becomes an interrupt followed by the message.
///
/// Before any `system/init` the CLI is unknown, and the first turn may not
/// even have started: an interrupt then aborts that turn as soon as it starts
/// and the messages in it get no response (SDK reference,
/// `SDKControlInterruptResponse`). So a pre-init `now` is sent plain — no
/// priority, no interrupt — and is read as soon as running tools finish.
pub(super) fn user_frame(
    text: &str,
    uuid: &str,
    delivery: Delivery,
    sender: MessageSender,
    protocol: &CliProtocol,
    busy: bool,
) -> (bool, Value) {
    let mut frame = json!({
        "type": "user",
        "uuid": uuid,
        "message": { "role": "user", "content": [ { "type": "text", "text": text } ] }
    });
    if !protocol.observed_init {
        return (false, frame);
    }
    if protocol.priority_supported() {
        match delivery {
            Delivery::Steer => frame["priority"] = json!("next"),
            Delivery::Now => {
                frame["priority"] = json!("now");
                if sender == MessageSender::Human {
                    frame["origin"] = json!({ "kind": "human" });
                }
            }
        }
        return (false, frame);
    }
    (delivery == Delivery::Now && busy, frame)
}

/// The env var that opts a headless session into Claude Code's task tools
/// (`TaskCreate` / `TaskGet` / `TaskUpdate` / `TaskList`). Without it they are
/// ABSENT on Opus/Sonnet/Haiku 5.5 and any model id the CLI doesn't recognise,
/// so the session plan would never fill.
pub(crate) const TODO_TOOLS_ENV: &str = "CLAUDE_CODE_ENABLE_TODO_TOOLS";

/// The `(key, value)` to add to the child's environment, or `None` when the
/// caller (spawn `env`, e.g. a profile) or the daemon's own environment
/// already chose a value — a user's explicit `0` must win.
pub(crate) fn todo_tools_env(
    spawn_env: &HashMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<(&'static str, &'static str)> {
    env_default(TODO_TOOLS_ENV, "1", spawn_env, inherited)
}

/// The env var that turns on file checkpoints for a headless session, which
/// `rewind_files` restores from. Interactive Claude Code checkpoints by
/// default; print mode only with this set (the Agent SDK's
/// `enableFileCheckpointing` sets exactly this, to `"true"`).
pub(super) const FILE_CHECKPOINTING_ENV: &str = "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING";

/// [`FILE_CHECKPOINTING_ENV`] on, unless the caller or the daemon's own
/// environment chose a value (and `CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING`
/// still wins inside the CLI).
pub(super) fn file_checkpointing_env(
    spawn_env: &HashMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<(&'static str, &'static str)> {
    env_default(FILE_CHECKPOINTING_ENV, "true", spawn_env, inherited)
}

pub(super) fn env_default(
    key: &'static str,
    value: &'static str,
    spawn_env: &HashMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<(&'static str, &'static str)> {
    (!spawn_env.contains_key(key) && inherited.is_none()).then_some((key, value))
}

/// How long a failed version probe is trusted before the next spawn retries.
pub(super) const VERSION_PROBE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
pub(super) enum ProbeState {
    Known(Option<(u32, u32, u32)>),
    Failed(std::time::Instant),
}

/// The CLI's `(major, minor, patch)` from `<bin> --version` (~40 ms).
///
/// Cached per resolved binary FILE `(canonical path, mtime, size)`, so an
/// update in place re-probes. A failed or timed-out probe is not cached as an
/// answer: it is retried after [`VERSION_PROBE_RETRY`]. Concurrent spawns of
/// one binary share a single probe. The probe runs in the session's own cwd
/// with the session's env (a profile's `PATH` / `CLAUDE_CONFIG_DIR` apply),
/// never in the daemon's directory. `None` when it cannot be learned.
pub(crate) async fn cli_version(
    bin: &str,
    cwd: &str,
    env: &HashMap<String, String>,
) -> Option<(u32, u32, u32)> {
    type Slot = Arc<tokio::sync::Mutex<Option<ProbeState>>>;
    static SLOTS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Slot>>> =
        std::sync::OnceLock::new();
    let key = probe_key(bin, env);
    let slot = SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(key)
        .or_default()
        .clone();
    let mut state = slot.lock().await;
    match *state {
        Some(ProbeState::Known(version)) => return version,
        Some(ProbeState::Failed(at)) if at.elapsed() < VERSION_PROBE_RETRY => return None,
        _ => {}
    }
    let probe = async {
        let out = Command::new(bin)
            .arg("--version")
            .current_dir(cwd)
            .envs(env)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .scrub_host_authority()
            .no_console_window()
            .output()
            .await
            .ok()?;
        out.status
            .success()
            .then(|| parse_cli_version(&String::from_utf8_lossy(&out.stdout)))
            .flatten()
    };
    let version = tokio::time::timeout(std::time::Duration::from_secs(5), probe)
        .await
        .ok()
        .flatten();
    *state = Some(match version {
        Some(v) => ProbeState::Known(Some(v)),
        None => ProbeState::Failed(std::time::Instant::now()),
    });
    version
}

/// The cache key for a binary: its resolved file's canonical path, mtime and
/// size; the bare spelling when it cannot be resolved.
pub(super) fn probe_key(bin: &str, env: &HashMap<String, String>) -> String {
    which_bin(bin, env)
        .and_then(|p| std::fs::canonicalize(p).ok())
        .and_then(|p| {
            let meta = std::fs::metadata(&p).ok()?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            Some(format!("{}|{mtime}|{}", p.display(), meta.len()))
        })
        .unwrap_or_else(|| bin.to_string())
}

/// `bin` as a path: itself when it names one, else its first hit on the
/// session's `PATH` (the spawn env's, else the daemon's).
pub(super) fn which_bin(bin: &str, env: &HashMap<String, String>) -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(bin);
    if path.components().count() > 1 {
        return Some(path.to_path_buf());
    }
    let search = env
        .get("PATH")
        .map_or_else(crate::search_path::current, std::ffi::OsString::from);
    std::env::split_paths(&search)
        .map(|dir| dir.join(bin))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::claude_stream::*;

    use serde_json::json;

    /// The version probe runs in the session's cwd with its env (never the
    /// daemon's directory), re-probes a binary that changed on disk, and
    /// retries a failure instead of caching it.
    #[cfg(unix)]
    #[tokio::test]
    async fn version_probe_runs_in_the_session_and_rekeys_on_change() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("claudemon-probe-{}", uuid::Uuid::new_v4()));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let bin = dir.join("claude");
        let write = |body: &str| {
            std::fs::write(&bin, body).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        write(
            "#!/bin/sh\necho \"$PROBE_TAG\" > \"$PWD/probe-ran\"\necho '2.1.250 (Claude Code)'\n",
        );
        let env = HashMap::from([("PROBE_TAG".to_string(), "session-env".to_string())]);
        let cwd = work.to_string_lossy().into_owned();
        let bin_s = bin.to_string_lossy().into_owned();
        let before = probe_key(&bin_s, &env);
        assert_eq!(cli_version(&bin_s, &cwd, &env).await, Some((2, 1, 250)));
        assert_eq!(
            std::fs::read_to_string(work.join("probe-ran"))
                .unwrap()
                .trim(),
            "session-env"
        );
        let daemon_cwd = std::env::current_dir().unwrap();
        assert!(!daemon_cwd.join("probe-ran").exists());
        // An update in place is a new key, probed afresh.
        write("#!/bin/sh\necho '2.1.299 (Claude Code) updated'\n");
        assert_ne!(probe_key(&bin_s, &env), before);
        assert_eq!(cli_version(&bin_s, &cwd, &env).await, Some((2, 1, 299)));
        // A failure is remembered only briefly, as a failure.
        let broken = dir.join("broken").to_string_lossy().into_owned();
        assert_eq!(cli_version(&broken, &cwd, &env).await, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn checkpointing_is_on_unless_someone_chose() {
        let none = HashMap::new();
        assert_eq!(
            file_checkpointing_env(&none, None),
            Some(("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true"))
        );
        let chosen = HashMap::from([(FILE_CHECKPOINTING_ENV.to_string(), "0".to_string())]);
        assert_eq!(file_checkpointing_env(&chosen, None), None);
        assert_eq!(file_checkpointing_env(&none, Some("false".into())), None);
    }

    #[test]
    fn todo_tools_env_opts_in_without_clobbering_a_users_choice() {
        let none = HashMap::new();
        assert_eq!(
            todo_tools_env(&none, None),
            Some(("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1"))
        );
        let mut profile = HashMap::new();
        profile.insert("CLAUDE_CODE_ENABLE_TODO_TOOLS".to_string(), "0".to_string());
        assert_eq!(todo_tools_env(&profile, None), None);
        assert_eq!(todo_tools_env(&none, Some("0".into())), None);
    }

    fn init(version: &str, caps: Value) -> CliProtocol {
        let mut totals = StreamTotals::default();
        translate(
            &json!({ "type": "system", "subtype": "init", "claude_code_version": version, "capabilities": caps }),
            &mut totals,
        );
        totals.protocol
    }

    #[test]
    fn cli_version_parses_and_tolerates_suffixes() {
        assert_eq!(parse_cli_version("2.1.296"), Some((2, 1, 296)));
        assert_eq!(parse_cli_version("2.1.300-beta.1"), Some((2, 1, 300)));
        assert_eq!(parse_cli_version("2.1"), None);
        assert_eq!(parse_cli_version("next"), None);
    }

    #[test]
    fn user_frames_carry_a_uuid_and_priority_only_where_the_cli_supports_it() {
        let human = MessageSender::Human;
        let modern = init("2.1.296", json!(["interrupt_receipt_v1"]));
        let (interrupt, steer) = user_frame("hi", "u-1", Delivery::Steer, human, &modern, true);
        assert!(!interrupt);
        assert_eq!(
            steer,
            json!({ "type": "user", "uuid": "u-1", "priority": "next",
                "message": { "role": "user", "content": [ { "type": "text", "text": "hi" } ] } })
        );
        let (interrupt, now) = user_frame("stop", "u-2", Delivery::Now, human, &modern, true);
        assert!(!interrupt, "a send-now CLI needs no separate interrupt");
        assert_eq!(now["priority"], "now");
        assert_eq!(now["origin"], json!({ "kind": "human" }));
        assert_eq!(now["uuid"], "u-2");
        // An agent's `now` keeps the priority but never claims the user.
        let (_, agent) = user_frame(
            "stop",
            "u-7",
            Delivery::Now,
            MessageSender::Agent,
            &modern,
            true,
        );
        assert_eq!(agent["priority"], "now");
        assert!(agent.get("origin").is_none());

        // Older than 2.1.286: no priority/origin.
        let older = init("2.1.250", json!(["interrupt_receipt_v1"]));
        let (interrupt, steer) = user_frame("hi", "u-3", Delivery::Steer, human, &older, true);
        assert!(!interrupt);
        assert!(steer.get("priority").is_none() && steer.get("origin").is_none());
        assert_eq!(steer["uuid"], "u-3");
        let (interrupt, now) = user_frame("stop", "u-4", Delivery::Now, human, &older, true);
        assert!(interrupt, "busy + unsupported `now` interrupts first");
        assert!(now.get("priority").is_none() && now.get("origin").is_none());
        let (interrupt, _) = user_frame("go", "u-5", Delivery::Now, human, &older, false);
        assert!(!interrupt, "an idle session has no turn to interrupt");

        // Before any init the CLI is unknown and its first turn may not have
        // started: a `now` goes plain — never an interrupt that would abort
        // the first turn and leave both messages unanswered.
        let unknown = CliProtocol::default();
        let (interrupt, frame) = user_frame("hi", "u-6", Delivery::Now, human, &unknown, true);
        assert!(!interrupt);
        assert!(frame.get("priority").is_none() && frame.get("origin").is_none());

        // The version is the primary gate; the capability only vouches when
        // there is no parseable version.
        assert!(init("dev", json!(["interrupt_send_now_v1"])).priority_supported());
        assert!(!init("2.1.250", json!(["interrupt_send_now_v1"])).priority_supported());
        assert!(!init("dev", json!([])).priority_supported());
    }

    #[test]
    fn interrupt_receipts_match_only_our_own_uuids() {
        let mut protocol = CliProtocol::default();
        protocol.remember_sent("ours".into(), false);
        assert_eq!(
            protocol.ours(Some(&json!(["scheduled-trigger", "ours"]))),
            vec!["ours".to_string()]
        );
        assert!(protocol.ours(None).is_empty());
        for n in 0..SENT_UUIDS_KEPT {
            protocol.remember_sent(format!("u{n}"), false);
        }
        assert!(
            protocol.ours(Some(&json!(["ours"]))).is_empty(),
            "the remembered set is bounded"
        );
    }
}
