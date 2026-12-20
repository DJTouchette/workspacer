//! Resume pre-warm: a paused Claude stream session's `--resume` CLI started
//! before its next message, so the message does not wait for the CLI to boot.
//!
//! A pre-warmed CLI is held out of sight. It has no row, no driver and no
//! shim, nothing is written to it, and nothing it prints is read, until a
//! `/sessions/spawn-managed` for the same session presents the pre-warm's
//! token (`SpawnManagedPayload::warm`) and asks for exactly the launch
//! configuration it was started with. Then [`super::spawn_session`] drives it
//! instead of starting another. Anything else that names the session
//! (another configuration, no token, a PTY spawn) discards it first, so two
//! CLIs never resume one session.
//!
//! At most one is held per engine: a new pre-warm replaces the old. Each one
//! is also discarded after its TTL if nothing claims it, and goes down with
//! the engine (it runs in a plain process group, never under a shim, so no
//! later engine can mistake it for a launched session and reattach it).
//!
//! A session whose settings or plugins configure a `SessionStart` hook is
//! never pre-warmed ([`session_start_hook`]): the hook would run for a
//! session the user may never send to.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt;
use serde_json::Value;

use super::SpawnConfig;
use crate::agent_shim::AgentProcess;

/// How long an unclaimed pre-warm is kept. The hub discards it sooner (when
/// the user looks elsewhere); this is the engine's own backstop.
pub(crate) const WARM_TTL: Duration = Duration::from_secs(10 * 60);

/// How long a discarded CLI gets to exit on its own once its stdin closes.
const RETIRE_GRACE: Duration = Duration::from_secs(2);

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
}

#[derive(Default)]
struct Slot {
    entry: Option<Entry>,
    serial: u64,
}

/// The engine's one pre-warmed CLI, shared by every clone of the store.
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

impl WarmSlot {
    /// The session pre-warmed now, if any.
    #[cfg(test)]
    pub(crate) fn session(&self) -> Option<String> {
        let slot = self.slot.lock().unwrap();
        slot.entry.as_ref().map(|entry| entry.session.clone())
    }

    /// Hold a starting pre-warm for `session`, discarding any other. Returns
    /// its serial, for [`Self::fill`].
    fn reserve(&self, session: &str, token: &str, fingerprint: Value) -> u64 {
        let (old, serial) = {
            let mut slot = self.slot.lock().unwrap();
            slot.serial += 1;
            let serial = slot.serial;
            let old = slot.entry.replace(Entry {
                session: session.to_owned(),
                token: token.to_owned(),
                fingerprint,
                serial,
                claimed: false,
                started: Instant::now(),
                process: None,
            });
            (old, serial)
        };
        self.changed.notify_waiters();
        if let Some(old) = old {
            retire(old, "replaced");
        }
        serial
    }

    /// The pre-warm `serial` started its CLI. Hands the process back when the
    /// entry was discarded meanwhile, for the caller to retire.
    fn fill(&self, serial: u64, process: AgentProcess) -> Option<AgentProcess> {
        let back = {
            let mut slot = self.slot.lock().unwrap();
            match slot.entry.as_mut().filter(|entry| entry.serial == serial) {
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
        {
            let mut slot = self.slot.lock().unwrap();
            if slot.entry.as_ref().is_some_and(|e| e.serial == serial) {
                slot.entry = None;
            }
        }
        self.changed.notify_waiters();
    }

    /// The TTL of pre-warm `serial` ran out: discard it unless a spawn
    /// claimed it first. Returns whether it was discarded.
    pub(crate) fn expire(&self, serial: u64) -> bool {
        let taken = {
            let mut slot = self.slot.lock().unwrap();
            if slot
                .entry
                .as_ref()
                .is_some_and(|e| e.serial == serial && !e.claimed)
            {
                slot.entry.take()
            } else {
                None
            }
        };
        self.changed.notify_waiters();
        taken.map(|entry| retire(entry, "expired")).is_some()
    }

    /// Discard the pre-warm (of `session` only, when one is named). Returns
    /// whether one was discarded. A claimed one is a launch now, not a
    /// pre-warm, and is left to its spawn.
    pub(crate) fn discard(&self, session: Option<&str>) -> bool {
        let taken = {
            let mut slot = self.slot.lock().unwrap();
            if slot
                .entry
                .as_ref()
                .is_some_and(|e| !e.claimed && session.is_none_or(|s| s == e.session))
            {
                slot.entry.take()
            } else {
                None
            }
        };
        self.changed.notify_waiters();
        taken.map(|entry| retire(entry, "discarded")).is_some()
    }

    /// A spawn for `session` is about to start. With the pre-warm's token
    /// the pre-warm is now this spawn's ([`Self::adopt`]); without it any
    /// pre-warm of the session is discarded, so it never runs beside the
    /// spawn's own CLI. Returns whether the spawn claimed one.
    pub(crate) fn claim(&self, session: &str, token: Option<&str>) -> bool {
        let (claimed, taken) = {
            let mut slot = self.slot.lock().unwrap();
            match slot.entry.as_mut() {
                Some(entry) if entry.session == session => {
                    if !entry.claimed && token.is_some_and(|t| t == entry.token) {
                        entry.claimed = true;
                        (true, None)
                    } else {
                        (false, slot.entry.take())
                    }
                }
                _ => (false, None),
            }
        };
        self.changed.notify_waiters();
        if let Some(entry) = taken {
            retire(entry, "superseded");
        }
        claimed
    }

    /// The spawn that claimed `session`'s pre-warm did not start: retire it.
    pub(crate) fn release(&self, session: &str) {
        let taken = {
            let mut slot = self.slot.lock().unwrap();
            if slot
                .entry
                .as_ref()
                .is_some_and(|e| e.claimed && e.session == session)
            {
                slot.entry.take()
            } else {
                None
            }
        };
        self.changed.notify_waiters();
        if let Some(entry) = taken {
            retire(entry, "its spawn failed");
        }
    }

    /// The claimed pre-warm of `cfg`'s session, when it was started with
    /// exactly `cfg` and its CLI is still running; waits for one still
    /// starting. Any other claimed pre-warm of the session is retired, and
    /// the caller starts its own CLI.
    pub(crate) async fn adopt(&self, cfg: &SpawnConfig) -> Option<Adopted> {
        let mut entry = loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut slot = self.slot.lock().unwrap();
                match slot.entry.as_ref() {
                    Some(e) if e.session == cfg.session_id && e.claimed => {
                        if e.process.is_some() {
                            break slot.entry.take().unwrap();
                        }
                    }
                    _ => return None,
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
            return None;
        }
        Some(Adopted {
            process,
            started: entry.started,
        })
    }
}

/// Close the CLI's stdin (its signal to wind down) and take it down,
/// whatever it started.
fn retire(mut entry: Entry, why: &'static str) {
    tracing::info!(session = %entry.session, why, "claude pre-warm discarded");
    let Some(process) = entry.process.take() else {
        return;
    };
    retire_process(process);
}

/// A pre-warm is killed outright. The CLI writes its cost record to the
/// session's transcript when it exits on its own (stdin closed, or SIGTERM),
/// even with no turn taken; SIGKILL leaves the transcript as it was.
fn retire_process(process: AgentProcess) {
    match process {
        // Dropping the group SIGKILLs it before its pipes close; the
        // command's `kill_on_drop` reaps it.
        AgentProcess::Group(group) => drop(group),
        // Never a pre-warm (spawned unshimmed); stopped as a session would be.
        mut shimmed @ AgentProcess::Shim(_) => {
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                return;
            };
            runtime.spawn(async move {
                drop(shimmed.take_io());
                shimmed.shutdown(RETIRE_GRACE).await;
            });
        }
    }
}

/// Start `cfg`'s CLI as the engine's pre-warm, replacing any other, and
/// expire it after `ttl` unless a spawn claims it. `cfg` must be exactly what
/// the later spawn will build, or that spawn starts its own CLI.
pub(crate) async fn prewarm(
    slot: &WarmSlot,
    token: &str,
    cfg: SpawnConfig,
    ttl: Duration,
) -> anyhow::Result<()> {
    let fingerprint = serde_json::to_value(&cfg)?;
    let serial = slot.reserve(&cfg.session_id, token, fingerprint);
    let started = Instant::now();
    match super::driver::spawn_cli_as(&cfg, false).await {
        Ok(process) => {
            if let Some(process) = slot.fill(serial, process) {
                tracing::info!(session = %cfg.session_id, "claude pre-warm discarded while starting");
                retire_process(process);
                return Ok(());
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
    Ok(())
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
        assert!(store.queue_first_message(&cfg.session_id, message));
        super::super::spawn_session(store.clone(), conv.clone(), cfg);
        claimed
    }

    #[tokio::test]
    async fn a_claimed_prewarm_is_driven_and_its_first_message_arrives_once() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let cfg = config(&dir.0, "warm-a", &bin);
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL)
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
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL)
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
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL)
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
        prewarm(&store.warm, "t1", cfg.clone(), Duration::from_millis(150))
            .await
            .unwrap();
        assert!(store.warm.claim("warm-d", Some("t1")));
        tokio::time::sleep(Duration::from_millis(400)).await;
        let pid = dir.started(1).await;
        assert!(alive(pid), "the expiry did not take a claimed CLI");
        store.register_managed("warm-d", &cfg.cwd, "claude");
        store.set_transport("warm-d", crate::session::state::Transport::Stream);
        assert!(store.queue_first_message("warm-d", "hello"));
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
        prewarm(&store.warm, "t1", cfg.clone(), Duration::from_millis(100))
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
            .reserve("warm-f", "t1", serde_json::to_value(&cfg).unwrap());
        assert!(store.warm.claim("warm-f", Some("t1")));
        let adopting = {
            let (slot, cfg) = (store.warm.clone(), cfg.clone());
            tokio::spawn(async move { slot.adopt(&cfg).await.map(|a| a.process.id()) })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!adopting.is_finished(), "waits for the CLI still starting");
        let process = super::super::driver::spawn_cli_as(&cfg, false)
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
        prewarm(&store.warm, "t1", cfg.clone(), WARM_TTL)
            .await
            .unwrap();
        let first = dir.started(1).await;
        assert!(store.warm.discard(Some("warm-g")));
        assert!(settles(|| !alive(first)).await);
        assert!(!store.warm.discard(Some("warm-g")), "nothing left");
        prewarm(&store.warm, "t2", cfg.clone(), WARM_TTL)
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

    #[tokio::test]
    async fn a_new_prewarm_replaces_the_old_one() {
        let dir = Scratch::new();
        let bin = stub(&dir.0);
        let store = SessionStore::new();
        prewarm(&store.warm, "t1", config(&dir.0, "warm-h", &bin), WARM_TTL)
            .await
            .unwrap();
        let first = dir.started(1).await;
        prewarm(&store.warm, "t2", config(&dir.0, "warm-i", &bin), WARM_TTL)
            .await
            .unwrap();
        assert!(settles(|| !alive(first)).await, "at most one per engine");
        assert_eq!(store.warm.session().as_deref(), Some("warm-i"));
        let second = dir.started(2).await;
        assert!(store.warm.discard(None));
        assert!(settles(|| !alive(second)).await);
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
