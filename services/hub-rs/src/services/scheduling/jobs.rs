//! Host-owned job specifications, scheduling and invocation history.
#[cfg(test)]
mod device_tests;
#[cfg(test)]
mod docs_tests;
mod events;
#[cfg(test)]
mod execution_tests;
mod follow;
mod go_regex;
#[cfg(test)]
mod reference_tests;
#[cfg(test)]
mod restart_tests;
use crate::retired::{self, Retired};
use crate::runtime::params::{lenient, parse};
use crate::services::launch::codex_access;
use crate::{Caller, Handle, client::Client, protocol::Event};
use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Datelike, Days, Local, NaiveTime, Offset, TimeZone, Timelike, Utc};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;
use workspacer_kernel::{JobId, methods};

const ACTION_FIELDS: &[&str] = &["kind", "spawn", "call", "shell"];
const SPAWN_FIELDS: &[&str] = &[
    "cwd",
    "prompt",
    "context",
    "provider",
    "acpAgent",
    "model",
    "effort",
    "permissionMode",
    "worktree",
];
/// What a spawn action hands its launch as it stands, run here or queued.
const LAUNCH_FIELDS: [&str; 5] = ["provider", "acpAgent", "model", "effort", "permissionMode"];
const CONTEXT_FIELDS: &[&str] = &[
    "kind",
    "shell",
    "call",
    "skipIfEmpty",
    "skipUnlessMatch",
    "ignoreExitCode",
];
const SHELL_FIELDS: &[&str] = &["command", "cwd"];
const CALL_FIELDS: &[&str] = &["method", "params"];
const JOB_FIELDS: &[&str] = &[
    "id",
    "name",
    "enabled",
    "trigger",
    "action",
    "proposedBy",
    "replaces",
    "host",
    "priority",
    "createdBy",
    "createdAt",
    "updatedAt",
];
/// `createdBy` on a job the user's assistant (the Lookout) wrote.
pub const BY_ASSISTANT: &str = "lookout";
/// The most jobs the assistant may have written, proposals included.
pub const MAX_ASSISTANT_JOBS: usize = 20;
/// The permission modes an assistant's job may ask for: none that skips
/// the Provider's own approvals. Codex's `workspace` never asks, but what it
/// would have asked about is refused.
const ASSISTANT_MODES: &[&str] = &[
    "",
    "default",
    "plan",
    "acceptEdits",
    "read-only",
    "workspace",
];
const TRIGGER_FIELDS: &[&str] = &["kind", "everyMinutes", "at", "days", "once", "event"];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Trigger {
    #[serde(deserialize_with = "null_default")]
    pub kind: String,
    #[serde(skip_serializing_if = "is_zero")]
    #[serde(deserialize_with = "null_default")]
    pub every_minutes: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub at: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(deserialize_with = "nullable_days")]
    pub days: Vec<i32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub once: String,
    /// What an `event` trigger waits for: one of [`events::EVENTS`].
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub event: String,
}
fn null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
fn nullable_days<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<i32>, D::Error> {
    Ok(Option::<Vec<Option<i32>>>::deserialize(deserializer)?
        .unwrap_or_default()
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect())
}
fn is_zero(n: &i64) -> bool {
    *n == 0
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Job {
    #[serde(deserialize_with = "null_default")]
    pub id: String,
    #[serde(deserialize_with = "null_default")]
    pub name: String,
    #[serde(deserialize_with = "null_default")]
    pub enabled: bool,
    #[serde(deserialize_with = "null_default")]
    pub trigger: Trigger,
    pub action: Value,
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub proposed_by: String,
    /// On a proposal: the id of the existing job it would change. Approving
    /// it rewrites that job's name, trigger and action in place (keeping its
    /// id, history and on/off state) and drops the proposal row.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub replaces: String,
    /// Where a spawn or shell action runs: empty runs it inline as always;
    /// `local`, a federation peer name or `any` submits a work-queue item
    /// instead (docs/host-work-queue.md).
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub host: String,
    /// The queue item's priority; only used when `host` is set.
    #[serde(skip_serializing_if = "is_zero")]
    #[serde(deserialize_with = "null_default")]
    pub priority: i64,
    /// [`BY_ASSISTANT`] on a job the user's assistant wrote: always a plain
    /// spawn that never takes `agents.jobFullAccess` (see [`validate`]).
    /// It only narrows what a job may do, so it needs no proof.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub created_by: String,
    #[serde(deserialize_with = "null_default")]
    pub created_at: i64,
    #[serde(deserialize_with = "null_default")]
    pub updated_at: i64,
}
impl Job {
    pub fn is_proposal(&self) -> bool {
        !self.proposed_by.trim().is_empty()
    }
    /// Written by the user's assistant (the Lookout).
    pub fn by_assistant(&self) -> bool {
        self.created_by == BY_ASSISTANT
    }
    /// Runs on its own schedule (not only on demand).
    pub fn is_scheduled(&self) -> bool {
        self.trigger.kind != "manual"
    }
    /// Starts when something happens ([`events`]).
    pub fn on_event(&self) -> bool {
        self.trigger.kind == events::KIND
    }
    /// Runs through the work queue rather than inline.
    pub fn is_queued(&self) -> bool {
        !self.host.is_empty() && matches!(string(&self.action, "kind"), "spawn" | "shell")
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Run {
    #[serde(deserialize_with = "null_default")]
    pub job_id: String,
    #[serde(deserialize_with = "null_default")]
    pub started_at: i64,
    #[serde(skip_serializing_if = "is_zero")]
    #[serde(deserialize_with = "null_default")]
    pub finished_at: i64,
    #[serde(deserialize_with = "null_default")]
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub detail: String,
    /// The session it started (`hub:<peer>/<id>` on a linked machine), for a
    /// client to open.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "null_default")]
    pub session_id: String,
}
/// The sessions that `action` names, in a call it makes or a launch.
fn named_sessions(action: &Value, ids: &mut BTreeSet<String>) {
    match action {
        Value::Object(fields) => {
            for (key, value) in fields {
                match value.as_str() {
                    Some(id) if matches!(key.as_str(), "sessionId" | "resumeSessionId") => {
                        ids.insert(id.to_owned());
                    }
                    _ => named_sessions(value, ids),
                }
            }
        }
        Value::Array(steps) => steps.iter().for_each(|step| named_sessions(step, ids)),
        _ => {}
    }
}
pub fn validate(job: &Job) -> Result<()> {
    check_keys(&job.action, ACTION_FIELDS)?;
    if job.name.trim().is_empty() {
        bail!("job needs a name");
    }
    if !job.host.is_empty()
        && job.host != "local"
        && job.host != "any"
        && !crate::services::scheduling::work_queue::peer_name_shaped(&job.host)
    {
        bail!("host must be \"\", \"local\", \"any\" or a federation peer name");
    }
    if !(-1_000_000..=1_000_000).contains(&job.priority) {
        bail!("priority must be an integer between -1000000 and 1000000");
    }
    if !job.host.is_empty() && string(&job.action, "kind") == "call" {
        bail!("a call action runs inline; host applies only to spawn and shell actions");
    }
    match job.trigger.kind.as_str() {
        "interval" => {
            if job.trigger.every_minutes < 1 {
                bail!("interval trigger needs everyMinutes >= 1");
            }
            if chrono::Duration::try_minutes(job.trigger.every_minutes).is_none() {
                bail!("interval exceeds supported duration");
            }
        }
        "daily" => {
            NaiveTime::parse_from_str(&job.trigger.at, "%H:%M")
                .map_err(|e| anyhow!("daily trigger needs at as HH:MM: {e}"))?;
            if job.trigger.days.iter().any(|d| !(0..=6).contains(d)) {
                bail!("daily trigger day out of range");
            }
        }
        "once" => {
            DateTime::parse_from_rfc3339(&job.trigger.once)
                .map_err(|e| anyhow!("once trigger needs an RFC3339 time: {e}"))?;
        }
        "manual" => (),
        events::KIND => {
            if !events::EVENTS.contains(&job.trigger.event.as_str()) {
                bail!(
                    "event trigger needs event as one of {}",
                    events::EVENTS.join(", ")
                );
            }
            // What happened goes to an agent, marked as data; a command or a
            // call has no place for it.
            if string(&job.action, "kind") != "spawn" {
                bail!("an event can only start an agent (a spawn action)");
            }
            if !job.host.is_empty() {
                bail!("a job that starts on an event runs on this hub (no host)");
            }
        }
        _ => bail!("unknown trigger kind {:?}", job.trigger.kind),
    }
    match job.action["kind"].as_str().unwrap_or("") {
        "spawn" => {
            let spawn = &job.action["spawn"];
            check_keys(spawn, SPAWN_FIELDS)?;
            for key in [
                "cwd",
                "prompt",
                "provider",
                "acpAgent",
                "model",
                "effort",
                "permissionMode",
            ] {
                optional_type(spawn, key, Value::is_string, "a string")?;
            }
            optional_type(spawn, "worktree", Value::is_boolean, "a boolean")?;
            if string(spawn, "cwd").trim().is_empty() || string(spawn, "prompt").trim().is_empty() {
                bail!("spawn action needs cwd and prompt");
            }
            codex_access::named(
                string(spawn, "provider").trim(),
                string(spawn, "permissionMode").trim(),
            )?;
            if let Some(steps) = spawn.get("context").filter(|v| !v.is_null()) {
                let steps = steps
                    .as_array()
                    .ok_or_else(|| anyhow!("context must be an array"))?;
                if steps.len() > 4 {
                    bail!("at most 4 context steps (got {})", steps.len());
                }
                for (index, step) in steps.iter().enumerate() {
                    check_keys(step, CONTEXT_FIELDS)?;
                    for key in ["skipIfEmpty", "ignoreExitCode"] {
                        optional_type(step, key, Value::is_boolean, "a boolean")?;
                    }
                    optional_type(step, "skipUnlessMatch", Value::is_string, "a string")?;
                    validate_step(step).map_err(|e| anyhow!("context step {}: {e}", index + 1))?;
                    if !string(step, "skipUnlessMatch").is_empty() {
                        go_regex::compile(string(step, "skipUnlessMatch")).map_err(|e| {
                            anyhow!(
                                "context step {} has an invalid skipUnlessMatch: {e}",
                                index + 1
                            )
                        })?;
                    }
                }
            }
        }
        "call" | "shell" => validate_step(&job.action)?,
        _ => bail!("unknown action kind {:?}", job.action["kind"]),
    }
    if job.by_assistant() {
        validate_assistant(job)?;
    }
    Ok(())
}
/// What a job the user's assistant wrote may be: a spawn of one session
/// with a prompt, no wider than a launch the assistant could start itself.
/// No context steps (no shell or capability call runs before it), no work
/// queue host, and no permission mode that skips the Provider's approvals.
fn validate_assistant(job: &Job) -> Result<()> {
    if string(&job.action, "kind") != "spawn" {
        bail!("an assistant's job can only start a session (a spawn action)");
    }
    let spawn = &job.action["spawn"];
    if spawn
        .get("context")
        .is_some_and(|steps| !steps.is_null() && steps.as_array().is_none_or(|s| !s.is_empty()))
    {
        bail!("an assistant's job takes no context steps");
    }
    if !job.host.is_empty() {
        bail!("an assistant's job runs on this hub (no host)");
    }
    if !ASSISTANT_MODES.contains(&string(spawn, "permissionMode")) {
        bail!(
            "an assistant's job may use permissionMode default, plan or acceptEdits, or read-only or workspace for codex, only"
        );
    }
    Ok(())
}
/// A proposed change and the job it changes are written by the same hand:
/// only the assistant proposes changes to the assistant's jobs, and the
/// assistant never proposes changes to the user's. The user edits either
/// directly with `jobs.upsert`, which keeps the row's `createdBy`.
fn same_author(target: &Job, change: &Job) -> Result<()> {
    match (target.by_assistant(), change.by_assistant()) {
        (true, false) => bail!(
            "{:?} is a job the user's assistant wrote; only the assistant proposes changes to it (the user edits it in Jobs)",
            target.name
        ),
        (false, true) => bail!(
            "only a job the assistant wrote can be changed this way; the user changes their own jobs"
        ),
        _ => Ok(()),
    }
}
/// The index of the approved job a proposal names in `replaces`.
fn live_target(jobs: &[Job], id: &str) -> Result<usize> {
    jobs.iter()
        .position(|j| j.id == id && !j.is_proposal())
        .ok_or_else(|| anyhow!("replaces {id:?}, which is not an existing approved job"))
}
/// The `call` objects a job invokes: a call action's own, or a spawn's
/// call context steps'.
fn calls(action: &Value) -> Vec<&Value> {
    match string(action, "kind") {
        "call" => action.get("call").into_iter().collect(),
        "spawn" => action["spawn"]["context"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|step| string(step, "kind") == "call")
            .filter_map(|step| step.get("call"))
            .collect(),
        _ => vec![],
    }
}
fn calls_mut(action: &mut Value) -> Vec<&mut Value> {
    match string(action, "kind") {
        "call" => action.get_mut("call").into_iter().collect(),
        "spawn" => action
            .get_mut("spawn")
            .and_then(|spawn| spawn.get_mut("context"))
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter(|step| string(step, "kind") == "call")
            .filter_map(|step| step.get_mut("call"))
            .collect(),
        _ => vec![],
    }
}
/// Rewrite each method the job calls that a later release renamed or merged
/// (contracts/backend-capabilities.json, compiled in) to the name the hub
/// answers now. True when one changed, so the caller persists it once.
fn upgrade_methods(job: &mut Job) -> bool {
    let mut changed = false;
    for call in calls_mut(&mut job.action) {
        let Some(method) = call.get("method").and_then(Value::as_str) else {
            continue;
        };
        if let Some(Retired::Replaced(new)) = retired::lookup(method) {
            eprintln!(
                "jobs: job {:?} calls {method}, now named {new}; rewritten",
                job.name
            );
            call["method"] = json!(new);
            changed = true;
        }
    }
    changed
}
/// What is wrong with the methods a stored job calls: each one this release
/// removed with no replacement. The job stays (the owner edits or removes
/// it); its runs fail with the same words.
fn method_problems(action: &Value) -> Vec<String> {
    calls(action)
        .into_iter()
        .filter_map(|call| {
            let method = string(call, "method");
            match retired::lookup(method)? {
                Retired::Dropped(reason) => Some(dropped(method, reason)),
                Retired::Replaced(_) => None,
            }
        })
        .collect()
}
fn dropped(method: &str, reason: &str) -> String {
    format!("{method} is no longer a hub method, so this job cannot call it: {reason}")
}
/// A job being proposed or saved may call only a method some hub answers:
/// one in the vocabulary, or a name outside every core namespace (a plugin
/// registers its own at runtime, so those are not refused).
fn check_methods(action: &Value) -> Result<()> {
    for call in calls(action) {
        let method = string(call, "method");
        if let Some(Retired::Dropped(reason)) = retired::lookup(method) {
            bail!("{}", dropped(method, reason));
        }
        refuse_personal(method)?;
        let namespace = method.split('.').next().unwrap_or("");
        let core = workspacer_kernel::vocabulary::ALL_METHODS
            .iter()
            .any(|known| known.split('.').next() == Some(namespace));
        if core && !retired::is_current(method) {
            bail!("{method} is not a hub method");
        }
    }
    Ok(())
}
/// A job runs with the owner's authority, and an agent may propose one: what
/// only the user may say in person is not a job's to call, by any name.
fn refuse_personal(method: &str) -> Result<()> {
    if crate::auth::personal(method) {
        bail!("{method} is only the user's to call, never a job's");
    }
    Ok(())
}
/// The name a run calls: renamed methods are followed even if the spec on
/// disk has not been rewritten yet; a dropped one fails the run. A spec that
/// was not saved through this hub is held to the same limits as one that was.
fn runnable(method: &str) -> Result<&str> {
    refuse_personal(method)?;
    let method = match retired::lookup(method) {
        None => method,
        Some(Retired::Replaced(new)) => new,
        Some(Retired::Dropped(reason)) => bail!("{}", dropped(method, reason)),
    };
    refuse_target(method)?;
    Ok(method)
}
/// A job changes no jobs, and reaches no other hub.
fn refuse_target(method: &str) -> Result<()> {
    if method.starts_with("jobs.") || method.starts_with("hub:") {
        bail!("call may not target {method:?}");
    }
    Ok(())
}
fn validate_step(action: &Value) -> Result<()> {
    match string(action, "kind") {
        "shell" => {
            check_keys(&action["shell"], SHELL_FIELDS)?;
            optional_type(&action["shell"], "cwd", Value::is_string, "a string")?;
            if string(&action["shell"], "command").trim().is_empty() {
                bail!("shell action needs a command");
            }
        }
        "call" => {
            check_keys(&action["call"], CALL_FIELDS)?;
            let method = string(&action["call"], "method");
            if method.trim().is_empty() {
                bail!("call action needs a method");
            }
            refuse_target(method)?;
        }
        _ => bail!("unknown context step kind"),
    }
    Ok(())
}
fn optional_type(
    value: &Value,
    key: &str,
    predicate: fn(&Value) -> bool,
    kind: &str,
) -> Result<()> {
    if value
        .get(key)
        .is_some_and(|value| !value.is_null() && !predicate(value))
    {
        bail!("{key} must be {kind}");
    }
    Ok(())
}
fn check_keys(value: &Value, known: &[&str]) -> Result<()> {
    // Go encoding/json uses Unicode SimpleFold for field matching. These are
    // the non-ASCII members of ASCII fold sets; silently ignoring one could
    // erase proposedBy or a context veto that the former decoder honored.
    let folded = |key: &str| -> String {
        key.chars()
            .map(|c| match c {
                'ſ' => 's',
                'K' => 'k',
                _ => c.to_ascii_lowercase(),
            })
            .collect()
    };
    if let Some(map) = value.as_object() {
        let mut seen = BTreeSet::new();
        for key in map.keys() {
            let lower = folded(key);
            if !seen.insert(lower.clone()) {
                bail!("ambiguous case-variant job field {key:?}");
            }
            if known
                .iter()
                .any(|canonical| canonical.to_ascii_lowercase() == lower && *canonical != key)
            {
                bail!("non-canonical job field {key:?}");
            }
        }
    }
    Ok(())
}
/// Some MCP clients send nested objects JSON-encoded when a tool's schema
/// leaves their type open (`"trigger": "{\"kind\":\"interval\",…}"`). A
/// string field that decodes to an object is taken as that object; anything
/// else is left for validation to refuse.
fn decode_stringified(mut job: Value) -> Value {
    for key in ["trigger", "action"] {
        if let Some(decoded) = job[key]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(Value::is_object)
        {
            job[key] = decoded;
        }
    }
    job
}
fn check_job_keys(value: &Value) -> Result<()> {
    check_keys(value, JOB_FIELDS)?;
    check_keys(&value["trigger"], TRIGGER_FIELDS)
}
fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

pub fn next_run<T: TimeZone>(
    trigger: &Trigger,
    after: DateTime<Utc>,
    zone: &T,
) -> Option<DateTime<Utc>> {
    match trigger.kind.as_str() {
        "interval" if trigger.every_minutes >= 1 => {
            after.checked_add_signed(chrono::Duration::try_minutes(trigger.every_minutes)?)
        }
        "once" => DateTime::parse_from_rfc3339(&trigger.once)
            .ok()
            .map(|t| t.with_timezone(&Utc)),
        "daily" => {
            let time = NaiveTime::parse_from_str(&trigger.at, "%H:%M").ok()?;
            let base = after.with_timezone(zone).date_naive();
            for d in 0..8 {
                let date = base.checked_add_days(Days::new(d))?;
                let wall = date.and_hms_opt(time.hour(), time.minute(), 0)?;
                // Same two-lookup normalization as Go time.Date, including
                // wall times in a DST gap or repeated hour.
                let first = zone.offset_from_utc_datetime(&wall).fix().local_minus_utc();
                let candidate = wall.checked_sub_signed(chrono::Duration::seconds(first as i64))?;
                let offset = zone
                    .offset_from_utc_datetime(&candidate)
                    .fix()
                    .local_minus_utc();
                let utc = wall
                    .checked_sub_signed(chrono::Duration::seconds(offset as i64))?
                    .and_utc();
                if utc > after
                    && (trigger.days.is_empty()
                        || trigger.days.contains(
                            &(utc.with_timezone(zone).weekday().num_days_from_sunday() as i32),
                        ))
                {
                    return Some(utc);
                }
            }
            None
        }
        _ => None,
    }
}
pub fn fill_prompt(prompt: &str, outputs: &[String]) -> String {
    let mut filled = prompt.to_owned();
    let mut used = false;
    for (i, output) in outputs.iter().enumerate() {
        let marker = format!("{{{{output.{}}}}}", i + 1);
        if filled.contains(&marker) {
            filled = filled.replace(&marker, output);
            used = true;
        }
    }
    if let Some(last) = outputs.last()
        && filled.contains("{{output}}")
    {
        filled = filled.replace("{{output}}", last);
        used = true;
    }
    if !used {
        for (i, output) in outputs.iter().enumerate() {
            filled.push_str(&format!(
                "\n\n--- context step {} ---\n```\n{}\n```",
                i + 1,
                output
            ));
        }
    }
    filled
}
pub fn empty_output(output: &str) -> bool {
    matches!(output.trim(), "" | "{}" | "[]" | "null" | "\"\"")
}
fn head(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        text.into()
    } else {
        format!("{}…", String::from_utf8_lossy(&text.as_bytes()[..limit]))
    }
}
fn tail(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.len() <= limit {
        text.into()
    } else {
        format!(
            "…{}",
            String::from_utf8_lossy(&text.as_bytes()[text.len() - limit..])
        )
    }
}
fn elide(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        text.into()
    } else {
        let half = limit / 2;
        format!(
            "{}\n\n… {} characters elided …\n\n{}",
            String::from_utf8_lossy(&text.as_bytes()[..half]),
            text.len() - 2 * half,
            String::from_utf8_lossy(&text.as_bytes()[text.len() - half..])
        )
    }
}

/// `jobs-state.json`: what the scheduler must still know after the hub
/// stopped, so a fire that came due meanwhile runs once on the next start
/// and a run the stop cut short is recorded. Written before a run starts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Timing {
    /// The next fire of each interval and daily job (a `once` job's time is
    /// in its spec).
    due: BTreeMap<String, Due>,
    /// When each run still in progress started.
    running: BTreeMap<String, i64>,
    /// Those whose agent was launched: their sessions outlive the hub.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    following: BTreeMap<String, follow::Followed>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Due {
    at: i64,
    /// The trigger the time was worked out from: a job rescheduled in
    /// `jobs.json` while the hub was off starts over.
    trigger: Trigger,
}
impl Due {
    /// The time to resume `job` at: a fire that is overdue, or an interval's
    /// own remaining wait. A later daily fire is worked out afresh, so it
    /// follows the clock's zone.
    fn resume(&self, job: &Job, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if !job.enabled || job.is_proposal() || self.trigger != job.trigger {
            return None;
        }
        let at = DateTime::from_timestamp_millis(self.at)?;
        let waits = job.trigger.kind == "interval"
            && next_run(&job.trigger, now, &Local).is_some_and(|latest| at <= latest);
        (at <= now || waits).then_some(at)
    }
}
struct State {
    jobs: Vec<Job>,
    next: BTreeMap<String, DateTime<Utc>>,
    /// Runs in progress and when each started.
    running: BTreeMap<String, i64>,
    /// The runs in progress whose agent is at work ([`follow`]).
    following: BTreeMap<String, follow::Followed>,
    /// `jobs-state.json` as the previous hub left it, until the first good
    /// read of the spec uses it.
    left: Option<Timing>,
    /// `jobs-state.json` as last written.
    timing: Timing,
    history: BTreeMap<String, Vec<Run>>,
    /// The queue item each queued job last submitted, as (host, item id):
    /// `local` or the peer name. Not persisted; local items are also found by
    /// their `source.jobId` after a restart.
    queued: BTreeMap<String, (String, String)>,
    /// What the jobs that start on events have seen, and as last written.
    events: events::Events,
    events_saved: events::Events,
    /// The event each run about to start is for.
    starting: BTreeMap<String, events::Happening>,
    /// Why a job's event cannot be looked for now, by job.
    unread: BTreeMap<String, String>,
    /// When the providers were last asked for events (epoch ms).
    looked_at: i64,
    hash: Option<Vec<u8>>,
    /// Size and mtime of the spec as last read, so an unchanged file is not
    /// re-read and re-hashed on every tick.
    stamp: Option<(u64, std::time::SystemTime)>,
}
/// The hub acting as its own owner, for the assistant's checked writes.
fn hub_owner() -> Caller {
    Caller {
        call_id: 0,
        activity_seq: 0,
        federated: false,
        connection_id: 0,
        authenticated_host: true,
        trusted: true,
        scope: "operator".into(),
        plugin_id: String::new(),
        token_id: String::new(),
        relay_scope: None,
        shows_browsers: false,
        decider: None,
        hub_service: false,
    }
}
/// `jobs.remove`, `jobs.run` and `jobs.history { id? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct JobRef {
    #[serde(deserialize_with = "lenient")]
    pub id: Option<JobId>,
}
/// The id a `jobs.remove` / `jobs.run` names; refused when empty.
fn required<'a>(method: &str, params: &'a JobRef) -> Result<&'a str> {
    match params.id.as_ref().map_or("", JobId::as_str) {
        "" => bail!("{method} requires {{id}}"),
        id => Ok(id),
    }
}
pub struct Service {
    path: PathBuf,
    history_path: PathBuf,
    timing_path: PathBuf,
    events_path: PathBuf,
    hub: Handle,
    state: Mutex<State>,
    queue: mpsc::UnboundedSender<Job>,
    work_queue: Option<Arc<crate::services::scheduling::work_queue::WorkQueue>>,
    /// The hub's settings, which decide a spawn job's access with its own
    /// `permissionMode` (see [`access`]).
    config: std::sync::OnceLock<Arc<crate::services::shell::config::Config>>,
    /// Where paired devices' credentials are kept; unset, none may call.
    devices: std::sync::OnceLock<PathBuf>,
    /// Where events come from; unset, no job starts on one.
    providers: std::sync::OnceLock<events::Providers>,
}
impl Service {
    /// Let jobs start on events of these services.
    pub(crate) fn attach_providers(
        &self,
        pull_requests: Option<Arc<crate::services::workspace::pull_requests::Service>>,
        tickets: Option<Arc<crate::services::workspace::tickets::Service>>,
    ) {
        let _ = self.providers.set(events::Providers {
            pull_requests,
            tickets,
        });
    }
    /// Let `jobs.list` say what access each spawn job starts with.
    pub(crate) fn attach_config(&self, config: Arc<crate::services::shell::config::Config>) {
        let _ = self.config.set(config);
    }
    pub fn open(path: PathBuf, hub: Handle) -> (Arc<Self>, mpsc::UnboundedReceiver<Job>) {
        Self::open_with_queue(path, hub, None)
    }
    pub(crate) fn open_with_queue(
        path: PathBuf,
        hub: Handle,
        work_queue: Option<Arc<crate::services::scheduling::work_queue::WorkQueue>>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<Job>) {
        let history_path = path.with_file_name("jobs-history.json");
        let history = std::fs::read(&history_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| serde_json::from_value(v["runs"].clone()).ok())
            .unwrap_or_default();
        let timing_path = path.with_file_name("jobs-state.json");
        let timing: Timing = std::fs::read(&timing_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let events_path = path.with_file_name("jobs-events.json");
        let events: events::Events = std::fs::read(&events_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let (queue, receiver) = mpsc::unbounded_channel();
        let service = Arc::new(Self {
            path,
            history_path,
            timing_path,
            events_path,
            hub,
            state: Mutex::new(State {
                jobs: vec![],
                next: BTreeMap::new(),
                running: BTreeMap::new(),
                following: BTreeMap::new(),
                left: Some(timing.clone()),
                timing,
                history,
                queued: BTreeMap::new(),
                events_saved: events.clone(),
                events,
                starting: BTreeMap::new(),
                unread: BTreeMap::new(),
                looked_at: 0,
                hash: None,
                stamp: None,
            }),
            queue,
            work_queue,
            config: std::sync::OnceLock::new(),
            devices: std::sync::OnceLock::new(),
            providers: std::sync::OnceLock::new(),
        });
        service.reload(&mut service.state.lock().unwrap(), Utc::now());
        (service, receiver)
    }
    fn reload(&self, state: &mut State, now: DateTime<Utc>) {
        let stamp = std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| Some((m.len(), m.modified().ok()?)));
        // A just-written file may still change within its mtime granularity.
        let settled =
            stamp.is_some_and(|(_, at)| at.elapsed().is_ok_and(|age| age > Duration::from_secs(2)));
        if settled && state.stamp == stamp {
            return;
        }
        let raw = match std::fs::read(&self.path) {
            Ok(raw) => raw,
            Err(_) => return,
        };
        state.stamp = stamp;
        let hash = Sha256::digest(&raw).to_vec();
        if state.hash.as_ref() == Some(&hash) {
            return;
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct File {
            #[serde(deserialize_with = "null_default")]
            jobs: Vec<Option<Job>>,
        }
        let parsed = serde_json::from_slice::<Value>(&raw);
        if let Ok(value) = &parsed
            && let Err(error) = check_keys(value, &["jobs"])
        {
            eprintln!("jobs: ambiguous spec; retaining last good schedule: {error}");
            return;
        }
        if let Ok(value) = &parsed
            && let Some(rows) = value["jobs"].as_array()
        {
            for row in rows {
                if let Err(error) = check_job_keys(row) {
                    eprintln!("jobs: ambiguous spec; retaining last good schedule: {error}");
                    return;
                }
            }
        }
        let file = match serde_json::from_slice::<Option<File>>(&raw) {
            Ok(file) => file.unwrap_or_default(),
            Err(error) => {
                eprintln!("jobs: unreadable spec; retaining last good schedule: {error}");
                return;
            }
        };
        let mut jobs = Vec::new();
        let mut ids = BTreeSet::new();
        let mut filled = false;
        for job in file.jobs {
            let mut job = job.unwrap_or_default();
            if let Err(error) = validate(&job) {
                eprintln!("jobs: invalid row {:?} skipped: {error}", job.name);
                continue;
            }
            if upgrade_methods(&mut job) {
                filled = true;
            }
            for problem in method_problems(&job.action) {
                eprintln!("jobs: job {:?}: {problem}", job.name);
            }
            if job.id.is_empty() || ids.contains(&job.id) {
                job.id = uuid::Uuid::new_v4().simple().to_string()[..24].into();
                filled = true;
            }
            ids.insert(job.id.clone());
            if job.created_at == 0 {
                job.created_at = now.timestamp_millis();
                filled = true;
            }
            if job.updated_at == 0 {
                job.updated_at = now.timestamp_millis();
                filled = true;
            }
            let unchanged = state.jobs.iter().any(|old| {
                old.id == job.id
                    && old.enabled == job.enabled
                    && old.proposed_by == job.proposed_by
                    && old.trigger == job.trigger
            });
            if !unchanged {
                reschedule(state, &job, now);
            }
            jobs.push(job);
        }
        state.jobs = jobs;
        state.next.retain(|id, _| ids.contains(id));
        state.hash = Some(hash);
        if let Some(left) = state.left.take() {
            self.resume(state, left, now);
        }
        if filled {
            self.persist(state);
        } else {
            self.save_timing(state);
            self.changed();
        }
    }
    /// Take up where the previous hub stopped: an overdue fire runs on the
    /// next tick, once, as after the machine slept; a run whose agent it
    /// launched is followed on, and any other it left behind is recorded as
    /// failed.
    fn resume(&self, state: &mut State, left: Timing, now: DateTime<Utc>) {
        for job in &state.jobs {
            if let Some(at) = left.due.get(&job.id).and_then(|due| due.resume(job, now)) {
                state.next.insert(job.id.clone(), at);
            }
        }
        for (job_id, run) in left.following {
            if state.jobs.iter().any(|job| job.id == job_id) {
                state.running.insert(job_id.clone(), run.started_at);
                state.following.insert(job_id, run);
            }
        }
        for (job_id, started_at) in left.running {
            if state.following.contains_key(&job_id) {
                continue;
            }
            if let Some(job) = state.jobs.iter().find(|job| job.id == job_id) {
                // Its agent may have been launched all the same.
                if string(&job.action, "kind") == "spawn" && !job.is_queued() {
                    let run = follow::Followed {
                        started_at,
                        ..Default::default()
                    };
                    state.running.insert(job_id.clone(), started_at);
                    state.following.insert(job_id, run);
                    continue;
                }
                self.record(
                    state,
                    Run {
                        job_id,
                        started_at,
                        finished_at: 0,
                        status: "error".into(),
                        detail: follow::INTERRUPTED.into(),
                        session_id: String::new(),
                    },
                );
            }
        }
    }
    /// Keep the due times and the runs in progress for the next start.
    fn save_timing(&self, state: &mut State) {
        // Nothing read yet: what the previous hub left is still the truth.
        if state.hash.is_none() {
            return;
        }
        let due = state
            .jobs
            .iter()
            .filter(|job| job.trigger.kind != "once")
            .filter_map(|job| {
                let at = state.next.get(&job.id)?.timestamp_millis();
                let trigger = job.trigger.clone();
                Some((job.id.clone(), Due { at, trigger }))
            })
            .collect();
        let timing = Timing {
            due,
            running: state.running.clone(),
            following: state.following.clone(),
        };
        if timing == state.timing {
            return;
        }
        match crate::services::platform::atomic_json(&self.timing_path, &json!(timing), true) {
            Ok(()) => state.timing = timing,
            Err(error) => eprintln!("jobs: failed to persist due times: {error}"),
        }
    }
    /// Tell clients to read the jobs again: a run started or ended, or the
    /// spec changed. It says nothing else.
    fn changed(&self) {
        let _ = self.hub.publish(Event::new(
            workspacer_kernel::events::JOBS_CHANGED,
            "jobs",
            json!({}),
        ));
    }
    fn persist(&self, state: &mut State) {
        let value = json!({"jobs":state.jobs});
        if let Err(error) = crate::services::platform::atomic_json(&self.path, &value, true) {
            eprintln!("jobs: failed to persist spec: {error}");
        } else if let Ok(raw) = std::fs::read(&self.path) {
            state.hash = Some(Sha256::digest(raw).to_vec());
        }
        self.save_timing(state);
        self.changed();
    }
    fn record(&self, state: &mut State, run: Run) {
        let rows = state.history.entry(run.job_id.clone()).or_default();
        rows.insert(0, run);
        rows.truncate(30);
        if let Err(error) = crate::services::platform::atomic_json(
            &self.history_path,
            &json!({"runs":state.history}),
            true,
        ) {
            eprintln!("jobs: failed to persist history: {error}");
        }
        self.changed();
    }
    /// Read the scheduler's owned timing state without triggering file writes or
    /// a bus authorization round trip. An unreadable first load is unknown.
    pub fn schedule(&self) -> Result<Vec<crate::services::topology::quiescence::JobInfo>> {
        let state = self.state.lock().unwrap();
        if state.hash.is_none() {
            match std::fs::metadata(&self.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
                Ok(_) => bail!("job specification has not produced a valid scheduler snapshot"),
            }
        }
        let mut rows: Vec<_> = state
            .jobs
            .iter()
            .map(|job| crate::services::topology::quiescence::JobInfo {
                id: job.id.clone(),
                name: job.name.clone(),
                action_kind: string(&job.action, "kind").into(),
                next_run_ms: state.next.get(&job.id).map(|at| at.timestamp_millis()),
                // An agent at work is its session's to report.
                running: state.running.contains_key(&job.id)
                    && !state.following.contains_key(&job.id),
            })
            .collect();
        for id in state.running.keys() {
            if !rows.iter().any(|row| &row.id == id) {
                rows.push(crate::services::topology::quiescence::JobInfo {
                    id: id.clone(),
                    name: id.clone(),
                    action_kind: "unknown".into(),
                    next_run_ms: None,
                    running: !state.following.contains_key(id),
                });
            }
        }
        Ok(rows)
    }
    /// The sessions here whose work a job follows, and those an enabled job
    /// names.
    pub(crate) fn sessions(&self) -> Result<BTreeSet<String>> {
        self.schedule()?;
        let state = self.state.lock().unwrap();
        let followed = state.following.values().filter(|run| run.peer.is_empty());
        let mut ids: BTreeSet<String> = followed.map(|run| run.session.clone()).collect();
        for job in state.jobs.iter().filter(|job| job.enabled) {
            named_sessions(&job.action, &mut ids);
        }
        Ok(ids)
    }
    /// In-process dispatch by bus method name (tests and tools). The bus
    /// registers each typed handler directly (see [`install`]).
    pub fn call(&self, caller: &Caller, method: &str, params: Value) -> Result<Value> {
        match method {
            methods::JOBS_LIST => self.list(caller),
            methods::JOBS_UPSERT => self.upsert(caller, params),
            methods::JOBS_PROPOSE => self.propose(caller, params),
            methods::JOBS_REMOVE => self.remove(caller, parse(params)?),
            methods::JOBS_RUN => self.run_now(caller, parse(params)?),
            methods::JOBS_HISTORY => self.history(caller, parse(params)?),
            _ => {
                self.owner(caller, method)?;
                bail!("unknown job method")
            }
        }
    }
    /// The credential store paired devices are looked up in ([`Self::watcher`]).
    pub(crate) fn set_devices(&self, scoped_tokens: PathBuf) {
        let _ = self.devices.set(scoped_tokens);
    }
    /// Whether the call is from the user's own device, paired with Full
    /// control: it may list jobs, read their runs, pause and run them, and
    /// nothing else. A session's token has operator scope too, so the scope
    /// says nothing here: the device's own record does, read now, so one
    /// unpaired a moment ago is refused.
    fn device(&self, caller: &Caller) -> bool {
        caller.scope == "operator"
            && !caller.federated
            && !caller.hub_service
            && caller.plugin_id.is_empty()
            && caller.relay_scope.is_none()
            && !caller.token_id.is_empty()
            && self
                .devices
                .get()
                .and_then(|path| crate::auth::load(path).ok())
                .is_some_and(|records| {
                    let now = Utc::now();
                    records.iter().any(|record| {
                        record.id() == caller.token_id
                            && !record.expired(now)
                            && record.is_full_control_device()
                    })
                })
    }
    /// The check of what a Full control device may do as well as the owner.
    fn watcher(&self, caller: &Caller, method: &str) -> Result<()> {
        match self.owner(caller, method) {
            Err(_) if self.device(caller) => Ok(()),
            checked => checked,
        }
    }
    /// The owner check the other `jobs.*` methods make first, then the state
    /// (reloaded from disk unless only history is read).
    fn owner(&self, caller: &Caller, method: &str) -> Result<()> {
        if !caller.authenticated_host || !caller.trusted || caller.scope != "operator" {
            bail!("{method} requires the server owner");
        }
        Ok(())
    }
    fn state(&self, method: &str, now: DateTime<Utc>) -> std::sync::MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap();
        if method != methods::JOBS_HISTORY {
            self.reload(&mut state, now);
        }
        state
    }
    /// `jobs.list`: every job with its next run, running flag and last run,
    /// and the access a session it starts gets ([`access`]).
    pub fn list(&self, caller: &Caller) -> Result<Value> {
        self.watcher(caller, methods::JOBS_LIST)?;
        let now = Utc::now();
        let config = self.config.get().map(|config| config.get());
        let state = self.state(methods::JOBS_LIST, now);
        let jobs: Vec<_> = state
            .jobs
            .iter()
            .map(|j| {
                let mut v = json!(j);
                if let Some(at) = state.next.get(&j.id) {
                    v["nextRunAt"] = json!(at.timestamp_millis());
                }
                if state.running.contains_key(&j.id) {
                    v["running"] = json!(true);
                }
                if let Some(run) = state.following.get(&j.id) {
                    v["run"] = run.run(&j.id);
                }
                if let Some(run) = state.history.get(&j.id).and_then(|r| r.first()) {
                    v["lastRun"] = json!(run);
                }
                let mut problems = method_problems(&j.action);
                if j.enabled && j.on_event() {
                    problems.extend(state.unread.get(&j.id).cloned());
                }
                if !problems.is_empty() {
                    v["problems"] = json!(problems);
                }
                if let Some(access) = config.as_ref().and_then(|config| access(j, config)) {
                    v["access"] = access;
                }
                v
            })
            .collect();
        Ok(json!({"jobs":jobs}))
    }
    /// `jobs.upsert`: the owner's edit, or approval of a proposal. The
    /// parameters are the `Job` itself. A Full control device only pauses or
    /// resumes a job with it.
    pub fn upsert(&self, caller: &Caller, params: Value) -> Result<Value> {
        if self.owner(caller, methods::JOBS_UPSERT).is_err() && self.device(caller) {
            return self.switch(params);
        }
        self.store(caller, methods::JOBS_UPSERT, params)
    }
    /// Turn an approved job on or off, and change nothing else of it: what
    /// `params` says of the rest must be what is stored.
    fn switch(&self, params: Value) -> Result<Value> {
        let params = decode_stringified(params);
        let now = Utc::now();
        let mut state = self.state(methods::JOBS_UPSERT, now);
        let id = params["id"].as_str().unwrap_or_default();
        let Some(job) = state.jobs.iter().find(|j| !id.is_empty() && j.id == id) else {
            bail!("no job {id:?}");
        };
        if job.is_proposal() {
            bail!("a proposed job is approved on your computer");
        }
        let Some(enabled) = params["enabled"].as_bool() else {
            bail!("enabled must be true or false");
        };
        let mut stored = json!(job);
        let same = params.as_object().is_some_and(|given| {
            given.iter().all(|(key, value)| {
                matches!(key.as_str(), "enabled" | "createdAt" | "updatedAt")
                    || value.is_null()
                    || stored[key] == *value
            })
        });
        if !same {
            bail!("a paired device can pause, resume and run a job; change it on your computer");
        }
        stored["enabled"] = json!(enabled);
        self.store_locked(&mut state, methods::JOBS_UPSERT, stored, "", now)
    }
    /// `jobs.propose`: an agent's suggestion, stored disabled until the owner
    /// approves it. The parameters are the `Job` itself.
    pub fn propose(&self, caller: &Caller, params: Value) -> Result<Value> {
        self.store(caller, methods::JOBS_PROPOSE, params)
    }
    fn store(&self, caller: &Caller, method: &str, params: Value) -> Result<Value> {
        self.owner(caller, method)?;
        let now = Utc::now();
        let mut state = self.state(method, now);
        self.store_locked(&mut state, method, params, "", now)
    }
    /// [`Self::store`] under the lock the caller holds. `created_by` is
    /// what a proposal is marked as (only [`Self::assistant_write`] passes
    /// [`BY_ASSISTANT`]); `createdBy` in `params` is never trusted: an edit
    /// keeps the stored row's, a new job has none.
    fn store_locked(
        &self,
        state: &mut State,
        method: &str,
        params: Value,
        created_by: &str,
        now: DateTime<Utc>,
    ) -> Result<Value> {
        let params = decode_stringified(params);
        check_job_keys(&params)?;
        let mut job: Job = serde_json::from_value(params)?;
        upgrade_methods(&mut job);
        let proposal = method == methods::JOBS_PROPOSE;
        // Turning off a job whose call no longer exists is always allowed:
        // it is the only way to stop it short of removing it.
        let turned_off = !proposal
            && !job.enabled
            && state
                .jobs
                .iter()
                .any(|j| j.id == job.id && !j.is_proposal() && j.action == job.action);
        if !turned_off {
            check_methods(&job.action)?;
        }
        job.replaces = job.replaces.trim().to_owned();
        job.created_by = if proposal {
            created_by.to_owned()
        } else {
            state
                .jobs
                .iter()
                .find(|j| !job.id.is_empty() && j.id == job.id)
                .map(|j| j.created_by.clone())
                .unwrap_or_default()
        };
        if proposal {
            job.enabled = false;
            job.id.clear();
            if job.proposed_by.trim().is_empty() {
                job.proposed_by = "an agent".into();
            }
            if state.jobs.iter().filter(|j| j.is_proposal()).count() >= 20 {
                bail!(
                    "20 job proposals are already waiting for review — approve or remove some first"
                );
            }
            if !job.replaces.is_empty() {
                let target = &state.jobs[live_target(&state.jobs, &job.replaces)?];
                same_author(target, &job)?;
            }
        }
        validate(&job)?;
        job.updated_at = now.timestamp_millis();
        // Approving a proposed change: the owner clears the stamp on a
        // row that names the job it replaces. Only the spec moves; the
        // target keeps its id, history, createdAt and on/off state, so
        // approving an edit never resumes a job the user paused.
        if !proposal && !job.is_proposal() && !job.replaces.is_empty() {
            let from = state
                .jobs
                .iter()
                .position(|j| j.id == job.id && j.is_proposal())
                .ok_or_else(|| anyhow!("no proposal {:?}", job.id))?;
            let target = live_target(&state.jobs, &job.replaces)?;
            same_author(&state.jobs[target], &job)?;
            let mut updated = state.jobs[target].clone();
            updated.name = job.name;
            updated.trigger = job.trigger;
            updated.action = job.action;
            updated.host = job.host;
            updated.priority = job.priority;
            updated.updated_at = job.updated_at;
            // The merged row is what runs (and what the next load checks):
            // validate it as itself, the target's `createdBy` included.
            validate(&updated)?;
            state.jobs[target] = updated.clone();
            state.jobs.remove(from);
            state.next.remove(&job.id);
            reschedule(state, &updated, now);
            self.persist(state);
            return Ok(json!(updated));
        }
        if !job.is_proposal() {
            job.replaces.clear();
        }
        if job.id.is_empty() {
            job.id = uuid::Uuid::new_v4().simple().to_string()[..24].into();
            job.created_at = job.updated_at;
            state.jobs.push(job.clone());
        } else {
            let index = state
                .jobs
                .iter()
                .position(|j| j.id == job.id)
                .ok_or_else(|| anyhow!("no job {:?}", job.id))?;
            job.created_at = state.jobs[index].created_at;
            state.jobs[index] = job.clone();
        }
        reschedule(state, &job, now);
        self.persist(state);
        if proposal {
            let (title, body) = if job.replaces.is_empty() {
                (
                    format!("Job proposed: {}", job.name),
                    format!(
                        "{} suggested a job. It won't run until you approve it — click to read the trigger and the action.",
                        job.proposed_by
                    ),
                )
            } else {
                (
                    format!("Job change proposed: {}", job.name),
                    format!(
                        "{} suggested a change to a job. Nothing changes until you approve it — click to compare it with the current one.",
                        job.proposed_by
                    ),
                )
            };
            let _=self.hub.publish(Event::new("notifications.posted","jobs",json!({"title":title,"body":body,"level":"info","key":format!("job-proposal-{}",job.id),"paneType":"settings","paneSection":"jobs"})));
        }
        Ok(json!(job))
    }
    /// `jobs.history { id? }`: one job's runs, or every job's newest first.
    pub fn history(&self, caller: &Caller, params: JobRef) -> Result<Value> {
        self.watcher(caller, methods::JOBS_HISTORY)?;
        let state = self.state(methods::JOBS_HISTORY, Utc::now());
        let id = params.id.as_ref().map_or("", JobId::as_str);
        if id.is_empty() {
            let mut runs: Vec<_> = state.history.values().flatten().cloned().collect();
            runs.sort_by_key(|run| std::cmp::Reverse(run.started_at));
            return Ok(json!({"runs":runs}));
        }
        Ok(json!({"runs":state.history.get(id).cloned().unwrap_or_default()}))
    }
    /// `jobs.remove { id }`, with any pending change proposed for it.
    pub fn remove(&self, caller: &Caller, params: JobRef) -> Result<Value> {
        self.owner(caller, methods::JOBS_REMOVE)?;
        let mut state = self.state(methods::JOBS_REMOVE, Utc::now());
        let id = required(methods::JOBS_REMOVE, &params)?;
        // Pending changes to a removed job have nothing left to change.
        state
            .jobs
            .retain(|j| j.id != id && !(j.is_proposal() && j.replaces == id));
        state.next.remove(id);
        state.history.remove(id);
        if state.following.remove(id).is_some() {
            state.running.remove(id);
        }
        self.persist(&mut state);
        let _ = crate::services::platform::atomic_json(
            &self.history_path,
            &json!({"runs":state.history}),
            true,
        );
        Ok(json!({"ok":true}))
    }
    /// `jobs.run { id }`: start a run now.
    pub fn run_now(&self, caller: &Caller, params: JobRef) -> Result<Value> {
        self.watcher(caller, methods::JOBS_RUN)?;
        let mut state = self.state(methods::JOBS_RUN, Utc::now());
        let id = required(methods::JOBS_RUN, &params)?;
        let job = state
            .jobs
            .iter()
            .find(|j| j.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("no job {id:?}"))?;
        if job.is_proposal() {
            bail!(
                "job {:?} is an unapproved proposal — the user approves it in Jobs first",
                job.name
            );
        }
        if let Some(run) = state.following.get(id) {
            return Ok(json!({"started":false,"reason":run.busy()}));
        }
        if state.running.contains_key(id) {
            return Ok(json!({"started":false,"reason":"already running"}));
        }
        if self.queue.send(job).is_err() {
            bail!("job executor is stopped; run was not started");
        }
        // Under the lock its end needs too, so the start is always first.
        state
            .running
            .insert(id.into(), Utc::now().timestamp_millis());
        self.save_timing(&mut state);
        self.changed();
        Ok(json!({"started":true}))
    }
    /// The user's assistant (the Lookout) writes a job; the hub has
    /// already checked the caller is the current Lookout. `params` is the
    /// job spec (as `jobs.propose` takes it), `name` the assistant's display
    /// name. The job is marked [`BY_ASSISTANT`] and must pass
    /// [`validate_assistant`].
    ///
    /// - On demand (`manual`): saved armed at once, no approval, since it
    ///   only runs when asked, as a launch the assistant could start itself.
    ///   With `replaces`, it rewrites that on-demand job of the assistant's
    ///   in place.
    /// - On a schedule: always a proposal, saved off until the user approves
    ///   it (`jobs.upsert`, which the assistant cannot call). With
    ///   `replaces`, a proposed change to one of the assistant's jobs.
    ///
    /// At most [`MAX_ASSISTANT_JOBS`] assistant jobs, proposals included.
    pub(crate) fn assistant_write(&self, params: Value, name: &str) -> Result<Value> {
        let now = Utc::now();
        let mut state = self.state(methods::JOBS_PROPOSE, now);
        let mut params = decode_stringified(params);
        check_job_keys(&params)?;
        if let Some(map) = params.as_object_mut() {
            for key in ["id", "enabled", "proposedBy", "createdAt", "updatedAt"] {
                map.remove(key);
            }
        }
        let mut job: Job = serde_json::from_value(params)?;
        upgrade_methods(&mut job);
        check_methods(&job.action)?;
        job.created_by = BY_ASSISTANT.into();
        job.replaces = job.replaces.trim().to_owned();
        validate(&job)?;
        let target = if job.replaces.is_empty() {
            None
        } else {
            let index = live_target(&state.jobs, &job.replaces)?;
            same_author(&state.jobs[index], &job)?;
            Some(index)
        };
        job.updated_at = now.timestamp_millis();
        let scheduled =
            job.is_scheduled() || target.is_some_and(|index| state.jobs[index].is_scheduled());
        // Every row the assistant adds counts, proposals and proposed
        // changes included. A new change to a job replaces the assistant's
        // change still waiting for it, so asking twice never takes two.
        let adds_row = scheduled || target.is_none();
        let superseded = match target {
            Some(index) if scheduled => {
                let id = state.jobs[index].id.clone();
                state
                    .jobs
                    .iter()
                    .position(|j| j.is_proposal() && j.by_assistant() && j.replaces == id)
            }
            _ => None,
        };
        let others = state
            .jobs
            .iter()
            .enumerate()
            .filter(|(index, j)| j.by_assistant() && Some(*index) != superseded)
            .count();
        if adds_row && others >= MAX_ASSISTANT_JOBS {
            bail!(
                "the assistant already has {MAX_ASSISTANT_JOBS} jobs, proposals included; remove one (or change one with replaces) first"
            );
        }
        if !scheduled {
            // An on-demand job: armed now, or the assistant's own on-demand
            // job rewritten in place.
            job.enabled = true;
            let saved = if let Some(index) = target {
                let mut updated = state.jobs[index].clone();
                updated.name = job.name;
                updated.trigger = job.trigger;
                updated.action = job.action;
                updated.updated_at = job.updated_at;
                state.jobs[index] = updated.clone();
                updated
            } else {
                job.replaces.clear();
                job.id = uuid::Uuid::new_v4().simple().to_string()[..24].into();
                job.created_at = job.updated_at;
                state.jobs.push(job.clone());
                job
            };
            reschedule(&mut state, &saved, now);
            self.persist(&mut state);
            return Ok(json!({"job": saved, "approval": false}));
        }
        // A schedule: a proposal, stored under the same lock as the count
        // above, so two writes at once cannot both pass the cap.
        let mut proposal = serde_json::to_value(&job)?;
        proposal["proposedBy"] = json!(name);
        let replaced = superseded.map(|index| state.jobs.remove(index));
        match self.store_locked(
            &mut state,
            methods::JOBS_PROPOSE,
            proposal,
            BY_ASSISTANT,
            now,
        ) {
            Ok(saved) => {
                if let Some(old) = replaced {
                    state.next.remove(&old.id);
                }
                Ok(json!({"job": saved, "approval": true}))
            }
            Err(error) => {
                if let Some(old) = replaced {
                    state.jobs.push(old);
                }
                Err(error)
            }
        }
    }
    /// The assistant removes one of its own jobs (and any change proposed
    /// for it); every other job is the user's to remove.
    pub(crate) fn assistant_remove(&self, id: &str) -> Result<Value> {
        let mut state = self.state(methods::JOBS_REMOVE, Utc::now());
        let job = state
            .jobs
            .iter()
            .find(|j| j.id == id)
            .ok_or_else(|| anyhow!("no job {id:?}"))?;
        if !job.by_assistant() {
            bail!(
                "{:?} is not a job the assistant wrote; the user removes it in Jobs",
                job.name
            );
        }
        state
            .jobs
            .retain(|j| j.id != id && !(j.is_proposal() && j.replaces == id));
        state.next.remove(id);
        state.history.remove(id);
        if state.following.remove(id).is_some() {
            state.running.remove(id);
        }
        self.persist(&mut state);
        let _ = crate::services::platform::atomic_json(
            &self.history_path,
            &json!({"runs":state.history}),
            true,
        );
        Ok(json!({"ok":true}))
    }
    /// Run an approved job now, from inside the hub (the assistant's
    /// `run` after writing an on-demand job).
    pub(crate) fn run_as_hub(&self, id: &str) -> Result<Value> {
        self.run_now(
            &hub_owner(),
            JobRef {
                id: Some(JobId::from(id.to_owned())),
            },
        )
    }
    fn due(&self, now: DateTime<Utc>) -> Vec<Job> {
        let mut state = self.state.lock().unwrap();
        self.reload(&mut state, now);
        let mut due = Vec::new();
        let jobs = state.jobs.clone();
        for mut job in jobs {
            if !job.enabled
                || job.is_proposal()
                || !state.next.get(&job.id).is_some_and(|at| *at <= now)
            {
                continue;
            }
            if job.trigger.kind == "once" {
                job.enabled = false;
                if let Some(stored) = state.jobs.iter_mut().find(|j| j.id == job.id) {
                    stored.enabled = false;
                }
                state.next.remove(&job.id);
                self.persist(&mut state);
            } else {
                reschedule(&mut state, &job, now);
            }
            if state.running.contains_key(&job.id) {
                let last = state.following.get(&job.id);
                let detail = last.map_or("previous run still in progress", |run| run.busy());
                let session_id = last.map(|run| run.session_key()).unwrap_or_default();
                self.record(
                    &mut state,
                    Run {
                        job_id: job.id,
                        started_at: now.timestamp_millis(),
                        finished_at: now.timestamp_millis(),
                        status: "skipped".into(),
                        detail: detail.into(),
                        session_id,
                    },
                );
                continue;
            }
            state.running.insert(job.id.clone(), now.timestamp_millis());
            due.push(job);
        }
        due.extend(self.due_events(&mut state, now));
        if !due.is_empty() {
            self.changed();
        }
        self.save_timing(&mut state);
        due
    }
    async fn execute(self: Arc<Self>, job: Job, client: Client) {
        let runner = Live {
            client,
            queue: self.work_queue.clone(),
        };
        self.execute_with_runner(job, &runner).await
    }
    async fn execute_with_runner(self: Arc<Self>, job: Job, client: &impl Runner) {
        let started = Utc::now().timestamp_millis();
        // The agent the run goes on with once it is launched.
        let mut follow = None;
        let event = self.state.lock().unwrap().starting.remove(&job.id);
        let work = async {
            if !job.is_queued() {
                let detail = perform_for(&job, event.as_ref(), client).await?;
                // A session without a task has nothing to finish.
                if let Some(id) = detail.strip_prefix("spawned ")
                    && string(&job.action, "kind") == "spawn"
                    && !string(&job.action["spawn"], "prompt").trim().is_empty()
                {
                    follow = Some(follow::Followed {
                        session: id.into(),
                        ..Default::default()
                    });
                }
                return anyhow::Ok(detail);
            }
            let last = self.state.lock().unwrap().queued.get(&job.id).cloned();
            let (host, id) = perform_queued(&job, client, last).await?;
            let detail = format!("queued {id} on {host}");
            self.state
                .lock()
                .unwrap()
                .queued
                .insert(job.id.clone(), (host.clone(), id.clone()));
            follow = Some(follow::Followed {
                peer: if host == "local" { String::new() } else { host },
                item: id,
                ..Default::default()
            });
            Ok(detail)
        };
        let result = tokio::time::timeout(Duration::from_secs(15 * 60), work).await;
        if let (Ok(Ok(_)), Some(mut run)) = (&result, follow) {
            run.started_at = started;
            let _ = tokio::task::spawn_blocking(move || {
                let mut state = self.state.lock().unwrap();
                state.running.insert(job.id.clone(), started);
                state.following.insert(job.id, run);
                self.save_timing(&mut state);
                self.changed();
            })
            .await;
            return;
        }
        let (status, detail) = match result {
            Ok(Ok(detail)) => ("ok", head(&detail, 2000)),
            Ok(Err(error)) if error.downcast_ref::<Skip>().is_some() => {
                ("skipped", head(&error.to_string(), 2000))
            }
            Ok(Err(error)) => ("error", head(&error.to_string(), 2000)),
            Err(_) => ("error", "job timed out after 15 minutes".into()),
        };
        if status == "error" {
            self.notify_failed(&job, &detail).await;
        }
        let run = Run {
            job_id: job.id,
            started_at: started,
            finished_at: Utc::now().timestamp_millis(),
            status: status.into(),
            detail,
            session_id: String::new(),
        };
        // Recording rewrites the history file; keep it off the async workers.
        let _ = tokio::task::spawn_blocking(move || {
            let mut state = self.state.lock().unwrap();
            state.running.remove(&run.job_id);
            self.record(&mut state, run);
            self.save_timing(&mut state);
        })
        .await;
    }
    async fn notify_failed(&self, job: &Job, detail: &str) {
        let notice = json!({"title":format!("Job failed: {}",job.name),"body":detail,
            "level":"error","key":format!("job-{}",job.id),
            "paneType":"settings","paneSection":"jobs"});
        let _ = self
            .hub
            .publish_wait(Event::new("notifications.posted", "jobs", notice))
            .await;
    }
    async fn run(self: Arc<Self>, receiver: mpsc::UnboundedReceiver<Job>) -> Result<()> {
        self.run_with_clock(receiver, Duration::from_secs(30), Utc::now)
            .await
    }
    async fn run_with_clock(
        self: Arc<Self>,
        mut receiver: mpsc::UnboundedReceiver<Job>,
        tick_every: Duration,
        now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Result<()> {
        self.hub.ready().await?;
        let client = Client::connect_service(&self.hub).await?;
        let mut runs = tokio::task::JoinSet::new();
        {
            let runner = Live {
                client: client.clone(),
                queue: self.work_queue.clone(),
            };
            let service = self.clone();
            let every = follow::FOLLOW_EVERY.min(tick_every);
            runs.spawn(async move {
                loop {
                    tokio::time::sleep(every).await;
                    service.follow(&runner, Utc::now().timestamp_millis()).await;
                }
            });
        }
        if let Some(providers) = self.providers.get().cloned() {
            let service = self.clone();
            let client = client.clone();
            runs.spawn(async move {
                loop {
                    let now = Utc::now().timestamp_millis();
                    service.look(&client, &providers, now).await;
                    tokio::time::sleep(events::TICK).await;
                }
            });
        }
        let mut tick = tokio::time::interval(tick_every);
        tick.tick().await;
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let jobs = tokio::select! {
                _ = tick.tick() => {
                    // Reloading the spec and recording skipped runs touch files.
                    let (service, at) = (self.clone(), now());
                    tokio::task::spawn_blocking(move || service.due(at)).await?
                }
                Some(job) = receiver.recv() => vec![job],
                Some(_) = runs.join_next() => continue,
            };
            for job in jobs {
                let service = self.clone();
                let client = client.clone();
                runs.spawn(async move {
                    service.execute(job, client).await;
                });
            }
        }
    }
}
fn reschedule(state: &mut State, job: &Job, now: DateTime<Utc>) {
    state.next.remove(&job.id);
    if job.enabled
        && !job.is_proposal()
        && let Some(at) = next_run(&job.trigger, now, &Local)
    {
        state.next.insert(job.id.clone(), at);
    }
}
#[derive(Debug)]
struct Skip(String);
impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for Skip {}
trait Runner: Send + Sync {
    fn invoke<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value>>;
    fn shell<'a>(&'a self, action: &'a Value) -> BoxFuture<'a, Result<(String, bool)>>;
    /// Call `method` on a linked machine, or here when `peer` is empty.
    fn invoke_on<'a>(
        &'a self,
        peer: &'a str,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        if peer.is_empty() {
            return self.invoke(method, params);
        }
        Box::pin(async move { bail!("{peer} cannot be reached from here") })
    }
    /// Submit a work-queue item with the owner's authority, routed by its
    /// `host`. Returns where it landed (`local` or the peer) and its id.
    fn submit(&self, _params: Value) -> BoxFuture<'_, Result<(String, String)>> {
        Box::pin(async { bail!("this hub has no work queue; a job with host cannot run") })
    }
    /// An item of this job still queued or running: (id, state, host).
    fn queue_active<'a>(
        &'a self,
        _job_id: &'a str,
        _last: Option<(&'a str, &'a str)>,
    ) -> BoxFuture<'a, Result<Option<(String, String, String)>>> {
        Box::pin(async { Ok(None) })
    }
}
/// The production runner: the hub's own bus client plus the work queue.
struct Live {
    client: Client,
    queue: Option<Arc<crate::services::scheduling::work_queue::WorkQueue>>,
}
impl Runner for Live {
    fn invoke<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value>> {
        self.client.invoke(method, params)
    }
    fn invoke_on<'a>(
        &'a self,
        peer: &'a str,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        match &self.queue {
            Some(queue) if !peer.is_empty() => Box::pin(queue.ask_peer(peer, method, params)),
            _ => self.client.invoke(method, params),
        }
    }
    fn shell<'a>(&'a self, action: &'a Value) -> BoxFuture<'a, Result<(String, bool)>> {
        Box::pin(shell(action))
    }
    fn submit(&self, params: Value) -> BoxFuture<'_, Result<(String, String)>> {
        Box::pin(async move {
            match &self.queue {
                Some(queue) => queue.submit_routed_as_owner(params).await,
                None => bail!("this hub has no work queue; a job with host cannot run"),
            }
        })
    }
    fn queue_active<'a>(
        &'a self,
        job_id: &'a str,
        last: Option<(&'a str, &'a str)>,
    ) -> BoxFuture<'a, Result<Option<(String, String, String)>>> {
        Box::pin(async move {
            match &self.queue {
                Some(queue) => queue.job_item_active(job_id, last).await,
                None => Ok(None),
            }
        })
    }
}
impl Runner for Client {
    fn invoke<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value>> {
        Box::pin(self.call_with_timeout(method, params, Duration::from_secs(900)))
    }
    fn shell<'a>(&'a self, action: &'a Value) -> BoxFuture<'a, Result<(String, bool)>> {
        Box::pin(shell(action))
    }
}
#[cfg(test)]
async fn perform(job: &Job, client: &impl Runner) -> Result<String> {
    perform_for(job, None, client).await
}
/// Run the job inline, for `event` when one started it.
async fn perform_for(
    job: &Job,
    event: Option<&events::Happening>,
    client: &impl Runner,
) -> Result<String> {
    let action = &job.action;
    match string(action, "kind") {
        "shell" => {
            let (output, ok) = client.shell(&action["shell"]).await?;
            if !ok {
                bail!("shell exited nonzero — output: {}", tail(&output, 1000));
            }
            Ok(tail(&output, 2000))
        }
        "call" => Ok(client
            .invoke(
                runnable(string(&action["call"], "method"))?,
                action["call"].get("params").cloned().unwrap_or(json!({})),
            )
            .await?
            .to_string()),
        "spawn" => {
            let spawn = &action["spawn"];
            let outputs = context_outputs(spawn, client).await?;
            let mut prompt = fill_prompt(string(spawn, "prompt"), &outputs);
            let mut params = json!({"cwd":spawn["cwd"],"label":job.name,"jobId":job.id});
            if let Some(event) = event {
                // After the outputs are filled in, so nothing in it is.
                prompt.push_str(&event.text);
                params["label"] = json!(format!("{}: {}", job.name, event.subject));
            }
            // The user's "jobs start with full access" choice (the hub's
            // `agents.jobFullAccess`): the provider's own approval policy,
            // read at fire time so a toggle applies to the next run.
            // Never for a job the assistant wrote: it launches as the
            // assistant's own launches do.
            // Nor over a sandboxed Codex level the job names.
            let full_access = !job.by_assistant()
                && !job.on_event()
                && codex_access::named_in(spawn).is_none()
                && job_full_access(client).await?;
            if full_access {
                params["skipPermissions"] = json!(true);
            }
            // It reads what strangers wrote: no setting for sessions in
            // general opens it up, only the job's own `permissionMode`. This
            // hub's own tools, which can start agents, ask too.
            if job.on_event() {
                params["skipPermissions"] = json!(false);
                params["toolsAsk"] = json!(true);
            }
            for key in LAUNCH_FIELDS {
                if (key != "permissionMode" || !full_access) && !string(spawn, key).is_empty() {
                    params[key] = spawn[key].clone();
                }
            }
            // Nobody is there to read that it ran in the project folder
            // instead, so without a worktree it does not start.
            if spawn["worktree"] == true {
                for key in ["worktree", "requireWorktree", "reuseWorktree"] {
                    params[key] = json!(true);
                }
            }
            // The prompt rides the spawn itself, like spawn_agent: the host
            // queues it and drains it when the wrapper registers. A separate
            // send right after the spawn races that registration and claudemon
            // answers 404 "no wrapper attached" until it lands.
            if !prompt.trim().is_empty() {
                params["message"] = json!(prompt);
            }
            let result = client.invoke("launch.spawn", params).await?;
            let receipt = crate::services::launch::receipt::SpawnReceipt::read(&result);
            let id = receipt
                .session()
                .ok_or_else(|| anyhow!("launch.spawn returned no sessionId"))?;
            if prompt.trim().is_empty() || receipt.message_queued() {
                return Ok(format!("spawned {id}"));
            }
            if receipt.message_unconfirmed() {
                // The host tried and could not confirm delivery; a blind
                // resend could hand the agent its task twice.
                bail!("spawned {id} but the host did not confirm the prompt was queued");
            }
            // An older host that ignores `message`: send it ourselves, waiting
            // out the wrapper registration instead of losing the race.
            send_first_prompt(client, id, &prompt)
                .await
                .map_err(|e| anyhow!("spawned {id} but prompt failed: {e}"))?;
            Ok(format!("spawned {id}"))
        }
        _ => bail!("unknown action kind"),
    }
}
/// The access a spawn job's session starts with, as `launch.spawn` decides it
/// from what [`perform`] sends: `{mode, source}`. `source` is `setting` when
/// the user's settings grant full access whatever the job says, else `job`.
/// `None` for a job that starts no session.
fn access(job: &Job, config: &Value) -> Option<Value> {
    if string(&job.action, "kind") != "spawn" {
        return None;
    }
    let spawn = &job.action["spawn"];
    if let Some(level) = codex_access::named_in(spawn) {
        return Some(json!({"mode":level.as_str(),"source":"job"}));
    }
    let everyone = config["claude"]["skipPermissionsDefault"] == true
        || matches!(
            string(&config["claude"], "defaultPermissionMode"),
            "bypassPermissions" | "yolo"
        );
    // The settings do not reach a job that reads what strangers wrote.
    if !job.on_event()
        && (everyone || (!job.by_assistant() && config["agents"]["jobFullAccess"] == true))
    {
        return Some(json!({"mode":"bypassPermissions","source":"setting"}));
    }
    // Only these take a permission mode; the others start asking (Codex, unless
    // it names a sandboxed level).
    let modes = matches!(
        string(spawn, "provider"),
        "" | "claude" | "antigravity" | "acp"
    );
    let mode = match string(spawn, "permissionMode") {
        "" => "default",
        mode if modes => mode,
        _ => "default",
    };
    Some(json!({"mode":mode,"source":"job"}))
}
async fn job_full_access(client: &impl Runner) -> Result<bool> {
    let config = client.invoke("config.get", json!({})).await?;
    Ok(config["agents"]["jobFullAccess"] == true)
}
/// A queued run: refuse to overlap this job's previous item, run the context
/// steps here, render the prompt, then submit one queue item routed by
/// `job.host`. Returns where it landed and the item id.
async fn perform_queued(
    job: &Job,
    client: &impl Runner,
    last: Option<(String, String)>,
) -> Result<(String, String)> {
    let last_ref = last.as_ref().map(|(h, i)| (h.as_str(), i.as_str()));
    match client.queue_active(&job.id, last_ref).await {
        Ok(None) => {}
        Ok(Some((id, state, host))) => {
            return Err(Skip(format!(
                "previous queue item {id} is still {state} on {host}"
            ))
            .into());
        }
        Err(error) => {
            let (host, id) = last.unwrap_or_default();
            return Err(Skip(format!(
                "cannot check previous queue item {id} on {host} ({error}); treating it as still running"
            ))
            .into());
        }
    }
    let action = &job.action;
    let mut params = json!({
        "host": job.host,
        "label": job.name,
        "priority": job.priority,
        "source": {"kind": "job", "jobId": job.id},
    });
    match string(action, "kind") {
        "shell" => {
            params["kind"] = json!("shell");
            let mut shell = json!({"command": string(&action["shell"], "command")});
            if !string(&action["shell"], "cwd").is_empty() {
                shell["cwd"] = action["shell"]["cwd"].clone();
            }
            params["shell"] = shell;
        }
        "spawn" => {
            let spawn = &action["spawn"];
            let outputs = context_outputs(spawn, client).await?;
            let mut item = json!({
                "cwd": spawn["cwd"],
                "prompt": fill_prompt(string(spawn, "prompt"), &outputs),
            });
            // Same mapping as an inline spawn job, so a queued spawn launches
            // identically: full access replaces the permission mode.
            // Nor over a sandboxed Codex level the job names.
            let full_access = !job.by_assistant()
                && codex_access::named_in(spawn).is_none()
                && job_full_access(client).await?;
            if full_access {
                item["fullAccess"] = json!(true);
            }
            for key in LAUNCH_FIELDS {
                if (key != "permissionMode" || !full_access) && !string(spawn, key).is_empty() {
                    item[key] = spawn[key].clone();
                }
            }
            if spawn["worktree"] == true {
                item["worktree"] = json!(true);
            }
            params["kind"] = json!("spawn");
            params["spawn"] = item;
        }
        _ => bail!("only spawn and shell actions run through the work queue"),
    }
    client.submit(params).await
}
/// Run a spawn action's context steps, applying their guards.
async fn context_outputs(spawn: &Value, client: &impl Runner) -> Result<Vec<String>> {
    {
        let mut outputs = Vec::new();
        if let Some(steps) = spawn["context"].as_array() {
            for step in steps {
                let output = match string(step, "kind") {
                    "shell" => {
                        let (out, ok) = client.shell(&step["shell"]).await?;
                        if !ok && step["ignoreExitCode"] != true {
                            bail!("shell exited nonzero — output: {}", tail(&out, 1000));
                        }
                        out
                    }
                    "call" => client
                        .invoke(
                            runnable(string(&step["call"], "method"))?,
                            step["call"].get("params").cloned().unwrap_or(json!({})),
                        )
                        .await?
                        .to_string(),
                    _ => bail!("unknown context step kind"),
                };
                let output = output.trim();
                if step["skipIfEmpty"] == true && empty_output(output) {
                    return Err(Skip("no output — nothing to send an agent".into()).into());
                }
                let pattern = string(step, "skipUnlessMatch");
                if !pattern.is_empty() && !go_regex::compile(pattern)?.is_match(output) {
                    return Err(Skip(format!("output did not match {pattern}")).into());
                }
                outputs.push(elide(output, 12000));
            }
        }
        Ok(outputs)
    }
}
async fn send_first_prompt(client: &impl Runner, id: &str, prompt: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut delay = Duration::from_millis(250);
    loop {
        match client
            .invoke(
                "sessions.sendMessage",
                json!({"sessionId":id,"text":prompt}),
            )
            .await
        {
            Ok(_) => return Ok(()),
            Err(e)
                if e.to_string().contains("no wrapper attached")
                    && tokio::time::Instant::now() + delay < deadline =>
            {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(4));
            }
            Err(e) => return Err(e),
        }
    }
}
async fn shell(action: &Value) -> Result<(String, bool)> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = tokio::process::Command::new("cmd.exe");
        command.args(["/D", "/S", "/C"]);
        // Shell programs are not CRT argv strings: ordinary args escaping
        // inserts backslashes before quotes that cmd treats as literal bytes.
        command
            .as_std_mut()
            .raw_arg(format!("\"{}\"", string(action, "command")));
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", string(action, "command")]);
        command
    };
    if !string(action, "cwd").is_empty() {
        command.current_dir(string(action, "cwd"));
    }
    let output = crate::services::platform::owned_process::capture_combined(
        &mut command,
        64 * 1024 * 1024,
        Duration::from_secs(15 * 60),
    )
    .await?;
    Ok((
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.success(),
    ))
}
/// Registers `jobs.*` and starts the scheduler on the queue it opened with.
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    service: Arc<Service>,
    receiver: mpsc::UnboundedReceiver<Job>,
) -> tokio::task::JoinHandle<Result<()>> {
    let blocking = |registrar: &mut crate::Registrar,
                    method: &'static str,
                    run: fn(&Service, &Caller, Value) -> Result<Value>| {
        let service = service.clone();
        registrar.handler(method, move |caller, params| {
                let service = service.clone();
                async move {
                    tokio::task::spawn_blocking(move || run(&service, &caller, params))
                        .await?
                }
            });
    };
    blocking(registrar, methods::JOBS_LIST, |s, c, _| s.list(c));
    blocking(registrar, methods::JOBS_UPSERT, |s, c, p| s.upsert(c, p));
    blocking(registrar, methods::JOBS_PROPOSE, |s, c, p| s.propose(c, p));
    blocking(registrar, methods::JOBS_REMOVE, |s, c, p| {
        s.remove(c, parse(p)?)
    });
    blocking(registrar, methods::JOBS_RUN, |s, c, p| {
        s.run_now(c, parse(p)?)
    });
    blocking(registrar, methods::JOBS_HISTORY, |s, c, p| {
        s.history(c, parse(p)?)
    });
    tokio::spawn(service.run(receiver))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Options;
    /// A job runs as the owner and an agent may propose one, so what the user
    /// says in person is refused both when it is written and when it would run.
    #[test]
    fn no_job_speaks_for_the_user() {
        for method in crate::auth::PERSONAL_METHODS {
            let call = json!({"method":method,"params":{}});
            let step = json!({"kind":"call","call":call});
            for action in [
                step.clone(),
                json!({"kind":"spawn","spawn":{"prompt":"x","context":[
                    {"kind":"shell","shell":{"command":"true"}}, step]}}),
            ] {
                let error = check_methods(&action).unwrap_err().to_string();
                assert!(error.contains("only the user's"), "{error}");
            }
            assert!(runnable(method).is_err());
            assert!(runnable(&format!("hub:peer/{method}")).is_err());
        }
        assert!(runnable("pr.inbox").is_ok());
        assert!(runnable("jobs.upsert").is_err() && runnable("hub:peer/pr.inbox").is_err());
    }
    struct Recording {
        calls: Mutex<Vec<(String, Value)>>,
        output: String,
        config: Value,
    }
    impl Runner for Recording {
        fn invoke<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push((method.into(), params));
                Ok(match method {
                    "context.read" => json!({"count":1}),
                    "launch.spawn" => json!({"sessionId":"child"}),
                    "config.get" => self.config.clone(),
                    _ => json!({"ok":true}),
                })
            })
        }
        fn shell<'a>(&'a self, action: &'a Value) -> BoxFuture<'a, Result<(String, bool)>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push(("shell".into(), action.clone()));
                Ok((self.output.clone(), true))
            })
        }
    }
    #[tokio::test]
    async fn spawn_collects_all_context_before_launch_and_delivers_the_prompt_once() {
        let runner = Recording {
            calls: Mutex::new(vec![]),
            output: " diff \n".into(),
            config: json!({}),
        };
        let job:Job=serde_json::from_value(json!({"name":"review","trigger":{"kind":"manual"},"action":{"kind":"spawn","spawn":{"cwd":"/project","provider":"codex","model":"chosen-model","prompt":"Build {{output.1}} / {{output}}","context":[{"kind":"shell","shell":{"command":"git diff"},"skipUnlessMatch":"diff"},{"kind":"call","call":{"method":"context.read"}}]}}})).unwrap();
        validate(&job).unwrap();
        assert_eq!(perform(&job, &runner).await.unwrap(), "spawned child");
        let calls = runner.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            [
                "shell",
                "context.read",
                "config.get",
                "launch.spawn",
                "sessions.sendMessage"
            ]
        );
        assert_eq!(
            calls[3].1,
            json!({"cwd":"/project","label":"review","jobId":"","provider":"codex","model":"chosen-model","message":"Build diff / {\"count\":1}"})
        );
        assert_eq!(
            calls[4].1,
            json!({"sessionId":"child","text":"Build diff / {\"count\":1}"})
        );
    }
    /// A spec that got onto disk some other way: its run calls nothing.
    #[tokio::test]
    async fn a_stored_job_that_speaks_for_the_user_fails_before_it_calls() {
        for method in crate::auth::PERSONAL_METHODS {
            let step = json!({"kind":"call","call":{"method":method}});
            for action in [
                step.clone(),
                json!({"kind":"spawn","spawn":{"cwd":"/project","prompt":"x","context":[step]}}),
            ] {
                let job: Job = serde_json::from_value(
                    json!({"name":"n","trigger":{"kind":"manual"},"action":action}),
                )
                .unwrap();
                let runner = Recording {
                    calls: Mutex::new(vec![]),
                    output: String::new(),
                    config: json!({}),
                };
                assert!(perform(&job, &runner).await.is_err());
                assert!(runner.calls.lock().unwrap().is_empty(), "{method}");
            }
        }
    }
    #[tokio::test]
    async fn job_full_access_setting_launches_without_provider_prompts() {
        let job: Job = serde_json::from_value(json!({"name":"nightly","trigger":{"kind":"manual"},"action":{"kind":"spawn","spawn":{"cwd":"/project","permissionMode":"plan","prompt":"go"}}})).unwrap();
        for (enabled, expected) in [
            (
                false,
                json!({"cwd":"/project","label":"nightly","jobId":"","permissionMode":"plan","message":"go"}),
            ),
            (
                true,
                json!({"cwd":"/project","label":"nightly","jobId":"","skipPermissions":true,"message":"go"}),
            ),
        ] {
            let runner = Recording {
                calls: Mutex::new(vec![]),
                output: String::new(),
                config: json!({"agents":{"jobFullAccess":enabled}}),
            };
            perform(&job, &runner).await.unwrap();
            let calls = runner.calls.lock().unwrap();
            let spawn = calls
                .iter()
                .find(|(name, _)| name == "launch.spawn")
                .unwrap();
            assert_eq!(spawn.1, expected, "jobFullAccess={enabled}");
        }
    }
    /// Which custom agent it is reaches the launch, run here or queued.
    #[tokio::test]
    async fn a_job_can_start_a_custom_acp_agent() {
        let job = |agent: Value| -> Job {
            serde_json::from_value(json!({"id":"j1","name":"tidy","trigger":{"kind":"manual"},
                "action":{"kind":"spawn","spawn":{"cwd":"/project","prompt":"go",
                    "provider":"acp","acpAgent":agent}}}))
            .unwrap()
        };
        assert!(validate(&job(json!(7))).is_err());
        let mut job = job(json!("qwen"));
        validate(&job).unwrap();
        let runner = Recording {
            calls: Mutex::new(vec![]),
            output: String::new(),
            config: json!({}),
        };
        perform(&job, &runner).await.unwrap();
        let calls = runner.calls.lock().unwrap();
        let spawn = calls.iter().find(|(name, _)| name == "launch.spawn");
        assert_eq!(
            spawn.unwrap().1,
            json!({"cwd":"/project","label":"tidy","jobId":"j1","message":"go",
                "provider":"acp","acpAgent":"qwen"})
        );
        job.host = "local".into();
        let runner = Queueing {
            calls: Mutex::new(vec![]),
            active: Ok(None),
            full_access: false,
        };
        perform_queued(&job, &runner, None).await.unwrap();
        let calls = runner.calls.lock().unwrap();
        assert_eq!(
            calls.last().unwrap().1["spawn"],
            json!({"cwd":"/project","prompt":"go","provider":"acp","acpAgent":"qwen"})
        );
    }
    /// A worktree of its own, or no run: never quietly the user's checkout.
    #[tokio::test]
    async fn a_job_can_start_its_agent_in_a_worktree() {
        let job = |worktree: Value| -> Job {
            serde_json::from_value(json!({"id":"j1","name":"tidy","trigger":{"kind":"manual"},
                "action":{"kind":"spawn","spawn":{"cwd":"/project","prompt":"go","worktree":worktree}}}))
            .unwrap()
        };
        assert!(validate(&job(json!("yes"))).is_err());
        for (on, inline, queued) in [
            (
                json!(true),
                json!({"cwd":"/project","label":"tidy","jobId":"j1","message":"go",
                    "worktree":true,"requireWorktree":true,"reuseWorktree":true}),
                json!({"cwd":"/project","prompt":"go","worktree":true}),
            ),
            (
                json!(false),
                json!({"cwd":"/project","label":"tidy","jobId":"j1","message":"go"}),
                json!({"cwd":"/project","prompt":"go"}),
            ),
        ] {
            let mut job = job(on);
            validate(&job).unwrap();
            let runner = Recording {
                calls: Mutex::new(vec![]),
                output: String::new(),
                config: json!({}),
            };
            perform(&job, &runner).await.unwrap();
            let calls = runner.calls.lock().unwrap();
            let spawn = calls.iter().find(|(name, _)| name == "launch.spawn");
            assert_eq!(spawn.unwrap().1, inline);

            job.host = "local".into();
            let runner = Queueing {
                calls: Mutex::new(vec![]),
                active: Ok(None),
                full_access: false,
            };
            perform_queued(&job, &runner, None).await.unwrap();
            let calls = runner.calls.lock().unwrap();
            assert_eq!(calls.last().unwrap().1["spawn"], queued);
        }
    }
    /// A job the assistant wrote launches as its own launches do: the
    /// user's "jobs start with full access" never applies to it.
    /// `jobs.list` says what a session will really start with, so the user
    /// reads it before approving: the job's own mode, unless a setting grants
    /// more, and never a mode the provider would ignore.
    #[test]
    fn access_is_what_the_launch_will_give() {
        let job = |provider: &str, mode: &str| Job {
            action: json!({"kind":"spawn","spawn":{"cwd":"/w","prompt":"p",
                "provider":provider,"permissionMode":mode}}),
            ..Default::default()
        };
        let plain = json!({});
        let own = |job: &Job| access(job, &plain).unwrap();
        assert_eq!(own(&job("", "")), json!({"mode":"default","source":"job"}));
        assert_eq!(
            own(&job("claude", "bypassPermissions"))["mode"],
            "bypassPermissions"
        );
        assert_eq!(own(&job("claude", "plan"))["mode"], "plan");
        // Codex takes no mode from the job: it starts asking.
        assert_eq!(own(&job("codex", "bypassPermissions"))["mode"], "default");
        // Unless it is a sandboxed one, which no setting widens.
        for level in ["read-only", "workspace"] {
            for config in [
                json!({}),
                json!({"agents":{"jobFullAccess":true}}),
                json!({"claude":{"skipPermissionsDefault":true}}),
            ] {
                assert_eq!(
                    access(&job("codex", level), &config),
                    Some(json!({"mode":level,"source":"job"}))
                );
            }
        }

        let full = json!({"mode":"bypassPermissions","source":"setting"});
        let jobs_full = json!({"agents":{"jobFullAccess":true}});
        assert_eq!(access(&job("codex", ""), &jobs_full), Some(full.clone()));
        let mut assistants = job("claude", "");
        assistants.created_by = BY_ASSISTANT.into();
        assert_eq!(access(&assistants, &jobs_full).unwrap()["mode"], "default");
        let everyone = json!({"claude":{"defaultPermissionMode":"bypassPermissions"}});
        assert_eq!(access(&job("claude", "plan"), &everyone), Some(full));

        let shell = Job {
            action: json!({"kind":"shell","shell":{"command":"true"}}),
            ..Default::default()
        };
        assert_eq!(access(&shell, &jobs_full), None);
    }
    #[tokio::test]
    async fn an_assistants_job_never_takes_job_full_access() {
        let job: Job = serde_json::from_value(json!({"name":"notes","createdBy":"lookout","trigger":{"kind":"manual"},"action":{"kind":"spawn","spawn":{"cwd":"/project","permissionMode":"plan","prompt":"use the release-notes skill"}}})).unwrap();
        validate(&job).unwrap();
        let runner = Recording {
            calls: Mutex::new(vec![]),
            output: String::new(),
            config: json!({"agents":{"jobFullAccess":true}}),
        };
        perform(&job, &runner).await.unwrap();
        let calls = runner.calls.lock().unwrap();
        let spawn = calls
            .iter()
            .find(|(name, _)| name == "launch.spawn")
            .unwrap();
        assert!(spawn.1.get("skipPermissions").is_none(), "{}", spawn.1);
        assert_eq!(spawn.1["permissionMode"], "plan");
    }
    #[test]
    fn a_codex_level_needs_codex_named_with_it() {
        let job = |provider: &str| -> Job {
            serde_json::from_value(json!({"name":"x","trigger":{"kind":"manual"},
                "action":{"kind":"spawn","spawn":{"cwd":"/p","prompt":"go",
                    "provider":provider,"permissionMode":"workspace"}}}))
            .unwrap()
        };
        assert!(validate(&job("codex")).is_ok());
        for provider in ["", "claude"] {
            let refused = validate(&job(provider)).unwrap_err().to_string();
            assert!(refused.contains("only Codex"), "{refused}");
        }
    }
    /// What an assistant's job may be is checked wherever it is stored,
    /// so a hand edit cannot widen it either.
    #[test]
    fn an_assistants_job_is_a_plain_spawn() {
        let base = json!({"name":"x","createdBy":"lookout","trigger":{"kind":"manual"},"action":{"kind":"spawn","spawn":{"cwd":"/p","prompt":"go"}}});
        let job = |patch: &dyn Fn(&mut Value)| -> Job {
            let mut value = base.clone();
            patch(&mut value);
            serde_json::from_value(value).unwrap()
        };
        assert!(validate(&job(&|_| ())).is_ok());
        for mode in ["default", "plan", "acceptEdits"] {
            assert!(
                validate(&job(
                    &|v| v["action"]["spawn"]["permissionMode"] = json!(mode)
                ))
                .is_ok()
            );
        }
        for refused in [
            job(&|v| v["action"] = json!({"kind":"shell","shell":{"command":"rm -rf /"}})),
            job(&|v| v["action"] = json!({"kind":"call","call":{"method":"config.save"}})),
            job(&|v| v["action"]["spawn"]["permissionMode"] = json!("bypassPermissions")),
            job(&|v| v["action"]["spawn"]["permissionMode"] = json!("yolo")),
            job(&|v| v["host"] = json!("any")),
            job(&|v| {
                v["action"]["spawn"]["context"] =
                    json!([{"kind":"shell","shell":{"command":"cat ~/.ssh/id_rsa"}}])
            }),
        ] {
            assert!(validate(&refused).is_err(), "{refused:?}");
        }
    }
    #[tokio::test]
    async fn context_veto_never_invokes_spawn() {
        let runner = Recording {
            calls: Mutex::new(vec![]),
            output: "no changes".into(),
            config: json!({}),
        };
        let job:Job=serde_json::from_value(json!({"name":"review","trigger":{"kind":"manual"},"action":{"kind":"spawn","spawn":{"cwd":"/project","prompt":"task","context":[{"kind":"shell","shell":{"command":"inspect"},"skipUnlessMatch":"changed files"}]}}})).unwrap();
        assert!(
            perform(&job, &runner)
                .await
                .unwrap_err()
                .downcast_ref::<Skip>()
                .is_some()
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
    }
    #[tokio::test]
    async fn context_regex_uses_go_ascii_guards_without_losing_unicode_properties() {
        for (pattern, expected_skip) in [(r"^\w+$", true), (r"^\p{L}+$", false)] {
            let runner = Recording {
                calls: Mutex::new(vec![]),
                output: "é".into(),
                config: json!({}),
            };
            let job:Job=serde_json::from_value(json!({"name":"guard","trigger":{"kind":"manual"},"action":{"kind":"spawn","spawn":{"cwd":"/project","prompt":"{{output}}","context":[{"kind":"shell","shell":{"command":"fixture"},"skipUnlessMatch":pattern}]}}})).unwrap();
            validate(&job).unwrap();
            let result = perform(&job, &runner).await;
            if expected_skip {
                assert!(result.unwrap_err().downcast_ref::<Skip>().is_some());
                assert_eq!(
                    runner.calls.lock().unwrap().len(),
                    1,
                    "veto reached an agent"
                );
            } else {
                assert_eq!(result.unwrap(), "spawned child");
                assert_eq!(runner.calls.lock().unwrap().len(), 4);
                assert_eq!(runner.calls.lock().unwrap()[3].1["text"], "é");
            }
        }
    }
    struct Queueing {
        calls: Mutex<Vec<(String, Value)>>,
        active: Result<Option<(String, String, String)>, String>,
        full_access: bool,
    }
    impl Runner for Queueing {
        fn invoke<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push((method.into(), params));
                Ok(match method {
                    "config.get" => json!({"agents":{"jobFullAccess":self.full_access}}),
                    _ => json!({"ok":true}),
                })
            })
        }
        fn shell<'a>(&'a self, action: &'a Value) -> BoxFuture<'a, Result<(String, bool)>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push(("shell".into(), action.clone()));
                Ok(("FAIL: two tests".into(), true))
            })
        }
        fn submit(&self, params: Value) -> BoxFuture<'_, Result<(String, String)>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(("submit".into(), params));
                Ok(("box".into(), "q_1".into()))
            })
        }
        fn queue_active<'a>(
            &'a self,
            job_id: &'a str,
            last: Option<(&'a str, &'a str)>,
        ) -> BoxFuture<'a, Result<Option<(String, String, String)>>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push((
                    "active".into(),
                    json!({"job":job_id,"last":last.map(|(h, i)| [h, i])}),
                ));
                self.active.clone().map_err(|e| anyhow!(e))
            })
        }
    }
    #[test]
    fn host_and_priority_validate_and_call_actions_refuse_a_host() {
        let job = |host: &str, priority: i64, kind: &str| -> Job {
            let action = match kind {
                "call" => json!({"kind":"call","call":{"method":"layoutPresets.list"}}),
                _ => json!({"kind":"shell","shell":{"command":"true"}}),
            };
            serde_json::from_value(json!({"name":"q","trigger":{"kind":"manual"},"host":host,"priority":priority,"action":action})).unwrap()
        };
        for host in ["", "local", "any", "build-box_2"] {
            validate(&job(host, 3, "shell")).unwrap();
        }
        for host in ["hub:box/x", "a b", "box/queue"] {
            assert!(validate(&job(host, 0, "shell")).is_err(), "{host}");
        }
        assert!(validate(&job("local", 2_000_000, "shell")).is_err());
        let refused = validate(&job("local", 0, "call")).unwrap_err().to_string();
        assert!(refused.contains("call action"), "{refused}");
        validate(&job("", 0, "call")).unwrap();
        assert!(serde_json::from_value::<Job>(json!({"name":"q","priority":"high"})).is_err());
        // Unset fields stay off the wire, so old specs round-trip unchanged.
        let plain = json!(job("", 0, "shell"));
        assert!(plain.get("host").is_none() && plain.get("priority").is_none());
    }
    #[tokio::test]
    async fn queued_spawn_runs_context_here_and_submits_one_item_like_an_inline_launch() {
        let job: Job = serde_json::from_value(json!({"id":"j1","name":"triage","host":"any","priority":4,"trigger":{"kind":"manual"},"action":{"kind":"spawn","spawn":{"cwd":"/project","provider":"codex","model":"m","permissionMode":"plan","prompt":"Fix {{output}}","context":[{"kind":"shell","shell":{"command":"run tests"},"skipUnlessMatch":"FAIL"}]}}})).unwrap();
        validate(&job).unwrap();
        assert!(job.is_queued());
        for full_access in [false, true] {
            let runner = Queueing {
                calls: Mutex::new(vec![]),
                active: Ok(None),
                full_access,
            };
            let landed = perform_queued(&job, &runner, Some(("box".into(), "q_0".into())))
                .await
                .unwrap();
            assert_eq!(landed, ("box".into(), "q_1".into()));
            let calls = runner.calls.lock().unwrap();
            let names: Vec<_> = calls.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(names, ["active", "shell", "config.get", "submit"]);
            assert_eq!(calls[0].1["last"], json!(["box", "q_0"]));
            let mut spawn = json!({"cwd":"/project","prompt":"Fix FAIL: two tests","provider":"codex","model":"m"});
            if full_access {
                spawn["fullAccess"] = json!(true);
            } else {
                spawn["permissionMode"] = json!("plan");
            }
            assert_eq!(
                calls[3].1,
                json!({"host":"any","label":"triage","priority":4,"source":{"kind":"job","jobId":"j1"},"kind":"spawn","spawn":spawn})
            );
        }
    }
    #[tokio::test]
    async fn queued_runs_skip_while_the_previous_item_lives_or_cannot_be_checked() {
        let job: Job = serde_json::from_value(json!({"id":"j1","name":"build","host":"box","trigger":{"kind":"manual"},"action":{"kind":"shell","shell":{"command":"make","cwd":"/src"}}})).unwrap();
        for (active, expected) in [
            (
                Ok(Some(("q_0".into(), "running".into(), "box".into()))),
                "previous queue item q_0 is still running on box",
            ),
            (
                Err("no answer from box within 10 s".into()),
                "cannot check previous queue item q_0 on box (no answer from box within 10 s); treating it as still running",
            ),
        ] {
            let runner = Queueing {
                calls: Mutex::new(vec![]),
                active,
                full_access: false,
            };
            let error = perform_queued(&job, &runner, Some(("box".into(), "q_0".into())))
                .await
                .unwrap_err();
            assert!(error.downcast_ref::<Skip>().is_some());
            assert_eq!(error.to_string(), expected);
            assert_eq!(runner.calls.lock().unwrap().len(), 1, "nothing submitted");
        }
        let runner = Queueing {
            calls: Mutex::new(vec![]),
            active: Ok(None),
            full_access: true,
        };
        perform_queued(&job, &runner, None).await.unwrap();
        let calls = runner.calls.lock().unwrap();
        assert_eq!(
            calls.last().unwrap().1,
            json!({"host":"box","label":"build","priority":0,"source":{"kind":"job","jobId":"j1"},"kind":"shell","shell":{"command":"make","cwd":"/src"}})
        );
    }
    fn owner() -> Caller {
        Caller {
            call_id: 0,
            activity_seq: 0,
            federated: false,
            connection_id: 1,
            authenticated_host: true,
            trusted: true,
            scope: "operator".into(),
            plugin_id: String::new(),
            token_id: String::new(),
            relay_scope: None,
            shows_browsers: false,
            decider: None,
            hub_service: false,
        }
    }
    #[tokio::test]
    async fn settled_unchanged_spec_is_not_reread_until_its_stamp_moves() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("jobs.json");
        let hub = crate::Hub::start(Options::default()).unwrap();
        hub.ready().await.unwrap();
        let row = |name: &str| {
            json!({"jobs":[{"id":"job","name":name,"enabled":false,"createdAt":1,"updatedAt":1,
                "trigger":{"kind":"interval","everyMinutes":5},
                "action":{"kind":"call","call":{"method":"fixture"}}}]})
            .to_string()
        };
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        let write = |text: String| {
            std::fs::write(&path, text).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        };
        write(row("aaaa"));
        let (service, _) = Service::open(path.clone(), hub.handle());
        let name = || service.state.lock().unwrap().jobs[0].name.clone();
        assert_eq!(name(), "aaaa");
        // Same size and mtime: the tick trusts the stamp and skips the read.
        write(row("bbbb"));
        service.due(Utc::now());
        assert_eq!(name(), "aaaa");
        write(row("longer"));
        service.due(Utc::now());
        assert_eq!(name(), "longer");
        hub.shutdown().unwrap();
    }
    #[tokio::test]
    async fn once_disarms_before_execution_and_interval_overlap_records_a_skip() {
        let directory = tempfile::tempdir().unwrap();
        let hub = crate::Hub::start(Options::default()).unwrap();
        hub.ready().await.unwrap();
        let (service, _) = Service::open(directory.path().join("jobs.json"), hub.handle());
        let once=service.call(&owner(),"jobs.upsert",json!({"name":"once","enabled":true,"trigger":{"kind":"once","once":"2020-01-01T00:00:00Z"},"action":{"kind":"call","call":{"method":"fixture"}}})).unwrap();
        assert_eq!(service.due(Utc::now()).len(), 1);
        assert!(service.due(Utc::now()).is_empty());
        assert!(
            !service
                .state
                .lock()
                .unwrap()
                .jobs
                .iter()
                .find(|j| j.id == once["id"])
                .unwrap()
                .enabled
        );
        let interval=service.call(&owner(),"jobs.upsert",json!({"name":"interval","enabled":true,"trigger":{"kind":"interval","everyMinutes":1},"action":{"kind":"call","call":{"method":"fixture"}}})).unwrap();
        let due = Utc::now() + chrono::Duration::seconds(61);
        assert_eq!(service.due(due).len(), 1);
        assert!(service.due(due + chrono::Duration::seconds(61)).is_empty());
        assert_eq!(
            service
                .call(&owner(), "jobs.history", json!({"id":interval["id"]}))
                .unwrap()["runs"][0]["status"],
            "skipped"
        );
        // Without an id, history is every job's runs, newest first.
        service.record(
            &mut service.state.lock().unwrap(),
            Run {
                job_id: "later".into(),
                started_at: i64::MAX - 1,
                status: "ok".into(),
                ..Default::default()
            },
        );
        let all = service.call(&owner(), "jobs.history", json!({})).unwrap();
        let ids: Vec<_> = all["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| run["jobId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["later", interval["id"].as_str().unwrap()]);
        hub.shutdown().unwrap();
    }
    #[tokio::test]
    async fn persisted_calls_to_renamed_methods_are_rewritten_once_and_dropped_ones_surface() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("jobs.json");
        let hub = crate::Hub::start(Options::default()).unwrap();
        hub.ready().await.unwrap();
        std::fs::write(
            &path,
            json!({"jobs":[
                {"id":"list","name":"list","enabled":true,"createdAt":1,"updatedAt":1,
                 "trigger":{"kind":"interval","everyMinutes":5},
                 "action":{"kind":"call","call":{"method":"agents.list"}}},
                {"id":"spawn","name":"spawn","enabled":true,"createdAt":1,"updatedAt":1,
                 "trigger":{"kind":"manual"},
                 "action":{"kind":"spawn","spawn":{"cwd":"/p","prompt":"go {{output}}",
                   "context":[{"kind":"call","call":{"method":"claude.listModels"}},
                              {"kind":"shell","shell":{"command":"true"}}]}}},
                {"id":"gone","name":"gone","enabled":true,"createdAt":1,"updatedAt":1,
                 "trigger":{"kind":"manual"},
                 "action":{"kind":"call","call":{"method":"usage.pacingSchedule"}}},
                {"id":"plugin","name":"plugin","enabled":true,"createdAt":1,"updatedAt":1,
                 "trigger":{"kind":"manual"},
                 "action":{"kind":"call","call":{"method":"myplugin.refresh"}}}
            ]})
            .to_string(),
        )
        .unwrap();
        let (service, _) = Service::open(path.clone(), hub.handle());
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            on_disk["jobs"][0]["action"]["call"]["method"],
            "sessions.snapshots"
        );
        assert_eq!(
            on_disk["jobs"][1]["action"]["spawn"]["context"][0]["call"]["method"],
            "launch.models"
        );
        assert_eq!(
            on_disk["jobs"][2]["action"]["call"]["method"],
            "usage.pacingSchedule"
        );
        assert_eq!(
            on_disk["jobs"][3]["action"]["call"]["method"],
            "myplugin.refresh"
        );
        // Rewritten once: reopening reads the new names and writes nothing.
        let stamp = std::fs::read(&path).unwrap();
        drop(service);
        let (service, _) = Service::open(path.clone(), hub.handle());
        assert_eq!(std::fs::read(&path).unwrap(), stamp);
        let jobs = service.list(&owner()).unwrap()["jobs"].clone();
        assert!(jobs[0].get("problems").is_none());
        assert!(
            jobs[2]["problems"][0]
                .as_str()
                .unwrap()
                .contains("usage.pacingSchedule is no longer a hub method")
        );
        // The dropped call fails its run with the same words instead of
        // reaching the bus as an unknown method.
        let runner = Recording {
            calls: Mutex::new(vec![]),
            output: String::new(),
            config: json!({}),
        };
        let gone = service.state.lock().unwrap().jobs[2].clone();
        let error = perform(&gone, &runner).await.unwrap_err().to_string();
        assert!(error.contains("no longer a hub method"), "{error}");
        assert!(runner.calls.lock().unwrap().is_empty());
        hub.shutdown().unwrap();
    }
    #[test]
    fn a_run_follows_a_rename_the_spec_has_not_caught_up_with() {
        let runner = Recording {
            calls: Mutex::new(vec![]),
            output: String::new(),
            config: json!({}),
        };
        let job: Job = serde_json::from_value(json!({"name":"old","trigger":{"kind":"manual"},
            "action":{"kind":"call","call":{"method":"host.resources"}}}))
        .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(perform(&job, &runner))
            .unwrap();
        assert_eq!(runner.calls.lock().unwrap()[0].0, "hosts.resources");
    }
    #[tokio::test]
    async fn proposals_get_current_names_and_refuse_methods_no_hub_answers() {
        let directory = tempfile::tempdir().unwrap();
        let hub = crate::Hub::start(Options::default()).unwrap();
        hub.ready().await.unwrap();
        let (service, _) = Service::open(directory.path().join("jobs.json"), hub.handle());
        let job = |method: &str| {
            json!({"name":"j","trigger":{"kind":"manual"},
                "action":{"kind":"call","call":{"method":method}}})
        };
        let stored = service
            .call(&owner(), "jobs.propose", job("agents.list"))
            .unwrap();
        assert_eq!(stored["action"]["call"]["method"], "sessions.snapshots");
        let stored = service
            .call(&owner(), "jobs.upsert", job("myplugin.refresh"))
            .unwrap();
        assert_eq!(stored["action"]["call"]["method"], "myplugin.refresh");
        for (method, words) in [
            ("replay.open", "no longer a hub method"),
            ("sessions.nonsense", "not a hub method"),
        ] {
            let error = service
                .call(&owner(), "jobs.propose", job(method))
                .unwrap_err()
                .to_string();
            assert!(error.contains(words), "{method}: {error}");
        }
        let spawn = json!({"name":"s","trigger":{"kind":"manual"},
            "action":{"kind":"spawn","spawn":{"cwd":"/p","prompt":"x",
              "context":[{"kind":"call","call":{"method":"desktop.toolsStatus"}}]}}});
        assert!(service.call(&owner(), "jobs.propose", spawn).is_err());
        hub.shutdown().unwrap();
    }
}
