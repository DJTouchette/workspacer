//! Keeps this computer from going to sleep while an agent, a background task
//! or a job works on it (`agents.keepAwake`, off unless exactly `true`).
//!
//! Every few seconds the hub looks at its own sessions and jobs. While one of
//! them really works it holds a sleep lock ([`lock`]), and lets go
//! [`LINGER`] after the last one stopped. A session that waits for the user
//! does not hold it, nor does one of a linked machine: that machine has its
//! own hub and setting.
//!
//! Not to be confused with `server.keepAwakeWhileWaiting`, which keeps a cloud
//! host's *traffic* going while a card waits (see [`super::idle_host`]).
mod lock;

use crate::services::{
    Services,
    scheduling::work_queue::{Item, RUNNING},
    sessions::sidebar,
};
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use lock::{Hold, Power};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::time::Instant;

const SAMPLE: Duration = Duration::from_secs(10);
/// How long after work stopped the computer is let go: the gap between a turn
/// and the message, or the queued step, that follows it.
const LINGER: Duration = Duration::from_secs(60);
/// A lock that could not be had is asked for again this much later.
const RETRY: Duration = Duration::from_secs(10 * 60);
const READ: Duration = Duration::from_secs(8);
/// A background task older than this no longer counts, nor a session of which
/// nothing was heard for so long (a command that hangs). Nothing tells a dev
/// server somebody forgot from a long build, and a computer must not stay
/// awake for days over the first.
const TASK_MAX_MS: i64 = 4 * 60 * 60_000;
/// A turn silent for this long (no output, no command running) is stuck, or
/// its connection is gone.
const SILENT_MAX_MS: i64 = 30 * 60_000;

/// Whether the user wants it. Anything but `true` is off.
pub fn enabled(config: &Value) -> bool {
    config["agents"]["keepAwake"] == true
}

/// What the hub knows of the work on this computer at one moment.
#[derive(Default)]
struct Sample {
    sessions: Vec<Value>,
    /// A job's command or call or a queued script is running, a session is
    /// being launched, or chats are being backed up or imported.
    busy: bool,
}

/// Decides from samples; holds nothing itself.
#[derive(Default)]
struct Watch {
    /// When a session's count of background tasks, for a provider that lists
    /// none, was first seen above zero (epoch ms).
    tasks_since: BTreeMap<String, i64>,
    worked_at: Option<Instant>,
}

impl Watch {
    /// Whether to hold the lock after `sample`; `None` is a failed reading,
    /// which changes nothing until [`LINGER`] is over.
    fn step(&mut self, sample: Option<&Sample>, now_ms: i64, now: Instant) -> bool {
        if sample.is_some_and(|sample| self.works(sample, now_ms)) {
            self.worked_at = Some(now);
        }
        self.worked_at
            .is_some_and(|at| now.saturating_duration_since(at) < LINGER)
    }

    fn works(&mut self, sample: &Sample, now_ms: i64) -> bool {
        let mut counted = BTreeMap::new();
        let mut works = sample.busy;
        for row in &sample.sessions {
            let now = sidebar::activity(row);
            if now.stopped {
                continue;
            }
            let silent = row["quiet_since"]
                .as_i64()
                .is_some_and(|since| now_ms - since > SILENT_MAX_MS);
            // Codex put itself to sleep. A short rest is part of the work; for
            // a long one the computer may sleep as well.
            let silent = silent
                || row["resting_until"]
                    .as_i64()
                    .is_some_and(|until| until - now_ms > SILENT_MAX_MS);
            let silent = silent
                || row["updated_at"]
                    .as_str()
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| now_ms - at.timestamp_millis() > TASK_MAX_MS);
            // While a card waits, a subagent that reads as running may be the
            // one that asks. A shell in the background asks nobody.
            works |= now.working && !silent || now.agents && !now.blocked && !silent;
            works |= match row["background_task_list"].as_array() {
                Some(tasks) if !tasks.is_empty() => tasks
                    .iter()
                    .any(|task| task_works(task, now_ms, now.blocked)),
                _ if row["background_tasks"].as_u64().unwrap_or(0) > 0 => {
                    let id = row["session_id"].as_str().unwrap_or("").to_owned();
                    let since = *self.tasks_since.get(&id).unwrap_or(&now_ms);
                    counted.insert(id, since);
                    now_ms - since < TASK_MAX_MS
                }
                _ => false,
            };
        }
        self.tasks_since = counted;
        works
    }
}

/// A script in the work queue has no session to tell of it.
fn script_runs(items: &[Item]) -> bool {
    let mut items = items.iter();
    items.any(|item| item.state == RUNNING && item.kind != "spawn")
}

fn task_works(task: &Value, now_ms: i64, blocked: bool) -> bool {
    let over = !task["endedAt"].is_null()
        || matches!(
            task["status"].as_str().unwrap_or("").trim(),
            "completed" | "failed" | "killed" | "stopped"
        );
    let shell = task["taskType"] == "local_bash";
    !over
        // The CLI's own word for one that only watches.
        && task["ambient"] != true
        && (shell || !blocked)
        && task["startedAt"]
            .as_i64()
            .is_none_or(|at| now_ms - at < TASK_MAX_MS)
}

/// The lock and the asking for it.
struct Keeper<P: Power> {
    power: P,
    held: Option<P::Hold>,
    retry_at: Option<Instant>,
}

impl<P: Power> Keeper<P> {
    fn new(power: P) -> Self {
        Self {
            power,
            held: None,
            retry_at: None,
        }
    }

    fn set(&mut self, on: bool, now: Instant) {
        if !on {
            if self.held.take().is_some() {
                tracing::info!("work stopped: this computer may sleep again");
            }
            self.retry_at = None;
            return;
        }
        if let Some(held) = &mut self.held {
            let Err(error) = held.check() else { return };
            self.held = None;
            self.failed(&error, now);
            return;
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return;
        }
        match self.power.hold() {
            Ok(held) => {
                self.held = Some(held);
                tracing::info!("keeping this computer awake while work goes on");
            }
            Err(error) => self.failed(&error, now),
        }
    }

    fn failed(&mut self, error: &anyhow::Error, now: Instant) {
        tracing::warn!(error = %format!("{error:#}"), "could not keep this computer awake");
        self.retry_at = Some(now + RETRY);
    }
}

/// The running watch. Dropping or closing it lets the computer sleep.
pub(crate) struct KeepAwake(tokio::task::JoinHandle<()>);

impl KeepAwake {
    /// Only for a hub with an engine and a configuration: the setting is the
    /// user's, and the work is on this computer.
    pub(crate) fn start(services: &Services) -> Option<Self> {
        let engine = services.host.engine.clone()?;
        let config = services.config.clone()?;
        let jobs = services.jobs.as_ref().map(|jobs| jobs.service.clone());
        let launches = services.spawn_coordinator.clone();
        let queue = services.work_queue.clone();
        // What it did when it was last asked, should it not answer.
        let was_copying = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let read = move || {
            let (engine, jobs, launches) = (engine.clone(), jobs.clone(), launches.clone());
            let (queue, was_copying) = (queue.clone(), was_copying.clone());
            async move {
                let sessions = sessions(&engine).await?;
                let job = jobs
                    .and_then(|jobs| jobs.schedule().ok())
                    .is_some_and(|jobs| jobs.iter().any(|job| job.running));
                // What the user asked for; old chats can go another time.
                if let Ok(work) = crate::services::sessions::retention::at_work(&engine).await {
                    let copies = matches!(work.as_deref(), Some("backup" | "import"));
                    was_copying.store(copies, std::sync::atomic::Ordering::Relaxed);
                }
                let copying = was_copying.load(std::sync::atomic::Ordering::Relaxed);
                let launching = launches.is_some_and(|launches| launches.active_count() > 0);
                Some(Sample {
                    sessions,
                    busy: job
                        || launching
                        || copying
                        || queue.is_some_and(|queue| script_runs(&queue.snapshot())),
                })
            }
        };
        Some(Self(tokio::spawn(run(
            lock::System,
            move || enabled(&config.get()),
            Arc::new(read),
        ))))
    }

    pub(crate) async fn close(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn sessions(engine: &EmbeddedClient) -> Option<Vec<Value>> {
    let request = engine.request(Command::Request {
        method: "GET".into(),
        path: "/sessions?state_only=true".into(),
        payload: None,
    });
    match tokio::time::timeout(READ, request).await.ok()?.ok()? {
        Value::Array(rows) => Some(rows),
        _ => None,
    }
}

async fn run<P, F>(power: P, wanted: impl Fn() -> bool, read: Arc<impl Fn() -> F>)
where
    P: Power,
    F: Future<Output = Option<Sample>>,
{
    let mut keeper = Keeper::new(power);
    let mut watch = Watch::default();
    loop {
        if wanted() {
            let sample = read().await;
            let now_ms = chrono::Utc::now().timestamp_millis();
            let now = Instant::now();
            // Asked again: it may have been switched off during the reading.
            keeper.set(watch.step(sample.as_ref(), now_ms, now) && wanted(), now);
        } else {
            watch = Watch::default();
            keeper.set(false, Instant::now());
        }
        tokio::time::sleep(SAMPLE).await;
    }
}

#[cfg(test)]
mod tests;
