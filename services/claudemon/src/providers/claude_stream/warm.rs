//! Resume pre-warm: a paused Claude stream session's `--resume` CLI started
//! before its next message, so the message does not wait for the CLI to boot.
//!
//! A pre-warmed CLI is held out of sight. It has no row and no driver,
//! nothing is written to it, and nothing it prints is read, until a
//! `/sessions/spawn-managed` for the same session presents the pre-warm's
//! token (`SpawnManagedPayload::warm`) and asks for exactly the launch
//! configuration it was started with. Then [`super::spawn_session`] drives it
//! instead of starting another. Anything else that names the session
//! (another configuration, no token, a PTY spawn) discards it first, so two
//! CLIs never resume one session.
//!
//! It runs under an agent shim exactly as the cold resume it stands in for
//! would, so once adopted it survives an engine restart (an app update) like
//! any launched session. Until then its shim record says it is a pre-warm
//! ([`super::driver::prewarm_record`]): a later engine kills it instead of
//! reattaching it, and its shim kills it if the engine goes away (see
//! [`workspacer_shim::PREWARM_FILE`]). Adoption rewrites the record and
//! drops the mark. A shim too old to know the mark
//! ([`workspacer_shim::ShimInfo::prewarm`] false) would wind the CLI down
//! when the engine goes, so a pre-warm under one is killed and refused
//! (`reason: "old-shim"`).
//!
//! **Killed, never wound down.** The CLI appends a record to its session's
//! transcript when it exits on its own (stdin closed, or SIGTERM), even
//! with no turn taken. Every way an unclaimed pre-warm ends that this
//! engine controls kills it outright: discard, expiry, replacement, a
//! dropped slot, engine shutdown. A claimed one is its spawn's: neither
//! discard nor expiry touches it; adopted, it is the session's CLI and ends
//! as any session's does; not adopted (another configuration, its CLI gone,
//! adoption failing, or its spawn failing), it is killed outright the same
//! way. Where the engine itself dies, the tie does it: the shim (above),
//! or for a CLI not under a shim the OS (Linux `PR_SET_PDEATHSIG`, a Windows
//! kill-on-close job). Elsewhere (macOS) an unshimmed CLI would see its stdin
//! close and exit on its own, so a pre-warm that cannot run under a shim
//! there is refused (`reason: "unshimmed"`). What remains: the shim itself
//! crashing on macOS (its agent's stdin closes).
//!
//! A few are held at once ([`MAX_WARM`], one per session): one per hub
//! client (a bus connection: an app instance or a remote client, not a
//! window), and the hub caps them. Each is keyed by its token, so a discard
//! meant for one never takes a newer pre-warm of the same session, and a
//! discard that arrives before its pre-warm does is remembered, so that
//! pre-warm is refused when it lands. Each one is also discarded after its
//! TTL if nothing claims it.
//!
//! **Worktree maintenance.** A pre-warm takes the worktree admission a
//! launch in its directory takes, and holds it only until it is listed
//! ([`WarmSlot::held`], `GET /sessions/prewarm/held`), exactly as a launch holds
//! it only until its row is registered. Worktree cleanup reads that list
//! under its maintenance lease beside the session rows, so it never reaps a
//! directory a pre-warmed CLI runs in, and a pre-warm never blocks
//! maintenance for longer than a launch does.
//!
//! A session whose settings or plugins configure a `SessionStart` hook is
//! never pre-warmed ([`session_start_hook`]): the hook would run for a
//! session the user may never send to.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt;
use serde_json::Value;

use super::SpawnConfig;
use crate::agent_shim::AgentProcess;
use crate::daemon::WorktreeAdmission;

/// How long an unclaimed pre-warm is kept. The hub discards it sooner (when
/// the user looks elsewhere); this is the engine's own backstop.
pub const WARM_TTL: Duration = Duration::from_secs(10 * 60);

/// The most pre-warms held at once; a new one past it replaces the oldest
/// unclaimed one. The hub holds fewer; this is the engine's own backstop.
pub(crate) const MAX_WARM: usize = 4;

/// How many tokens discarded before their pre-warm arrived are remembered.
const CANCELLED_MEMORY: usize = 16;

struct Entry {
    session: String,
    token: String,
    /// The launch configuration it was started with, as recorded.
    fingerprint: Value,
    serial: u64,
    /// A spawn presented this entry's token: only that spawn may drive it,
    /// and neither the TTL nor a discard applies any more.
    claimed: bool,
    started: Instant,
    /// `None` while the CLI is still starting.
    process: Option<AgentProcess>,
    /// Where the CLI runs, listed for worktree cleanup ([`WarmSlot::held`]).
    cwd: String,
}

impl Drop for Entry {
    /// However an entry goes (discarded, replaced, expired, or dropped with
    /// the engine), a CLI still in it is killed outright.
    fn drop(&mut self) {
        if let Some(process) = self.process.take() {
            process.kill();
        }
    }
}

#[derive(Default)]
struct Slot {
    /// Oldest first.
    entries: Vec<Entry>,
    serial: u64,
    /// Tokens discarded before their pre-warm was held.
    cancelled: VecDeque<String>,
}

/// The engine's pre-warmed CLIs, shared by every clone of the store.
#[derive(Clone, Default)]
pub struct WarmSlot {
    slot: Arc<Mutex<Slot>>,
    changed: Arc<tokio::sync::Notify>,
}

/// A CLI the pre-warm handed to a spawn.
pub(crate) struct Adopted {
    pub(crate) process: AgentProcess,
    /// When the pre-warm started it.
    pub(crate) started: Instant,
}

/// Retire every entry in `taken`, saying why.
fn retire_all(taken: Vec<Entry>, why: &'static str) -> bool {
    let any = !taken.is_empty();
    for entry in taken {
        retire(entry, why);
    }
    any
}

impl WarmSlot {
    /// The most recently pre-warmed session held now, if any.
    #[cfg(test)]
    pub(crate) fn session(&self) -> Option<String> {
        let slot = self.slot.lock().unwrap();
        slot.entries.last().map(|entry| entry.session.clone())
    }

    /// Every session pre-warmed now, oldest first.
    pub fn sessions(&self) -> Vec<String> {
        let slot = self.slot.lock().unwrap();
        slot.entries.iter().map(|e| e.session.clone()).collect()
    }

    /// Every pre-warm held now (starting, running, or claimed by a spawn
    /// that has not adopted it yet), as `(session, cwd)`, oldest first:
    /// what worktree cleanup must treat as in use.
    pub fn held(&self) -> Vec<(String, String)> {
        let slot = self.slot.lock().unwrap();
        slot.entries
            .iter()
            .map(|e| (e.session.clone(), e.cwd.clone()))
            .collect()
    }

    /// Hold a starting pre-warm for `session`, discarding any other of the
    /// session and, past [`MAX_WARM`], the oldest unclaimed one. Returns its
    /// serial, for [`Self::fill`], or why it is refused: its token was
    /// discarded already (`cancelled`), or a spawn is driving the session
    /// (`live`).
    fn reserve(
        &self,
        session: &str,
        cwd: &str,
        token: &str,
        fingerprint: Value,
    ) -> Result<u64, &'static str> {
        let (taken, serial) = {
            let mut slot = self.slot.lock().unwrap();
            if let Some(at) = slot.cancelled.iter().position(|t| t == token) {
                slot.cancelled.remove(at);
                return Err("cancelled");
            }
            if slot
                .entries
                .iter()
                .any(|e| e.claimed && e.session == session)
            {
                return Err("live");
            }
            let mut taken = Vec::new();
            let mut at = 0;
            while at < slot.entries.len() {
                if slot.entries[at].session == session {
                    taken.push(slot.entries.remove(at));
                } else {
                    at += 1;
                }
            }
            while slot.entries.len() >= MAX_WARM {
                match slot.entries.iter().position(|e| !e.claimed) {
                    Some(at) => taken.push(slot.entries.remove(at)),
                    None => break,
                }
            }
            slot.serial += 1;
            let serial = slot.serial;
            slot.entries.push(Entry {
                session: session.to_owned(),
                token: token.to_owned(),
                fingerprint,
                serial,
                claimed: false,
                started: Instant::now(),
                process: None,
                cwd: cwd.to_owned(),
            });
            (taken, serial)
        };
        self.changed.notify_waiters();
        retire_all(taken, "replaced");
        Ok(serial)
    }

    /// The pre-warm `serial` started its CLI. Hands the process back when the
    /// entry was discarded meanwhile, for the caller to retire.
    fn fill(&self, serial: u64, process: AgentProcess) -> Option<AgentProcess> {
        let back = {
            let mut slot = self.slot.lock().unwrap();
            match slot.entries.iter_mut().find(|e| e.serial == serial) {
                Some(entry) => {
                    entry.process = Some(process);
                    None
                }
                None => Some(process),
            }
        };
        self.changed.notify_waiters();
        back
    }

    /// The pre-warm `serial` could not start its CLI.
    fn fail(&self, serial: u64) {
        let taken = {
            let mut slot = self.slot.lock().unwrap();
            let at = slot.entries.iter().position(|e| e.serial == serial);
            at.map(|at| slot.entries.remove(at))
        };
        self.changed.notify_waiters();
        drop(taken);
    }

    /// The TTL of pre-warm `serial` ran out: discard it unless a spawn
    /// claimed it first. Returns whether it was discarded.
    pub(crate) fn expire(&self, serial: u64) -> bool {
        let taken = {
            let mut slot = self.slot.lock().unwrap();
            let at = slot
                .entries
                .iter()
                .position(|e| e.serial == serial && !e.claimed);
            at.map(|at| slot.entries.remove(at))
        };
        self.changed.notify_waiters();
        taken.map(|entry| retire(entry, "expired")).is_some()
    }

    /// Discard the pre-warms matching `session` and `token` (each only when
    /// given; neither: all of them). Returns whether one was discarded. A
    /// claimed one is a launch now, not a pre-warm, and is left to its
    /// spawn. A token that matches nothing is remembered, so the pre-warm it
    /// names is refused if it arrives after all.
    pub fn discard(&self, session: Option<&str>, token: Option<&str>) -> bool {
        let taken = {
            let mut slot = self.slot.lock().unwrap();
            let matches = |e: &Entry| {
                session.is_none_or(|s| s == e.session) && token.is_none_or(|t| t == e.token)
            };
            let mut taken = Vec::new();
            let mut at = 0;
            while at < slot.entries.len() {
                if !slot.entries[at].claimed && matches(&slot.entries[at]) {
                    taken.push(slot.entries.remove(at));
                } else {
                    at += 1;
                }
            }
            if let Some(token) = token {
                if taken.is_empty() && !slot.entries.iter().any(|e| e.token == token) {
                    if slot.cancelled.len() >= CANCELLED_MEMORY {
                        slot.cancelled.pop_front();
                    }
                    slot.cancelled.push_back(token.to_owned());
                }
            }
            taken
        };
        self.changed.notify_waiters();
        retire_all(taken, "discarded")
    }

    /// A spawn for `session` is about to start. With the pre-warm's token
    /// the pre-warm is now this spawn's ([`Self::adopt`]); without it any
    /// pre-warm of the session is discarded, so it never runs beside the
    /// spawn's own CLI. Returns whether the spawn claimed one.
    pub fn claim(&self, session: &str, token: Option<&str>) -> bool {
        let (claimed, taken) = {
            let mut slot = self.slot.lock().unwrap();
            let mut claimed = false;
            let mut taken = Vec::new();
            let mut at = 0;
            while at < slot.entries.len() {
                let entry = &mut slot.entries[at];
                if entry.session != session {
                    at += 1;
                } else if !claimed && !entry.claimed && token.is_some_and(|t| t == entry.token) {
                    entry.claimed = true;
                    claimed = true;
                    at += 1;
                } else {
                    taken.push(slot.entries.remove(at));
                }
            }
            (claimed, taken)
        };
        self.changed.notify_waiters();
        retire_all(taken, "superseded");
        claimed
    }

    /// The spawn that claimed `session`'s pre-warm did not start: retire it.
    pub(crate) fn release(&self, session: &str) {
        let taken = {
            let mut slot = self.slot.lock().unwrap();
            let at = slot
                .entries
                .iter()
                .position(|e| e.claimed && e.session == session);
            at.map(|at| slot.entries.remove(at))
        };
        self.changed.notify_waiters();
        if let Some(entry) = taken {
            retire(entry, "its spawn failed");
        }
    }

    /// The claimed pre-warm of `cfg`'s session, when it was started with
    /// exactly `cfg` and its CLI is still running; waits for one still
    /// starting. Any other claimed pre-warm of the session is retired, and
    /// the caller starts its own CLI. An adopted CLI under a shim is
    /// recorded as the session's from here on.
    pub(crate) async fn adopt(
        &self,
        cfg: &SpawnConfig,
        before: &crate::session::evidence::SessionUse,
    ) -> Option<Adopted> {
        let mut entry = loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut slot = self.slot.lock().unwrap();
                let at = slot
                    .entries
                    .iter()
                    .position(|e| e.session == cfg.session_id && e.claimed)?;
                if slot.entries[at].process.is_some() {
                    break slot.entries.remove(at);
                }
            }
            changed.await;
        };
        self.changed.notify_waiters();
        let fingerprint = serde_json::to_value(cfg).unwrap_or(Value::Null);
        if entry.fingerprint != fingerprint {
            retire(entry, "configuration changed");
            return None;
        }
        let mut process = entry.process.take().unwrap();
        if process.exited().now_or_never().is_some() {
            tracing::info!(session = %entry.session, "claude pre-warm: its CLI had exited; starting another");
            process.kill();
            return None;
        }
        // Adoption must hold in full: a record still saying pre-warm would
        // have the next engine kill a driven session, and a mark left behind
        // would have its shim kill it when this engine goes. On any failure
        // the CLI (which has taken no turn) is killed and the spawn starts
        // its own.
        if let Err(error) = process.adopt_prewarm(&super::driver::shim_record(cfg, before)) {
            tracing::warn!(session = %entry.session, %error, "claude pre-warm could not be adopted; starting another");
            process.kill();
            return None;
        }
        Some(Adopted {
            process,
            started: entry.started,
        })
    }
}

/// A spawn-managed request's hold on the pre-warm its token names: unless
/// the spawn gets as far as [`Self::claim`], dropping this discards that
/// pre-warm, so a spawn refused early (a 4xx) never leaves its CLI held
/// until the TTL.
pub(crate) struct WarmClaim {
    slot: WarmSlot,
    token: Option<String>,
}

impl WarmClaim {
    pub(crate) fn new(slot: &WarmSlot, token: Option<&str>) -> Self {
        Self {
            slot: slot.clone(),
            token: token.map(str::to_owned),
        }
    }

    /// [`WarmSlot::claim`] for `session` with this spawn's token.
    pub(crate) fn claim(mut self, session: &str) -> bool {
        let token = self.token.take();
        self.slot.claim(session, token.as_deref())
    }
}

impl Drop for WarmClaim {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            if self.slot.discard(None, Some(&token)) {
                tracing::info!("claude pre-warm discarded: its spawn was refused");
            }
        }
    }
}

/// Take a pre-warm down: killed outright (see the module docs).
fn retire(entry: Entry, why: &'static str) {
    tracing::info!(session = %entry.session, why, "claude pre-warm discarded");
    drop(entry);
}

/// Whether a CLI not under a shim is killed with this engine by the OS:
/// Linux and Windows tie it (see `crate::tied_child`); elsewhere it would
/// see its stdin close and exit on its own, writing to its session.
fn tied_without_a_shim() -> bool {
    cfg!(any(target_os = "linux", windows, test))
}

/// Start `cfg`'s CLI as a pre-warm, beside any of other sessions (one of
/// the same session is replaced), and expire it after `ttl` unless a spawn
/// claims it. `cfg` must be exactly what the later spawn will build, or
/// that spawn starts its own CLI. `admission` (the worktree admission a
/// launch in `cfg.cwd` takes) is released once the pre-warm is listed in
/// [`WarmSlot::held`], where worktree cleanup sees it. Answers `None` once
/// it is held, or why it is not.
pub async fn prewarm(
    slot: &WarmSlot,
    token: &str,
    cfg: SpawnConfig,
    ttl: Duration,
    admission: Option<WorktreeAdmission>,
) -> anyhow::Result<Option<&'static str>> {
    if !tied_without_a_shim() && crate::agent_shim::settings().is_none() {
        return Ok(Some("unshimmed"));
    }
    let fingerprint = serde_json::to_value(&cfg)?;
    let reserved = slot.reserve(&cfg.session_id, &cfg.cwd, token, fingerprint);
    // Listed (or refused): cleanup no longer needs the fence to see it.
    drop(admission);
    let serial = match reserved {
        Ok(serial) => serial,
        Err(reason) => return Ok(Some(reason)),
    };
    let started = Instant::now();
    let record = super::driver::prewarm_record(&cfg);
    match super::driver::spawn_cli_as(&cfg, Some(record)).await {
        Ok(process) if !process.is_shim() && !tied_without_a_shim() => {
            // The shim could not start: nothing would kill this CLI if the
            // engine died.
            slot.fail(serial);
            process.kill();
            return Ok(Some("unshimmed"));
        }
        Ok(process) if process.is_shim() && !process.shim_kills_prewarm() => {
            // A shim that predates the mark would wind this CLI down (and
            // have it write to its session) if the engine died.
            slot.fail(serial);
            process.kill();
            return Ok(Some("old-shim"));
        }
        Ok(process) => {
            if let Some(process) = slot.fill(serial, process) {
                tracing::info!(session = %cfg.session_id, "claude pre-warm discarded while starting");
                process.kill();
                return Ok(Some("cancelled"));
            }
        }
        Err(error) => {
            slot.fail(serial);
            return Err(error);
        }
    }
    tracing::info!(session = %cfg.session_id, provider = "claude", stage = "prewarm_spawned",
        elapsed_ms = started.elapsed().as_millis() as u64, "spawn-timing");
    let slot = slot.clone();
    tokio::spawn(async move {
        tokio::time::sleep(ttl).await;
        slot.expire(serial);
    });
    Ok(None)
}

/// Where a `SessionStart` hook is configured for a Claude CLI started in
/// `cwd` with this environment and these extra arguments, if anywhere: the
/// account's and the project's settings files, managed settings, inline or
/// file `--settings`, `--plugin-dir` plugins and the account's installed
/// plugins. Errs towards finding one: a plugin that is installed but
/// disabled still counts.
pub(crate) fn session_start_hook(
    cwd: &str,
    env: &std::collections::HashMap<String, String>,
    extra_args: &[String],
) -> Option<PathBuf> {
    let configures = |v: &Value| {
        v.pointer("/hooks/SessionStart")
            .is_some_and(|hooks| !hooks.is_null() && hooks != &Value::Array(vec![]))
    };
    let file_configures = |path: &Path| {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|v| configures(&v))
    };
    let values = |flag: &str| -> Vec<String> {
        let eq = format!("{flag}=");
        extra_args
            .iter()
            .enumerate()
            .filter_map(|(i, arg)| match arg.strip_prefix(&eq) {
                Some(value) => Some(value.to_owned()),
                None => (arg == flag)
                    .then(|| extra_args.get(i + 1).cloned())
                    .flatten(),
            })
            .collect()
    };
    for value in values("--settings") {
        match serde_json::from_str::<Value>(&value) {
            Ok(json) if configures(&json) => return Some(PathBuf::from("--settings")),
            Ok(_) => {}
            Err(_) => {
                let path = Path::new(cwd).join(&value);
                if file_configures(&path) {
                    return Some(path);
                }
            }
        }
    }
    let root = env
        .get("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
        .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join(".claude")));
    let project = Path::new(cwd).join(".claude");
    let files = root.iter().map(|r| r.join("settings.json")).chain([
        project.join("settings.json"),
        project.join("settings.local.json"),
        super::driver::managed_settings_path(),
    ]);
    for path in files {
        if file_configures(&path) {
            return Some(path);
        }
    }
    let plugins = values("--plugin-dir")
        .into_iter()
        .map(|dir| Path::new(cwd).join(dir))
        .chain(root.map(|r| r.join("plugins")));
    for dir in plugins {
        if let Some(found) = plugin_hook(&dir, 6) {
            return Some(found);
        }
    }
    None
}

/// A plugin's hook file (`hooks.json`, or a `plugin.json` declaring hooks)
/// under `dir` that names `SessionStart`, searched `depth` levels down.
fn plugin_hook(dir: &Path, depth: usize) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth > 0 {
                if let Some(found) = plugin_hook(&path, depth - 1) {
                    return Some(found);
                }
            }
        } else if matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some("hooks.json" | "plugin.json")
        ) && std::fs::read_to_string(&path)
            .is_ok_and(|text| text.contains("SessionStart"))
        {
            return Some(path);
        }
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::providers::Facade;
    use crate::session::{ConversationStore, SessionStore};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("claudemon-warm-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn lines(&self, name: &str) -> Vec<String> {
            std::fs::read_to_string(self.0.join(name))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        /// The pids of the CLIs started, in order.
        fn starts(&self) -> Vec<i32> {
            self.lines("starts")
                .iter()
                .map(|l| l.parse().unwrap())
                .collect()
        }

        /// The pid of the `n`th CLI started (from 1), once it has.
        async fn started(&self, n: usize) -> i32 {
            assert!(
                settles(|| self.starts().len() >= n).await,
                "CLI {n} never started"
            );
            self.starts()[n - 1]
        }
    }

    /// A stand-in `claude`: records its pid when it starts, and each user
    /// message it reads as `<pid> <n>`, answering each with an assistant
    /// frame and a closing result.
    fn stub(dir: &Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("stub-claude");
        let d = dir.display();
        std::fs::write(
            &path,
            format!(
                r#"#!/bin/sh
case "$1" in --version) echo "2.1.300 (Claude Code)"; exit 0;; esac
echo $$ >> "{d}/starts"
# What the real CLI does on a clean exit: append to the transcript.
trap 'echo $$ >> "{d}/graceful"; exit 0' TERM
n=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      n=$((n+1))
      echo "$$ $n" >> "{d}/received"
      printf '%s\n' '{{"type":"stream_event","event":{{"type":"message_start","message":{{"role":"assistant"}}}}}}'
      printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"done","duration_ms":1,"usage":{{"input_tokens":1,"output_tokens":1}},"total_cost_usd":0.01}}'
      ;;
  esac
done
echo $$ >> "{d}/graceful"
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn config(dir: &Path, sid: &str, bin: &str) -> SpawnConfig {
        SpawnConfig {
            session_id: sid.into(),
            cwd: dir.to_string_lossy().into_owned(),
            bin: bin.into(),
            model: Some("sonnet".into()),
            effort: None,
            permission_mode: None,
            resume: Some(sid.into()),
            fork_session: false,
            resume_at: None,
            extra_args: vec![],
            env: HashMap::new(),
            yolo: false,
            facade: Facade::default(),
            outside: None,
        }
    }

    async fn settles(mut cond: impl FnMut() -> bool) -> bool {
        for _ in 0..500 {
            if cond() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cond()
    }

    fn alive(pid: i32) -> bool {
        // A reaped child is gone; signal 0 only asks whether it exists.
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
            && !std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|stat| stat.split_whitespace().nth(2) == Some("Z"))
    }

    /// What `daemon::spawn` does once a spawn-managed request is admitted:
    /// claim, register, queue the first message, start the driver.
    fn launch(
        store: &SessionStore,
        conv: &ConversationStore,
        cfg: SpawnConfig,
        token: Option<&str>,
        message: &str,
    ) -> bool {
        let claimed = store.warm.claim(&cfg.session_id, token);
        store.register_managed(&cfg.session_id, &cfg.cwd, "claude");
        store.set_transport(&cfg.session_id, crate::session::state::Transport::Stream);
        assert!(store.queue_first_message(&cfg.session_id, message, None));
        super::super::spawn_session(store.clone(), conv.clone(), cfg);
        claimed
    }

    #[tokio::test]
    async fn a_claimed_prewarm_is_driven_and_its_first_message_arrives_once() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let cfg = config(&dir.0, "warm-a", &bin);
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        assert!(settles(|| dir.starts().len() == 1).await);
        assert!(store.get("warm-a").is_none(), "a pre-warm publishes no row");
        assert!(dir.lines("received").is_empty(), "nothing is written to it");

        assert!(
            launch(&store, &conv, cfg, Some("t1"), "hello"),
            "the token claims it"
        );
        let pid = dir.starts()[0];
        assert!(settles(|| dir.lines("received") == vec![format!("{pid} 1")]).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(dir.starts(), vec![pid], "no second CLI started");
        assert_eq!(
            dir.lines("received"),
            vec![format!("{pid} 1")],
            "delivered once"
        );
        assert_eq!(store.warm.session(), None);
        store.terminate_managed("warm-a");
        assert!(settles(|| !alive(pid)).await);
    }

    #[tokio::test]
    async fn another_launch_configuration_retires_the_prewarm_and_starts_its_own() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let cfg = config(&dir.0, "warm-b", &bin);
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        assert!(settles(|| dir.starts().len() == 1).await);
        let warm = dir.starts()[0];

        let mut other = cfg;
        other.model = Some("opus".into());
        assert!(launch(&store, &conv, other, Some("t1"), "hello"));
        assert!(
            settles(|| dir.starts().len() == 2).await,
            "a CLI of its own"
        );
        let cold = dir.starts()[1];
        assert!(settles(|| !alive(warm)).await, "the pre-warmed CLI is gone");
        assert!(settles(|| dir.lines("received") == vec![format!("{cold} 1")]).await);
        store.terminate_managed("warm-b");
        assert!(settles(|| !alive(cold)).await);
    }

    #[tokio::test]
    async fn a_spawn_without_the_token_discards_the_prewarm_first() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let cfg = config(&dir.0, "warm-c", &bin);
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        assert!(settles(|| dir.starts().len() == 1).await);
        let warm = dir.starts()[0];
        assert!(!launch(&store, &conv, cfg, None, "hello"));
        assert!(settles(|| !alive(warm)).await);
        assert!(
            !dir.lines("graceful").contains(&warm.to_string()),
            "killed outright: nothing is written on its way out"
        );
        assert!(settles(|| dir.starts().len() == 2).await);
        let cold = dir.starts()[1];
        assert!(settles(|| dir.lines("received") == vec![format!("{cold} 1")]).await);
        store.terminate_managed("warm-c");
        assert!(settles(|| !alive(cold)).await);
    }

    /// The message wins the race with the TTL: once claimed, the expiry
    /// leaves the CLI to its spawn.
    #[tokio::test]
    async fn an_expiry_after_the_claim_leaves_the_cli_to_its_spawn() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let cfg = config(&dir.0, "warm-d", &bin);
        prewarm(
            &store.warm,
            "t1",
            cfg.clone(),
            Duration::from_millis(150),
            None,
        )
        .await
        .unwrap();
        assert!(store.warm.claim("warm-d", Some("t1")));
        tokio::time::sleep(Duration::from_millis(400)).await;
        let pid = dir.started(1).await;
        assert!(alive(pid), "the expiry did not take a claimed CLI");
        store.register_managed("warm-d", &cfg.cwd, "claude");
        store.set_transport("warm-d", crate::session::state::Transport::Stream);
        assert!(store.queue_first_message("warm-d", "hello", None));
        super::super::spawn_session(store.clone(), conv.clone(), cfg);
        assert!(settles(|| dir.lines("received") == vec![format!("{pid} 1")]).await);
        assert_eq!(dir.starts(), vec![pid]);
        store.terminate_managed("warm-d");
        assert!(settles(|| !alive(pid)).await);
    }

    /// The TTL wins the race with the message: the message starts a CLI of
    /// its own and is still delivered, once.
    #[tokio::test]
    async fn a_message_after_the_expiry_starts_cold_and_is_not_lost() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let cfg = config(&dir.0, "warm-e", &bin);
        prewarm(
            &store.warm,
            "t1",
            cfg.clone(),
            Duration::from_millis(100),
            None,
        )
        .await
        .unwrap();
        let warm = dir.started(1).await;
        assert!(settles(|| store.warm.session().is_none()).await, "expired");
        assert!(settles(|| !alive(warm)).await);
        assert!(!launch(&store, &conv, cfg, Some("t1"), "hello"));
        assert!(settles(|| dir.starts().len() == 2).await);
        let cold = dir.starts()[1];
        assert!(settles(|| dir.lines("received") == vec![format!("{cold} 1")]).await);
        store.terminate_managed("warm-e");
        assert!(settles(|| !alive(cold)).await);
    }

    /// A message sent while the pre-warmed CLI is still starting waits for
    /// it rather than starting a second one.
    #[tokio::test]
    async fn a_claim_while_the_cli_starts_waits_for_it() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let store = SessionStore::new();
        let cfg = config(&dir.0, "warm-f", &bin);
        let serial = store
            .warm
            .reserve(
                "warm-f",
                &cfg.cwd,
                "t1",
                serde_json::to_value(&cfg).unwrap(),
            )
            .unwrap();
        assert!(store.warm.claim("warm-f", Some("t1")));
        let adopting = {
            let (slot, cfg) = (store.warm.clone(), cfg.clone());
            tokio::spawn(async move {
                slot.adopt(&cfg, &Default::default())
                    .await
                    .map(|a| a.process.id())
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!adopting.is_finished(), "waits for the CLI still starting");
        let process = super::super::driver::spawn_cli_as(&cfg, None)
            .await
            .unwrap();
        let pid = process.id();
        assert!(store.warm.fill(serial, process).is_none());
        assert_eq!(adopting.await.unwrap(), Some(pid));
        assert_eq!(store.warm.session(), None);
        // Dropping the adopted group (inside the task) took the CLI down.
        assert!(settles(|| !alive(pid as i32)).await);
    }

    /// Switching away discards; switching back pre-warms afresh, and only
    /// the second CLI is ever driven.
    #[tokio::test]
    async fn switching_away_and_back_leaves_one_cli() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let cfg = config(&dir.0, "warm-g", &bin);
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        let first = dir.started(1).await;
        assert!(store.warm.discard(Some("warm-g"), None));
        assert!(settles(|| !alive(first)).await);
        assert!(!store.warm.discard(Some("warm-g"), None), "nothing left");
        prewarm(&store.warm, "t2", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        assert!(settles(|| dir.starts().len() == 2).await);
        let second = dir.starts()[1];
        assert!(
            !store.warm.claim("other", Some("t2")),
            "another session claims nothing"
        );
        assert!(launch(&store, &conv, cfg, Some("t2"), "hello"));
        assert!(settles(|| dir.lines("received") == vec![format!("{second} 1")]).await);
        assert_eq!(dir.starts().len(), 2);
        store.terminate_managed("warm-g");
        assert!(settles(|| !alive(second)).await);
    }

    /// Pre-warms of different sessions are held side by side (a window
    /// each); a second of the same session replaces the first; past the cap
    /// the oldest goes.
    #[tokio::test]
    async fn prewarms_of_other_sessions_coexist_and_one_of_the_same_session_replaces() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let store = SessionStore::new();
        prewarm(
            &store.warm,
            "t1",
            config(&dir.0, "warm-h", &bin),
            WARM_TTL,
            None,
        )
        .await
        .unwrap();
        let first = dir.started(1).await;
        prewarm(
            &store.warm,
            "t2",
            config(&dir.0, "warm-i", &bin),
            WARM_TTL,
            None,
        )
        .await
        .unwrap();
        let second = dir.started(2).await;
        assert!(alive(first), "another session's pre-warm is left alone");
        assert_eq!(store.warm.sessions(), ["warm-h", "warm-i"]);
        // The same session again: the first CLI goes.
        prewarm(
            &store.warm,
            "t3",
            config(&dir.0, "warm-h", &bin),
            WARM_TTL,
            None,
        )
        .await
        .unwrap();
        let third = dir.started(3).await;
        assert!(settles(|| !alive(first)).await);
        assert_eq!(store.warm.sessions(), ["warm-i", "warm-h"]);
        // Past the cap the oldest goes.
        for (n, sid) in ["warm-j", "warm-k", "warm-l"].iter().enumerate() {
            prewarm(
                &store.warm,
                &format!("c{n}"),
                config(&dir.0, sid, &bin),
                WARM_TTL,
                None,
            )
            .await
            .unwrap();
        }
        assert_eq!(store.warm.sessions().len(), MAX_WARM);
        assert!(settles(|| !alive(second)).await, "the oldest was replaced");
        assert!(alive(third));
        assert!(store.warm.discard(None, None));
        assert!(settles(|| !alive(third)).await);
        assert!(store.warm.sessions().is_empty());
    }

    /// A discard meant for an older pre-warm of a session never takes the
    /// newer one that replaced it.
    #[tokio::test]
    async fn a_stale_discard_does_not_kill_a_newer_prewarm_of_the_session() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let store = SessionStore::new();
        let cfg = config(&dir.0, "warm-s", &bin);
        prewarm(&store.warm, "old", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        let first = dir.started(1).await;
        prewarm(&store.warm, "new", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        let second = dir.started(2).await;
        assert!(settles(|| !alive(first)).await);
        assert!(
            !store.warm.discard(Some("warm-s"), Some("old")),
            "the old one is gone already"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(alive(second), "the newer pre-warm is untouched");
        assert_eq!(store.warm.sessions(), ["warm-s"]);
        assert!(store.warm.discard(Some("warm-s"), Some("new")));
        assert!(settles(|| !alive(second)).await);
    }

    /// A discard that arrives before its pre-warm (the hub gave up waiting)
    /// is remembered: the pre-warm is refused when it lands, and no CLI runs.
    #[tokio::test]
    async fn a_discard_before_the_prewarm_lands_refuses_it() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let store = SessionStore::new();
        assert!(!store.warm.discard(Some("warm-c"), Some("early")));
        let answer = prewarm(
            &store.warm,
            "early",
            config(&dir.0, "warm-c", &bin),
            WARM_TTL,
            None,
        )
        .await
        .unwrap();
        assert_eq!(answer, Some("cancelled"));
        assert!(store.warm.sessions().is_empty());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(dir.starts().is_empty(), "no CLI started");
        // Only that token: the next pre-warm of the session is held.
        let answer = prewarm(
            &store.warm,
            "later",
            config(&dir.0, "warm-c", &bin),
            WARM_TTL,
            None,
        )
        .await
        .unwrap();
        assert_eq!(answer, None);
        let pid = dir.started(1).await;
        assert!(store.warm.discard(None, Some("later")));
        assert!(settles(|| !alive(pid)).await);
    }

    /// A spawn refused before it claims its pre-warm (a 4xx) discards it,
    /// rather than leaving its CLI held until the TTL; one that claims it
    /// keeps it.
    #[tokio::test]
    async fn a_spawn_refused_before_its_claim_discards_its_prewarm() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let store = SessionStore::new();
        let cfg = config(&dir.0, "warm-r", &bin);
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        let pid = dir.started(1).await;
        drop(WarmClaim::new(&store.warm, Some("t1")));
        assert!(settles(|| !alive(pid)).await, "discarded with the refusal");
        assert!(
            !dir.lines("graceful").contains(&pid.to_string()),
            "killed outright"
        );
        assert!(store.warm.sessions().is_empty());

        prewarm(&store.warm, "t2", cfg.clone(), WARM_TTL, None)
            .await
            .unwrap();
        let pid = dir.started(2).await;
        assert!(WarmClaim::new(&store.warm, Some("t2")).claim("warm-r"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(alive(pid), "a claimed pre-warm is its spawn's");
        store.warm.release("warm-r");
        assert!(settles(|| !alive(pid)).await);
    }

    #[test]
    fn the_first_reply_span_closes_once_at_the_first_assistant_output() {
        use super::super::driver::FirstReply;
        let mut span = FirstReply::default();
        let token = serde_json::json!({"type": "stream_event"});
        assert!(!span.observe(&token, "s", true), "nothing sent yet");
        span.sent();
        assert!(!span.observe(&serde_json::json!({"type": "user"}), "s", true));
        assert!(!span.observe(&serde_json::json!({"type": "system"}), "s", true));
        assert!(span.observe(&token, "s", true));
        span.sent();
        assert!(!span.observe(&token, "s", true), "one span per driver life");
    }

    #[test]
    fn a_session_start_hook_is_found_wherever_it_is_configured() {
        let dir = Scratch::new();
        let root = dir.0.join("config");
        std::fs::create_dir_all(&root).unwrap();
        let env = HashMap::from([(
            "CLAUDE_CONFIG_DIR".to_owned(),
            root.to_string_lossy().into_owned(),
        )]);
        let cwd = dir.0.to_string_lossy().into_owned();
        let hook =
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"true"}]}]}}"#;
        assert_eq!(session_start_hook(&cwd, &env, &[]), None);
        // Other hooks do not count.
        std::fs::write(root.join("settings.json"), r#"{"hooks":{"Stop":[{}]}}"#).unwrap();
        assert_eq!(session_start_hook(&cwd, &env, &[]), None);
        // Inline settings.
        assert!(session_start_hook(&cwd, &env, &["--settings".into(), hook.into()]).is_some());
        // A --plugin-dir plugin.
        let plugin = dir.0.join("plugin/hooks");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("hooks.json"), hook).unwrap();
        assert_eq!(
            session_start_hook(&cwd, &env, &["--plugin-dir=plugin".into()]),
            Some(plugin.join("hooks.json"))
        );
        // An installed plugin under the account's config root.
        let installed = root.join("plugins/cache/market/thing/1.0/hooks");
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join("hooks.json"), hook).unwrap();
        assert_eq!(
            session_start_hook(&cwd, &env, &[]),
            Some(installed.join("hooks.json"))
        );
        std::fs::remove_dir_all(root.join("plugins")).unwrap();
        // The project's settings.
        std::fs::create_dir_all(dir.0.join(".claude")).unwrap();
        std::fs::write(dir.0.join(".claude/settings.local.json"), hook).unwrap();
        assert_eq!(
            session_start_hook(&cwd, &env, &[]),
            Some(dir.0.join(".claude/settings.local.json"))
        );
    }
}
