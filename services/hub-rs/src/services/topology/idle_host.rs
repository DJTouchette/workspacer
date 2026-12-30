//! Server mode: sleep-on-idle for a host that runs unattended, typically on a
//! platform that puts the container to sleep once it stops sending packets
//! and cold-starts it on the next inbound request (Railway Serverless, for
//! one: no OUTBOUND traffic for several minutes). Nothing here is specific
//! to a platform; a deployment only turns server mode on.
//!
//! The host controls sleep by controlling its own traffic. Four phases:
//!
//! - `ACTIVE`: an agent is mid-turn, a client is attached, a job is running
//!   or has a next run (nothing would wake the host for it). Agents make
//!   their own traffic; nothing extra is sent.
//! - `WAITING_ON_USER`: the only thing outstanding is a permission prompt or
//!   a question. With `keepAwakeWhileWaiting` a tiny HTTPS heartbeat goes
//!   out every few minutes; without it this counts as idle.
//! - `IDLE`: nothing outstanding. After `idleGraceSeconds` the host quiesces.
//! - `QUIESCED`: quiet sessions are paused (provider processes stopped,
//!   resumable from transcript), stray agent processes are reaped, and the
//!   host emits nothing until an inbound request arrives.
//!
//! Server mode also pauses each quiet session after `sessionIdleMinutes`
//! even while the host stays awake (see `sessions::capped_idle_shutdown`):
//! idle agent processes are what an idle host pays for, and a paused session
//! resumes on its next message.
//!
//! Quiesce does not trust the agent CLI to stay quiet: once every session is
//! paused it removes any agent process left over that the hub started, and on
//! a machine given over to it (`WKS_DEDICATED_HOST`) any at all. A session it cannot pause
//! (mid-turn, engine-bound, a terminal attached) keeps the host awake
//! instead, and an inbound request during the quiesce cancels it. Connected
//! clients already keep the host ACTIVE, so quiesce never disconnects one.
//! Paused sessions live in the engine's database, so after a cold stop they
//! come back as Paused.
//!
//! Not quiesced: a connected federation peer, and the opt-in usage
//! keep-warm turn. Either keeps the host up; the watchdog names the socket. A watchdog reports which process still holds an outbound
//! socket when the host has been quiesced for a long time and is still up.
//!
//! Turned on only by a standalone launcher (`serve --server-mode` or
//! `WKS_SERVER_MODE=1`); linking the hub into a desktop app never does.
//! Tunables are settings: `server:` in the hub's config.yaml, read live on
//! every sample, each overridable by a `WKS_*` environment variable.
use super::quiescence::{self, Blocker, Evidence, Tunables, source::EvidenceSource};
use anyhow::Result;
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

/// What a launcher fixes at start. The tunables are [`Settings`].
#[derive(Clone, Debug)]
pub struct Config {
    pub sample: Duration,
    pub kill_grace: Duration,
    /// Where the last quiesce is recorded, so a cold start can say what it
    /// came back from. Set by the runtime from the hub's data directory.
    pub state_file: Option<PathBuf>,
    /// The machine runs nothing but this hub (a container image of its own),
    /// so a quiesce may remove every agent process on it. Otherwise only the
    /// hub's own descendants: a person's `claude` in a terminal is not ours.
    pub dedicated_host: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sample: Duration::from_secs(15),
            kill_grace: Duration::from_secs(10),
            state_file: None,
            dedicated_host: false,
        }
    }
}

impl Config {
    /// Server mode from the launcher's flag or `WKS_SERVER_MODE`. Call only
    /// from a standalone launcher.
    pub fn server_mode(flag: bool) -> Result<Option<Self>> {
        let read = |name: &str| {
            let raw = std::env::var(name).unwrap_or_default();
            if raw.trim().is_empty() {
                return Ok(false);
            }
            truthy(&raw).ok_or_else(|| anyhow::anyhow!("{name} must be true or false"))
        };
        let on = flag || read("WKS_SERVER_MODE")?;
        let dedicated_host = read("WKS_DEDICATED_HOST")?;
        Ok(on.then(|| Self {
            dedicated_host,
            ..Self::default()
        }))
    }
}

/// Server-mode tunables, live. config.yaml:
///
/// ```yaml
/// server:
///   keepAwakeWhileWaiting: false   # heartbeat while an agent waits on you
///   idleGraceSeconds: 120          # idle this long, then quiesce (min 10)
///   sessionIdleMinutes: 5          # pause a quiet session after this (0 = off)
///   heartbeatSeconds: 210          # min 30
///   heartbeatUrl: https://www.gstatic.com/generate_204
///   watchdogSeconds: 900           # quiesced this long and still up: report (min 60)
/// ```
///
/// Each key has an environment override (`WKS_KEEP_AWAKE_WHILE_WAITING`,
/// `WKS_IDLE_GRACE_SECONDS`, `WKS_SESSION_IDLE_MINUTES`,
/// `WKS_HEARTBEAT_SECONDS`, `WKS_HEARTBEAT_URL`,
/// `WKS_QUIESCE_WATCHDOG_SECONDS`), which wins. A value that does not parse
/// keeps the default and is reported in `warnings`: a typo in a live edit
/// must not take the host down.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub keep_awake_while_waiting: bool,
    #[serde(rename = "idleGraceSeconds", serialize_with = "as_secs")]
    pub idle_grace: Duration,
    /// Cap on how long a quiet session keeps its agent process
    /// (`sessions.idleShutdownMinutes` can lower it, never raise or disable
    /// it). `None`: no cap.
    #[serde(rename = "sessionIdleMinutes", serialize_with = "as_minutes")]
    pub session_idle_shutdown: Option<Duration>,
    #[serde(rename = "heartbeatSeconds", serialize_with = "as_secs")]
    pub heartbeat_every: Duration,
    pub heartbeat_url: String,
    #[serde(rename = "watchdogSeconds", serialize_with = "as_secs")]
    pub watchdog_after: Duration,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

fn as_secs<S: serde::Serializer>(d: &Duration, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_u64(d.as_secs())
}
/// `0` is off, as in config.yaml.
fn as_minutes<S: serde::Serializer>(
    d: &Option<Duration>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_u64(d.map_or(0, |d| d.as_secs() / 60))
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            keep_awake_while_waiting: false,
            idle_grace: Duration::from_secs(120),
            session_idle_shutdown: Some(Duration::from_secs(5 * 60)),
            heartbeat_every: Duration::from_secs(210),
            heartbeat_url: "https://www.gstatic.com/generate_204".into(),
            watchdog_after: Duration::from_secs(15 * 60),
            warnings: vec![],
        }
    }
}

fn truthy(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// A setting's raw text: the environment override, else the config value.
fn raw(config: &Value, key: &str, env: &str, get: &dyn Fn(&str) -> String) -> Option<String> {
    let from_env = get(env);
    if !from_env.trim().is_empty() {
        return Some(from_env.trim().to_owned());
    }
    match &config["server"][key] {
        Value::Null => None,
        Value::String(s) if s.trim().is_empty() => None,
        Value::String(s) => Some(s.trim().to_owned()),
        other => Some(other.to_string()),
    }
}

impl Settings {
    /// From the live config document and the environment.
    pub fn resolve(config: &Value, get: &dyn Fn(&str) -> String) -> Self {
        let mut out = Self::default();
        let mut warnings = Vec::new();
        if let Some(v) = raw(
            config,
            "keepAwakeWhileWaiting",
            "WKS_KEEP_AWAKE_WHILE_WAITING",
            get,
        ) {
            match truthy(&v) {
                Some(b) => out.keep_awake_while_waiting = b,
                None => warnings.push(out_warn("keepAwakeWhileWaiting", "must be true or false")),
            }
        }
        let mut secs = |key: &str, env: &str, min: u64, slot: &mut Duration| {
            if let Some(v) = raw(config, key, env, get) {
                match v.parse::<u64>().ok().filter(|n| *n >= min) {
                    Some(n) => *slot = Duration::from_secs(n),
                    None => warnings.push(out_warn(
                        key,
                        &format!("must be a whole number, {min} or more"),
                    )),
                }
            }
        };
        secs(
            "idleGraceSeconds",
            "WKS_IDLE_GRACE_SECONDS",
            10,
            &mut out.idle_grace,
        );
        secs(
            "heartbeatSeconds",
            "WKS_HEARTBEAT_SECONDS",
            30,
            &mut out.heartbeat_every,
        );
        secs(
            "watchdogSeconds",
            "WKS_QUIESCE_WATCHDOG_SECONDS",
            60,
            &mut out.watchdog_after,
        );
        if let Some(v) = raw(
            config,
            "sessionIdleMinutes",
            "WKS_SESSION_IDLE_MINUTES",
            get,
        ) {
            match v.parse::<u64>() {
                Ok(m) => {
                    out.session_idle_shutdown =
                        (m > 0).then(|| Duration::from_secs(m.saturating_mul(60)))
                }
                Err(_) => warnings.push(out_warn(
                    "sessionIdleMinutes",
                    "must be a whole number (0 = off)",
                )),
            }
        }
        if let Some(v) = raw(config, "heartbeatUrl", "WKS_HEARTBEAT_URL", get) {
            match url::Url::parse(&v) {
                Ok(url)
                    if url.scheme() == "https"
                        && url.username().is_empty()
                        && url.password().is_none() =>
                {
                    out.heartbeat_url = url.to_string()
                }
                _ => warnings.push(out_warn(
                    "heartbeatUrl",
                    "must be a credential-free https URL",
                )),
            }
        }
        out.warnings = warnings;
        out
    }

    pub fn from_environment(config: &Value) -> Self {
        Self::resolve(config, &|key| std::env::var(key).unwrap_or_default())
    }
}

fn out_warn(key: &str, why: &str) -> String {
    format!("server.{key} {why}; using the default")
}

/// Where the runner reads [`Settings`] on every sample.
pub type SettingsSource = Arc<dyn Fn() -> Settings + Send + Sync>;

/// The hub's config.yaml (when it serves one) and the environment, read live.
pub(crate) fn live_settings(
    config: Option<Arc<crate::services::shell::config::Config>>,
) -> SettingsSource {
    Arc::new(move || {
        let document = config.as_ref().map(|c| c.get()).unwrap_or(Value::Null);
        Settings::from_environment(&document)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Phase {
    Active,
    WaitingOnUser,
    Idle,
    Quiesced,
}

/// Blockers that only mean "a person has to answer".
const WAITING: [&str; 2] = ["pending-approval", "pending-question"];
/// Reported, never blocking: a federation link that is down sends nothing,
/// and one that is up shows in the socket report.
const IGNORED: [&str; 1] = ["peer-unreachable"];

/// Every connected interactive client blocks sleep, however long it has
/// been quiet: its open socket means our replies are outbound traffic, and
/// clients detach themselves when backgrounded.
///
/// A job with a next run blocks it too, however far off: jobs run only while
/// this process does, and nothing here can ask the platform to wake it at a
/// time, so a job due while the host sleeps would not run.
fn tunables() -> Tunables {
    Tunables {
        client_idle_ms: i64::MAX / 4,
        keep_jobs_awake: true,
        ..Tunables::default()
    }
}

pub fn classify(evidence: &Evidence) -> (Phase, Vec<Blocker>) {
    let blockers = quiescence::evaluate(evidence, tunables(), &BTreeMap::new());
    let busy = blockers
        .iter()
        .any(|b| !WAITING.contains(&b.kind.as_str()) && !IGNORED.contains(&b.kind.as_str()));
    let waiting = blockers.iter().any(|b| WAITING.contains(&b.kind.as_str()));
    let phase = if busy {
        Phase::Active
    } else if waiting {
        Phase::WaitingOnUser
    } else {
        Phase::Idle
    };
    (phase, blockers)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Heartbeat,
    Quiesce,
    Wake,
    Watchdog,
}

/// The pure state machine: phases in, actions out. The runner does the I/O.
#[derive(Debug)]
pub struct Machine {
    keep_awake_while_waiting: bool,
    idle_grace: Duration,
    heartbeat_every: Duration,
    watchdog_after: Duration,
    pub phase: Phase,
    idle_since: Option<Instant>,
    last_heartbeat: Option<Instant>,
    quiesced_since: Option<Instant>,
    last_watchdog: Option<Instant>,
}

impl Machine {
    pub fn new(settings: &Settings) -> Self {
        Self {
            keep_awake_while_waiting: settings.keep_awake_while_waiting,
            idle_grace: settings.idle_grace,
            heartbeat_every: settings.heartbeat_every,
            watchdog_after: settings.watchdog_after,
            phase: Phase::Active,
            idle_since: None,
            last_heartbeat: None,
            quiesced_since: None,
            last_watchdog: None,
        }
    }

    /// A live settings change takes effect at the next step.
    pub fn apply(&mut self, settings: &Settings) {
        self.keep_awake_while_waiting = settings.keep_awake_while_waiting;
        self.idle_grace = settings.idle_grace;
        self.heartbeat_every = settings.heartbeat_every;
        self.watchdog_after = settings.watchdog_after;
    }

    pub fn keeps_awake_while_waiting(&self) -> bool {
        self.keep_awake_while_waiting
    }

    fn sleepable(&self, observed: Phase) -> bool {
        observed == Phase::Idle
            || (observed == Phase::WaitingOnUser && !self.keep_awake_while_waiting)
    }

    pub fn idle_for(&self, now: Instant) -> Option<Duration> {
        self.idle_since.map(|at| now.saturating_duration_since(at))
    }

    pub fn quiesced_for(&self, now: Instant) -> Option<Duration> {
        self.quiesced_since
            .map(|at| now.saturating_duration_since(at))
    }

    /// One sample.
    pub fn step(&mut self, observed: Phase, now: Instant) -> Action {
        if self.phase == Phase::Quiesced {
            if !self.sleepable(observed) {
                // Work started without an inbound request (a scheduled job).
                self.wake();
                self.phase = observed;
                return Action::Wake;
            }
            let quiet = self.quiesced_for(now).unwrap_or_default();
            if quiet >= self.watchdog_after
                && self
                    .last_watchdog
                    .is_none_or(|at| now.saturating_duration_since(at) >= self.watchdog_after)
            {
                self.last_watchdog = Some(now);
                return Action::Watchdog;
            }
            return Action::None;
        }
        self.phase = observed;
        if self.sleepable(observed) {
            let since = *self.idle_since.get_or_insert(now);
            self.last_heartbeat = None;
            if now.saturating_duration_since(since) >= self.idle_grace {
                return Action::Quiesce;
            }
            return Action::None;
        }
        self.idle_since = None;
        if observed == Phase::WaitingOnUser
            && self
                .last_heartbeat
                .is_none_or(|at| now.saturating_duration_since(at) >= self.heartbeat_every)
        {
            self.last_heartbeat = Some(now);
            return Action::Heartbeat;
        }
        Action::None
    }

    pub fn quiesced(&mut self, now: Instant) {
        self.phase = Phase::Quiesced;
        self.quiesced_since = Some(now);
        self.last_watchdog = None;
        self.idle_since = None;
    }

    /// A quiesce that could not finish: stay in the current phase and wait
    /// out another grace period before trying again.
    pub fn postpone(&mut self, now: Instant) {
        if self.phase != Phase::Quiesced {
            self.idle_since = Some(now);
        }
    }

    /// An inbound request. Returns whether it woke a quiesced host.
    pub fn wake(&mut self) -> bool {
        self.idle_since = None;
        if self.phase != Phase::Quiesced {
            return false;
        }
        self.phase = Phase::Active;
        self.quiesced_since = None;
        self.last_watchdog = None;
        true
    }
}

/// What quiesce and the heartbeat do to the world.
pub trait Effects: Send + Sync + 'static {
    fn pause_sessions(&self, include_waiting: bool) -> Result<Vec<String>>;
    fn reap_agents(&self, grace: Duration) -> BoxFuture<'_, Reaped>;
    /// Sessions the pause left running (mid-turn, engine-bound, or with a
    /// terminal attached). While any remain the host stays awake: reaping
    /// would end them instead of pausing them.
    fn held_sessions(&self) -> Result<Vec<String>>;
    fn heartbeat(&self, url: String) -> BoxFuture<'_, Result<()>>;
    fn sockets(&self) -> Value;
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Reaped {
    pub terminated: Vec<u32>,
    pub killed: Vec<u32>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct QuiesceRecord {
    at: String,
    paused_sessions: Vec<String>,
    reaped: Reaped,
    errors: Vec<String>,
}

struct Shared {
    machine: Machine,
    blockers: Vec<Blocker>,
    last_quiesce: Option<QuiesceRecord>,
    quiesced_at: Option<String>,
    last_wake_at: Option<String>,
    watchdog: Option<Value>,
    restored: Option<Value>,
    /// Bumped by every inbound request. A quiesce that sees it move gives
    /// up: someone arrived while it was winding the host down.
    wakes: u64,
    /// Why the last quiesce attempt stayed awake, for the status page.
    last_postponed: Option<Value>,
}

pub struct IdleHost {
    config: Config,
    settings: SettingsSource,
    source: Arc<dyn EvidenceSource>,
    effects: Arc<dyn Effects>,
    shared: Mutex<Shared>,
    cancelled: tokio::sync::watch::Sender<bool>,
}

fn now_text() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

impl IdleHost {
    pub fn new(
        config: Config,
        settings: SettingsSource,
        source: Arc<dyn EvidenceSource>,
        effects: Arc<dyn Effects>,
    ) -> Arc<Self> {
        let restored = config
            .state_file
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if let Some(previous) = &restored {
            eprintln!(
                "server-mode: cold start; last quiesce at {} paused {} session(s), resumable on their next message",
                previous["at"].as_str().unwrap_or("?"),
                previous["pausedSessions"].as_array().map_or(0, Vec::len)
            );
        }
        let (cancelled, _) = tokio::sync::watch::channel(false);
        Arc::new(Self {
            shared: Mutex::new(Shared {
                machine: Machine::new(&settings()),
                blockers: vec![],
                last_quiesce: None,
                quiesced_at: None,
                last_wake_at: None,
                watchdog: None,
                restored,
                wakes: 0,
                last_postponed: None,
            }),
            config,
            settings,
            source,
            effects,
            cancelled,
        })
    }

    pub fn close(&self) {
        self.cancelled.send_replace(true);
    }

    /// Every inbound HTTP request except the bare health check and this
    /// module's own status page.
    pub fn inbound(&self) {
        let mut shared = self.shared.lock().unwrap();
        shared.wakes = shared.wakes.wrapping_add(1);
        if shared.machine.wake() {
            let at = now_text();
            eprintln!("server-mode: woke at {at} on an inbound request");
            shared.last_wake_at = Some(at);
            shared.quiesced_at = None;
            shared.watchdog = None;
        }
    }

    pub fn phase(&self) -> Phase {
        self.shared.lock().unwrap().machine.phase
    }

    pub fn status(&self) -> Value {
        let now = Instant::now();
        let shared = self.shared.lock().unwrap();
        let sockets = self.effects.sockets();
        json!({
            "serverMode": true,
            "phase": shared.machine.phase,
            "settings": (self.settings)(),
            "idleForSeconds": shared.machine.idle_for(now).map(|d| d.as_secs()),
            "quiescedAt": shared.quiesced_at,
            "quiescedForSeconds": shared.machine.quiesced_for(now).map(|d| d.as_secs()),
            "lastWakeAt": shared.last_wake_at,
            "blockers": shared.blockers,
            "lastQuiesce": shared.last_quiesce,
            "lastPostponed": shared.last_postponed,
            "restoredFrom": shared.restored,
            "watchdog": shared.watchdog,
            "sockets": sockets,
        })
    }

    async fn sample(&self) -> (Phase, Vec<Blocker>) {
        let now = chrono::Utc::now().timestamp_millis();
        let evidence = match tokio::time::timeout(Duration::from_secs(12), self.source.read()).await
        {
            Ok(Ok(evidence)) => evidence,
            Ok(Err(error)) => {
                let mut unknown = Evidence::unknown(now);
                unknown.sessions = Err(error.to_string());
                unknown
            }
            Err(_) => Evidence::unknown(now),
        };
        classify(&evidence)
    }

    /// One tick: sample, step, act. Public for tests.
    pub async fn tick(&self) -> Action {
        let settings = (self.settings)();
        let (observed, blockers) = self.sample().await;
        let (action, epoch) = {
            let mut shared = self.shared.lock().unwrap();
            shared.blockers = blockers;
            shared.machine.apply(&settings);
            (shared.machine.step(observed, Instant::now()), shared.wakes)
        };
        match action {
            Action::None => {}
            Action::Heartbeat => {
                if let Err(error) = self.effects.heartbeat(settings.heartbeat_url.clone()).await {
                    eprintln!("server-mode: keep-awake heartbeat failed: {error:#}");
                }
            }
            Action::Quiesce => self.quiesce(&settings, epoch).await,
            Action::Wake => {
                let at = now_text();
                eprintln!("server-mode: woke at {at}: work started while quiesced");
                let mut shared = self.shared.lock().unwrap();
                shared.last_wake_at = Some(at);
                shared.quiesced_at = None;
                shared.watchdog = None;
            }
            Action::Watchdog => {
                let report = self.effects.sockets();
                let quiet = self
                    .shared
                    .lock()
                    .unwrap()
                    .machine
                    .quiesced_for(Instant::now())
                    .unwrap_or_default()
                    .as_secs();
                eprintln!(
                    "server-mode: WATCHDOG: quiesced for {quiet}s and still running, so something is still sending. Sockets: {report}"
                );
                self.shared.lock().unwrap().watchdog = Some(json!({
                    "at": now_text(),
                    "quiescedForSeconds": quiet,
                    "sockets": report,
                }));
            }
        }
        action
    }

    /// Stay awake: an inbound request arrived, or something cannot be
    /// paused. Sessions already paused stay paused (each resumes on its next
    /// message); nothing has been killed yet.
    fn postpone(&self, why: String) {
        eprintln!("server-mode: staying awake: {why}");
        let mut shared = self.shared.lock().unwrap();
        shared.machine.postpone(Instant::now());
        shared.last_postponed = Some(json!({"at": now_text(), "reason": why}));
    }

    fn woken_since(&self, epoch: u64) -> bool {
        self.shared.lock().unwrap().wakes != epoch
    }

    async fn quiesce(&self, settings: &Settings, epoch: u64) {
        let mut errors = Vec::new();
        // 1. Pause sessions: the engine persists each one as Paused (its row
        //    and transcript are on the volume) and stops its provider.
        let paused = match self
            .effects
            .pause_sessions(!settings.keep_awake_while_waiting)
        {
            Ok(ids) => ids,
            Err(error) => {
                errors.push(format!("pause sessions: {error:#}"));
                vec![]
            }
        };
        if self.woken_since(epoch) {
            return self.postpone("a request arrived while quiescing".into());
        }
        // 2. Anything the pause could not stop keeps the host up. Reaping
        //    now would end those sessions instead of pausing them.
        match self.effects.held_sessions() {
            Ok(held) if held.is_empty() => {}
            Ok(held) => {
                return self.postpone(format!(
                    "{} session(s) could not be paused (mid-turn, engine-bound or with a terminal attached): {}",
                    held.len(),
                    held.join(", ")
                ));
            }
            Err(error) => return self.postpone(format!("session state unreadable: {error:#}")),
        }
        // 3. Look again: work may have started since the sample that chose
        //    to quiesce.
        let (observed, _) = self.sample().await;
        let sleepable = {
            let shared = self.shared.lock().unwrap();
            observed == Phase::Idle
                || (observed == Phase::WaitingOnUser && !shared.machine.keeps_awake_while_waiting())
        };
        if !sleepable || self.woken_since(epoch) {
            return self.postpone(format!("work resumed while quiescing ({observed:?})"));
        }
        // 4. Leftover agent CLIs with no session behind them: TERM, then KILL.
        let reaped = self.effects.reap_agents(self.config.kill_grace).await;
        let at = now_text();
        let record = QuiesceRecord {
            at: at.clone(),
            paused_sessions: paused,
            reaped,
            errors,
        };
        if let Some(path) = &self.config.state_file
            && let Ok(bytes) = serde_json::to_vec_pretty(&record)
        {
            let _ = std::fs::write(path, bytes);
        }
        let mut shared = self.shared.lock().unwrap();
        if shared.wakes != epoch {
            drop(shared);
            return self.postpone("a request arrived while quiescing".into());
        }
        eprintln!(
            "server-mode: quiesced at {at}: paused {} session(s), terminated {} and killed {} agent process(es){}",
            record.paused_sessions.len(),
            record.reaped.terminated.len(),
            record.reaped.killed.len(),
            if record.errors.is_empty() {
                String::new()
            } else {
                format!("; errors: {}", record.errors.join("; "))
            }
        );
        shared.machine.quiesced(Instant::now());
        shared.quiesced_at = Some(at);
        shared.last_quiesce = Some(record);
        shared.last_postponed = None;
        shared.watchdog = None;
    }

    pub async fn run(self: Arc<Self>, hub: crate::Handle) -> Result<()> {
        let mut cancelled = self.cancelled.subscribe();
        if *cancelled.borrow() {
            return Ok(());
        }
        tokio::select! {r=hub.ready()=>{r?;},_=cancelled.changed()=>return Ok(())}
        let settings = (self.settings)();
        eprintln!(
            "server-mode: server mode on: quiesce after {}s idle, pause quiet sessions after {}, keepAwakeWhileWaiting={}",
            settings.idle_grace.as_secs(),
            settings
                .session_idle_shutdown
                .map_or("never".to_owned(), |d| format!("{}s", d.as_secs())),
            settings.keep_awake_while_waiting
        );
        for warning in &settings.warnings {
            eprintln!("server-mode: {warning}");
        }
        let mut ticker = tokio::time::interval(self.config.sample);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancelled.changed() => return Ok(()),
                _ = ticker.tick() => { self.tick().await; }
            }
        }
    }
}

// ---- the real effects ------------------------------------------------

pub struct HostEffects {
    pub engine: Option<claudemon::daemon::embedded::EmbeddedClient>,
    /// [`Config::dedicated_host`].
    pub dedicated_host: bool,
}

impl Effects for HostEffects {
    fn pause_sessions(&self, include_waiting: bool) -> Result<Vec<String>> {
        match &self.engine {
            Some(engine) => engine.quiesce_sessions(include_waiting),
            None => Ok(vec![]),
        }
    }
    fn reap_agents(&self, grace: Duration) -> BoxFuture<'_, Reaped> {
        Box::pin(reap(grace, self.dedicated_host))
    }
    fn held_sessions(&self) -> Result<Vec<String>> {
        match &self.engine {
            Some(engine) => engine.held_sessions(),
            None => Ok(vec![]),
        }
    }
    fn heartbeat(&self, url: String) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            client.head(url).send().await?;
            Ok(())
        })
    }
    fn sockets(&self) -> Value {
        sockets::report()
    }
}

/// Agent CLIs a quiesce removes: `claude` by name, or Claude Code's npm
/// package by path (`node .../@anthropic-ai/claude-code/cli.js`).
fn is_agent(comm: &str, argv: &[String]) -> bool {
    let base = |s: &str| s.rsplit('/').next().unwrap_or(s).to_owned();
    comm == "claude"
        || argv.first().is_some_and(|a| base(a) == "claude")
        || argv
            .iter()
            .take(3)
            .any(|a| a.contains("@anthropic-ai/claude-code/"))
}

/// An agent process and the process that started it (its parent now).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Running {
    pid: u32,
    agent: bool,
    parent: u32,
}

/// The agents a quiesce may remove: `me`'s descendants, or every one on a
/// machine given over to this hub.
fn reapable(running: &[Running], me: u32, dedicated: bool) -> Vec<u32> {
    let parents: BTreeMap<u32, u32> = running.iter().map(|r| (r.pid, r.parent)).collect();
    let ours = |mut pid: u32| {
        // Bounded: a table read while processes come and go could loop.
        for _ in 0..running.len() {
            match parents.get(&pid) {
                Some(parent) if *parent == me => return true,
                Some(parent) => pid = *parent,
                None => return false,
            }
        }
        false
    };
    running
        .iter()
        .filter(|r| r.agent && r.pid != me && (dedicated || ours(r.pid)))
        .map(|r| r.pid)
        .collect()
}

/// This user's processes (everyone's for root).
#[cfg(target_os = "linux")]
fn processes() -> Vec<Running> {
    let uid = unsafe { libc::geteuid() };
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return vec![];
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        let Ok(status) = std::fs::read_to_string(dir.join("status")) else {
            continue;
        };
        let owner = status
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u32>().ok());
        if uid != 0 && owner != Some(uid) {
            continue;
        }
        if status
            .lines()
            .find_map(|l| l.strip_prefix("State:"))
            .is_some_and(|s| s.trim_start().starts_with('Z'))
        {
            continue;
        }
        let comm = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
        let argv: Vec<String> = std::fs::read(dir.join("cmdline"))
            .unwrap_or_default()
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let parent = status
            .lines()
            .find_map(|l| l.strip_prefix("PPid:"))
            .and_then(|l| l.trim().parse().ok())
            .unwrap_or(0);
        out.push(Running {
            pid,
            agent: is_agent(comm.trim(), &argv),
            parent,
        });
    }
    out
}
#[cfg(not(target_os = "linux"))]
fn processes() -> Vec<Running> {
    vec![]
}

#[cfg(unix)]
fn signal(pid: u32, sig: i32) {
    unsafe {
        libc::kill(pid as i32, sig);
    }
}

#[cfg(unix)]
async fn reap(grace: Duration, dedicated: bool) -> Reaped {
    let terminated = reapable(&processes(), std::process::id(), dedicated);
    for pid in &terminated {
        signal(*pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + grace;
    let mut left = terminated.clone();
    while !left.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        // By pid alone: one whose parent has gone is still the same process.
        let live: BTreeSet<u32> = processes()
            .iter()
            .filter(|r| r.agent)
            .map(|r| r.pid)
            .collect();
        left.retain(|pid| live.contains(pid));
    }
    for pid in &left {
        signal(*pid, libc::SIGKILL);
    }
    Reaped {
        terminated,
        killed: left,
    }
}
#[cfg(not(unix))]
async fn reap(_grace: Duration, _dedicated: bool) -> Reaped {
    Reaped::default()
}

/// `ss -tnp` without `ss`: TCP and connected UDP sockets from /proc, with the
/// owning process found through each process's fd table.
pub mod sockets {
    use super::*;

    #[derive(Clone, Debug, Serialize, PartialEq, Eq)]
    pub struct Socket {
        pub proto: &'static str,
        pub local: String,
        pub remote: String,
        pub state: &'static str,
        pub direction: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub pid: Option<u32>,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub process: String,
        #[serde(skip)]
        pub inode: u64,
        #[serde(skip)]
        pub local_port: u16,
    }

    fn state_name(code: u8) -> &'static str {
        match code {
            0x01 => "ESTABLISHED",
            0x02 => "SYN_SENT",
            0x03 => "SYN_RECV",
            0x04 => "FIN_WAIT1",
            0x05 => "FIN_WAIT2",
            0x06 => "TIME_WAIT",
            0x07 => "CLOSE",
            0x08 => "CLOSE_WAIT",
            0x09 => "LAST_ACK",
            0x0A => "LISTEN",
            0x0B => "CLOSING",
            _ => "UNKNOWN",
        }
    }

    /// `0100007F:1F90` (v4) or 32 hex digits (v6), each 32-bit word in host
    /// (little-endian) order.
    pub fn parse_address(raw: &str) -> Option<(std::net::IpAddr, u16)> {
        let (ip, port) = raw.split_once(':')?;
        let port = u16::from_str_radix(port, 16).ok()?;
        let words: Vec<u32> = (0..ip.len() / 8)
            .map(|i| u32::from_str_radix(&ip[i * 8..i * 8 + 8], 16))
            .collect::<Result<_, _>>()
            .ok()?;
        let ip = match words.len() {
            // The kernel prints each word as a native integer.
            1 => std::net::IpAddr::V4(std::net::Ipv4Addr::from(words[0].to_ne_bytes())),
            4 => {
                let mut bytes = [0u8; 16];
                for (i, w) in words.iter().enumerate() {
                    bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_ne_bytes());
                }
                let v6 = std::net::Ipv6Addr::from(bytes);
                match v6.to_ipv4_mapped() {
                    Some(v4) => std::net::IpAddr::V4(v4),
                    None => std::net::IpAddr::V6(v6),
                }
            }
            _ => return None,
        };
        Some((ip, port))
    }

    /// One /proc/net table. UDP rows count only when connected.
    pub fn parse_table(proto: &'static str, text: &str) -> Vec<Socket> {
        let mut out = Vec::new();
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            let (Some((lip, lport)), Some((rip, rport))) =
                (parse_address(cols[1]), parse_address(cols[2]))
            else {
                continue;
            };
            let code = u8::from_str_radix(cols[3], 16).unwrap_or(0);
            let state = if proto.starts_with("udp") {
                if code != 0x01 {
                    continue;
                }
                "CONNECTED"
            } else {
                state_name(code)
            };
            out.push(Socket {
                proto,
                local: std::net::SocketAddr::new(lip, lport).to_string(),
                remote: std::net::SocketAddr::new(rip, rport).to_string(),
                state,
                direction: if rip.is_loopback() || rip.is_unspecified() {
                    "local"
                } else {
                    "outbound"
                },
                pid: None,
                process: String::new(),
                inode: cols[9].parse().unwrap_or(0),
                local_port: lport,
            });
        }
        out
    }

    /// Classify: a socket on a port we listen on was accepted (inbound).
    pub fn classify(mut all: Vec<Socket>) -> Vec<Socket> {
        let listening: BTreeSet<u16> = all
            .iter()
            .filter(|s| s.state == "LISTEN")
            .map(|s| s.local_port)
            .collect();
        all.retain(|s| !matches!(s.state, "LISTEN" | "TIME_WAIT" | "CLOSE"));
        for s in &mut all {
            if s.direction == "outbound" && listening.contains(&s.local_port) {
                s.direction = "inbound";
            }
        }
        all
    }

    #[cfg(target_os = "linux")]
    fn owners() -> HashMap<u64, (u32, String)> {
        let mut map = HashMap::new();
        each_holder(|inode, pid, comm| {
            map.insert(inode, (pid, comm.to_owned()));
        });
        map
    }

    /// Every socket of every process this user may look at: its inode, the
    /// process and that one's name. Several processes can hold one socket.
    #[cfg(target_os = "linux")]
    fn each_holder(mut held: impl FnMut(u64, u32, &str)) {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            let comm = std::fs::read_to_string(entry.path().join("comm"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            for fd in fds.flatten() {
                if let Ok(target) = std::fs::read_link(fd.path())
                    && let Some(inode) = target
                        .to_str()
                        .and_then(|t| t.strip_prefix("socket:["))
                        .and_then(|t| t.strip_suffix(']'))
                        .and_then(|t| t.parse::<u64>().ok())
                {
                    held(inode, pid, &comm);
                }
            }
        }
    }

    /// Every listening TCP socket whose processes this user may look at: its
    /// address and each process that holds it.
    #[cfg(target_os = "linux")]
    pub fn listening() -> Vec<(std::net::SocketAddr, u32)> {
        let mut holders: HashMap<u64, Vec<u32>> = HashMap::new();
        each_holder(|inode, pid, _| holders.entry(inode).or_default().push(pid));
        [("tcp", "/proc/net/tcp"), ("tcp6", "/proc/net/tcp6")]
            .into_iter()
            .filter_map(|(proto, path)| Some((proto, std::fs::read_to_string(path).ok()?)))
            .flat_map(|(proto, text)| parse_table(proto, &text))
            .filter(|socket| socket.state == "LISTEN")
            .filter_map(|s| Some((s.local.parse().ok()?, holders.get(&s.inode)?)))
            .flat_map(|(address, pids)| pids.iter().map(move |pid| (address, *pid)))
            .collect()
    }

    #[cfg(target_os = "linux")]
    pub fn report() -> Value {
        let mut all = Vec::new();
        for (proto, path) in [
            ("tcp", "/proc/net/tcp"),
            ("tcp6", "/proc/net/tcp6"),
            ("udp", "/proc/net/udp"),
            ("udp6", "/proc/net/udp6"),
        ] {
            if let Ok(text) = std::fs::read_to_string(path) {
                all.extend(parse_table(proto, &text));
            }
        }
        let owners = owners();
        let mut sockets = classify(all);
        for s in &mut sockets {
            if let Some((pid, comm)) = owners.get(&s.inode) {
                s.pid = Some(*pid);
                s.process = comm.clone();
            }
        }
        let outbound: Vec<&Socket> = sockets
            .iter()
            .filter(|s| s.direction == "outbound")
            .collect();
        let inbound: Vec<&Socket> = sockets
            .iter()
            .filter(|s| s.direction == "inbound")
            .collect();
        json!({
            "outboundCount": outbound.len(),
            "outbound": outbound,
            "inbound": inbound,
        })
    }
    #[cfg(not(target_os = "linux"))]
    pub fn report() -> Value {
        json!({"outboundCount": null, "unsupported": "socket inspection needs Linux /proc"})
    }
}

#[cfg(test)]
#[path = "idle_host_tests.rs"]
mod tests;
