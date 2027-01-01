//! Hub jobs as the native Jobs view shows them.
//!
//! Jobs are written by agents (the `scheduled-jobs` skill and `propose_job`);
//! this client only reads them and performs the owner's few writes: approve a
//! proposal, pause/resume, run now, remove. The hub owns the spec, validation
//! and scheduling (`services/hub-rs/src/services/jobs.rs`), and every write is
//! a whole-spec `jobs.upsert` built from the row the hub listed, so a field
//! this client does not know about survives it.
//!
//! Approving a proposal is the one write that turns an agent's spec into a
//! job: clear `proposedBy` and arm it. A proposal that names `replaces` is
//! applied by the hub to that job in place (keeping its id, history and
//! on/off state), so the view shows it beside the job it would change.
use crate::kernel::{Provider, SessionMode};
use crate::launch::{LaunchProvider, Permission};
use crate::sessions::session::Session;
use chrono::{DateTime, Local, Utc};
use serde_json::{Value, json};

/// Fields `jobs.list` adds to the spec; never sent back.
const LIVE_FIELDS: [&str; 6] = [
    "nextRunAt",
    "running",
    "run",
    "lastRun",
    "problems",
    "access",
];
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// The job it belongs to; empty from hubs that predate it.
    pub job_id: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// `ok`, `error` or `skipped`; `running` or `waiting` while its session
    /// is at work.
    pub status: String,
    pub detail: String,
    /// The session it started; empty when it started none.
    pub session: String,
}

impl Run {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            job_id: value["jobId"].as_str().unwrap_or("").to_owned(),
            started_at: value["startedAt"].as_i64()?,
            finished_at: value["finishedAt"].as_i64().filter(|&at| at > 0),
            status: value["status"].as_str().unwrap_or("").to_owned(),
            detail: value["detail"].as_str().unwrap_or("").to_owned(),
            session: value["sessionId"].as_str().unwrap_or("").to_owned(),
        })
    }

    /// Its session is still at work, or waits for the user.
    pub fn open(&self) -> bool {
        matches!(self.status.as_str(), "running" | "waiting")
    }

    /// Its session waits for the user.
    pub fn waiting(&self) -> bool {
        self.status == "waiting"
    }

    pub fn label(&self) -> &'static str {
        match self.status.as_str() {
            "ok" => "ok",
            "skipped" => "skipped",
            "running" => "running",
            "waiting" => "needs you",
            _ => "failed",
        }
    }

    /// The detail's first non-blank line, for a one-line row.
    pub fn summary(&self) -> &str {
        self.detail
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
    }

    /// The session a spawn action started. Runs recorded before the hub
    /// followed them only say `"spawned <id>"`.
    pub fn spawned(&self) -> Option<&str> {
        if !self.session.is_empty() {
            return Some(&self.session);
        }
        self.detail
            .strip_prefix("spawned ")
            .filter(|id| !id.is_empty() && !id.contains(char::is_whitespace))
    }

    /// `"4s"`, `"2m 5s"`; empty when unfinished.
    pub fn duration(&self) -> String {
        let Some(end) = self.finished_at.filter(|&end| end > self.started_at) else {
            return String::new();
        };
        let secs = (end - self.started_at) / 1000;
        match secs {
            0 => "<1s".into(),
            1..=59 => format!("{secs}s"),
            _ => format!("{}m {}s", secs / 60, secs % 60),
        }
    }
}

/// A session the hub no longer lists: over, and nothing else is known of it.
pub fn ended_session(id: &str) -> Session {
    Session {
        id: id.into(),
        mode: Some(SessionMode::Stopped),
        ..Session::default()
    }
}

/// What a job may do without the user, in words. Nobody watches a job, so a
/// session that asks stops at its first question until somebody answers.
#[derive(Clone, Debug, PartialEq)]
pub enum Access {
    /// A session with this permission mode.
    Session(Permission),
    /// A session whose full access comes from the user's settings, whatever
    /// the job asks for.
    Setting,
    /// A session with a mode this client has no words for.
    Unknown(String),
    /// A shell command or a hub call: there is nothing to ask.
    Direct,
}

impl Access {
    pub fn words(&self) -> String {
        match self {
            Self::Session(Permission::ReadOnly) => {
                "Reads files and runs commands that change nothing; will wait for you before it changes a file or goes online"
                    .into()
            }
            Self::Session(Permission::Workspace) => {
                "Never asks: changes files in its own folder and the temp folder only. Changes elsewhere, git commits and going online are refused"
                    .into()
            }
            Self::Session(Permission::Ask) => {
                "Asks before it runs anything, and will wait for you".into()
            }
            Self::Session(Permission::AcceptEdits) => {
                "Edits files on its own; will wait for you for the rest".into()
            }
            Self::Session(Permission::Auto) => {
                "Runs edits and safe commands on its own; will wait for you for the rest".into()
            }
            Self::Session(Permission::Plan) => {
                "Only plans; will wait for you before it changes anything".into()
            }
            Self::Session(Permission::FullAccess) => {
                "Full access: runs anything on this computer without asking you".into()
            }
            Self::Setting => {
                "Full access, from your settings: runs anything without asking you".into()
            }
            Self::Unknown(mode) => format!("Permission mode “{mode}”; may wait for you"),
            Self::Direct => "Runs as you, without asking".into(),
        }
    }

    /// It runs with no approval at all.
    pub fn full(&self) -> bool {
        matches!(self, Self::Session(Permission::FullAccess) | Self::Setting)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Non-empty: an agent proposed this and nobody has approved it.
    pub proposed_by: String,
    /// On a proposal: the id of the job it would change.
    pub replaces: String,
    pub next_run_at: Option<i64>,
    pub running: bool,
    /// The run whose session is at work now.
    pub run: Option<Run>,
    pub last_run: Option<Run>,
    /// Why it cannot work as written (it calls a method the hub no longer
    /// has).
    pub problems: Vec<String>,
    pub access: Access,
    /// The stored spec exactly as listed, without the live fields.
    pub spec: Value,
}

impl Job {
    fn parse(value: &Value) -> Option<Self> {
        let id = value["id"].as_str().filter(|id| !id.is_empty())?.to_owned();
        let mut spec = value.clone();
        let map = spec.as_object_mut()?;
        for field in LIVE_FIELDS {
            map.remove(field);
        }
        let text = |key: &str| value[key].as_str().unwrap_or("").trim().to_owned();
        Some(Self {
            id,
            name: text("name"),
            enabled: value["enabled"] == true,
            proposed_by: text("proposedBy"),
            replaces: text("replaces"),
            next_run_at: value["nextRunAt"].as_i64(),
            running: value["running"] == true,
            run: Run::parse(&value["run"]),
            last_run: Run::parse(&value["lastRun"]),
            problems: value["problems"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|problem| problem.as_str().map(str::to_owned))
                .collect(),
            access: Self::read_access(value),
            spec,
        })
    }

    /// What the hub says the job starts with, else (an older hub) what its
    /// spec asks for.
    fn read_access(value: &Value) -> Access {
        if value["action"]["kind"] != "spawn" {
            return Access::Direct;
        }
        if value["access"]["source"] == "setting" {
            return Access::Setting;
        }
        let spawn = &value["action"]["spawn"];
        let provider = spawn_provider(spawn);
        let mode = match (
            value["access"]["mode"].as_str(),
            provider.claude_permissions(),
        ) {
            (Some(mode), _) => mode,
            (None, true) => spawn["permissionMode"].as_str().unwrap_or("").trim(),
            (None, false) => "",
        };
        match mode {
            "" | "default" => Access::Session(Permission::Ask),
            mode => Permission::from_wire(&provider, mode)
                .map_or_else(|| Access::Unknown(mode.to_owned()), Access::Session),
        }
    }

    /// Session `id` this job started, as far as the job tells, for one the hub
    /// no longer lists.
    pub fn session(&self, id: &str) -> Session {
        let spawn = &self.spec["action"]["spawn"];
        Session {
            label: self.name.clone(),
            cwd: spawn["cwd"].as_str().unwrap_or("").into(),
            provider: spawn_provider(spawn),
            ..ended_session(id)
        }
    }

    /// The access the user may pick when approving this proposal. Empty when
    /// the job's own mode does not decide it: no session, a setting that
    /// grants more, or a provider that takes no mode from a job.
    /// `codex_access` is what the hub lists for Codex
    /// ([`Permission::offered`]).
    pub fn access_choices(&self, codex_access: &[String]) -> Vec<Permission> {
        let provider = spawn_provider(&self.spec["action"]["spawn"]);
        if !self.proposal() || matches!(self.access, Access::Direct | Access::Setting) {
            return Vec::new();
        }
        if provider == Provider::Codex {
            return self.codex_choices(codex_access);
        }
        if !provider.claude_permissions() {
            return Vec::new();
        }
        // The hub refuses the assistant's own jobs these two.
        let assistants = self.spec["createdBy"] == "lookout";
        Permission::choices(&provider)
            .iter()
            .copied()
            .filter(|p| !assistants || !matches!(p, Permission::Auto | Permission::FullAccess))
            .collect()
    }

    /// A Codex job takes only the sandboxed levels from its spec, never full
    /// access; without one it asks. One that names a level is not offered Ask:
    /// that would let a setting give it full access, which only its level
    /// keeps off.
    fn codex_choices(&self, codex_access: &[String]) -> Vec<Permission> {
        let asks = self.access == Access::Session(Permission::Ask);
        let mut choices = Permission::offered(&Provider::Codex, codex_access);
        choices.retain(|p| p.sandboxed().is_some() || asks && *p == Permission::Ask);
        // Ask alone is nothing to choose.
        if choices.len() < 2 {
            choices.clear();
        }
        choices
    }

    /// This proposal with the access the user picked instead of its own.
    pub fn with_access(&self, permission: Permission) -> Self {
        let mut job = self.clone();
        let provider = spawn_provider(&job.spec["action"]["spawn"]);
        if let Ok(mode) = permission.wire(&provider)
            && job.spec["action"]["spawn"].is_object()
        {
            // A job says asking in Claude's word, whoever runs it.
            let mode = if permission == Permission::Ask {
                "default"
            } else {
                mode
            };
            job.spec["action"]["spawn"]["permissionMode"] = json!(mode);
            job.access = Access::Session(permission);
        }
        job
    }

    /// It starts a session, which can work in a worktree.
    pub fn starts_session(&self) -> bool {
        self.spec["action"]["kind"] == "spawn" && self.spec["action"]["spawn"].is_object()
    }

    /// Its session works in a git worktree of its own, not in the folder.
    pub fn worktree(&self) -> bool {
        self.starts_session() && self.spec["action"]["spawn"]["worktree"] == true
    }

    /// This job with that turned on or off.
    pub fn with_worktree(&self, on: bool) -> Self {
        let mut job = self.clone();
        if job.starts_session() {
            job.spec["action"]["spawn"]["worktree"] = json!(on);
        }
        job
    }

    pub fn proposal(&self) -> bool {
        !self.proposed_by.is_empty()
    }

    /// A proposed change to another job, rather than a new job.
    pub fn change(&self) -> bool {
        self.proposal() && !self.replaces.is_empty()
    }

    /// The `jobs.upsert` that approves this proposal.
    pub fn approval(&self) -> Value {
        let mut spec = self.spec.clone();
        spec["enabled"] = json!(true);
        if let Some(map) = spec.as_object_mut() {
            map.remove("proposedBy");
        }
        spec
    }

    /// The `jobs.upsert` that pauses (`false`) or resumes (`true`) this job.
    pub fn with_enabled(&self, enabled: bool) -> Value {
        let mut spec = self.spec.clone();
        spec["enabled"] = json!(enabled);
        spec
    }

    pub fn trigger_summary(&self) -> String {
        trigger_summary(&self.spec["trigger"])
    }

    /// Where a due run goes (`docs/host-work-queue.md`): empty runs it
    /// inline as before; `local`, a peer or `any` submits a queue item.
    pub fn host(&self) -> &str {
        self.spec["host"].as_str().unwrap_or("").trim()
    }

    /// Queue priority; used only when [`Job::host`] is set.
    pub fn priority(&self) -> i64 {
        self.spec["priority"].as_i64().unwrap_or(0)
    }

    /// `"inline"`, `"queue · this machine"`, `"queue · gpu-box"`,
    /// `"queue · best fit"`, with the priority when it is not 0.
    pub fn host_label(&self) -> String {
        let host = match self.host() {
            "" => return "inline".into(),
            "local" => "queue · this machine".to_owned(),
            "any" => "queue · best fit".to_owned(),
            peer => format!("queue · {peer}"),
        };
        match self.priority() {
            0 => host,
            p => format!("{host} · priority {p}"),
        }
    }

    pub fn action_summary(&self) -> String {
        action_summary(&self.spec["action"])
    }

    /// Everything the job will do, field by field: what the user reads
    /// before approving it, since there is no editor to open it in.
    pub fn details(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".to_owned(), self.name.clone()),
            ("When".to_owned(), self.trigger_summary()),
        ];
        let action = &self.spec["action"];
        let text = |v: &Value, key: &str| v[key].as_str().unwrap_or("").trim().to_owned();
        match action["kind"].as_str().unwrap_or("") {
            "spawn" => {
                let spawn = &action["spawn"];
                rows.push(("Session in".into(), text(spawn, "cwd")));
                if self.worktree() {
                    rows.push(("Worktree".into(), "one of its own".into()));
                }
                let using: Vec<String> = ["provider", "acpAgent", "model", "effort"]
                    .iter()
                    .map(|key| match *key {
                        "model" => {
                            crate::launch::model_catalog::model_display_name(&text(spawn, key))
                        }
                        _ => text(spawn, key),
                    })
                    .filter(|v| !v.is_empty())
                    .collect();
                if !using.is_empty() {
                    rows.push(("Using".into(), using.join(" · ")));
                }
                for (ix, step) in spawn["context"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    rows.push((format!("Step {}", ix + 1), step_summary(step)));
                }
                rows.push(("Prompt".into(), text(spawn, "prompt")));
            }
            "shell" => {
                rows.push((
                    "Runs".into(),
                    format!("$ {}", text(&action["shell"], "command")),
                ));
                let cwd = text(&action["shell"], "cwd");
                if !cwd.is_empty() {
                    rows.push(("In".into(), cwd));
                }
            }
            "call" => {
                rows.push(("Calls".into(), text(&action["call"], "method")));
                let params = &action["call"]["params"];
                if !params.is_null() {
                    rows.push((
                        "Params".into(),
                        serde_json::to_string_pretty(params).unwrap_or_default(),
                    ));
                }
            }
            _ => {}
        }
        rows.push(("Access".to_owned(), self.access.words()));
        // `call` actions run inline only; the others may go to the queue.
        if action["kind"] != "call" {
            rows.push(("Host".to_owned(), self.host_label()));
        }
        rows
    }
}

/// The provider a spawn action starts: Claude when it names none.
fn spawn_provider(spawn: &Value) -> Provider {
    match spawn["provider"].as_str().map(str::trim) {
        None | Some("") => Provider::Claude,
        Some(name) => Provider::from(name),
    }
}

/// `jobs.list`, proposals first (they are waiting on the user), otherwise in
/// the hub's order.
pub fn parse_list(value: &Value) -> Vec<Job> {
    let mut jobs: Vec<Job> = value["jobs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Job::parse)
        .collect();
    jobs.sort_by_key(|job| !job.proposal());
    jobs
}

/// `jobs.history`, newest first as the hub keeps it.
pub fn parse_runs(value: &Value) -> Vec<Run> {
    value["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Run::parse)
        .collect()
}

pub fn trigger_summary(trigger: &Value) -> String {
    match trigger["kind"].as_str().unwrap_or("") {
        "interval" => {
            let minutes = trigger["everyMinutes"].as_i64().unwrap_or(0);
            if minutes > 0 && minutes % 60 == 0 {
                format!("every {}h", minutes / 60)
            } else {
                format!("every {minutes}m")
            }
        }
        "daily" => {
            let at = trigger["at"].as_str().unwrap_or("?");
            let days: Vec<&str> = trigger["days"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| DAYS.get(d.as_u64()? as usize).copied())
                .collect();
            if days.is_empty() {
                format!("daily {at}")
            } else {
                format!("daily {at} · {}", days.join(" "))
            }
        }
        "once" => match trigger["once"].as_str() {
            Some(at) => format!("once, {at}"),
            None => "once".into(),
        },
        "manual" => "manual".into(),
        "event" => match event_words(trigger) {
            Some(words) => format!("when {words}"),
            None => format!("on {}", trigger["event"].as_str().unwrap_or("an event")),
        },
        other => other.to_owned(),
    }
}

/// What an event trigger waits for, after "when".
fn event_words(trigger: &Value) -> Option<&'static str> {
    Some(match trigger["event"].as_str()? {
        "pull-request-opened" => "a pull request is opened",
        "checks-failed" => "checks fail on your pull request",
        "ticket-assigned" => "a ticket is assigned to you",
        "session-finished" => "a session in this project finishes",
        _ => return None,
    })
}

pub fn action_summary(action: &Value) -> String {
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or("?").to_owned();
    match action["kind"].as_str().unwrap_or("") {
        "spawn" => {
            let steps = action["spawn"]["context"].as_array().map_or(0, Vec::len);
            let pre = match steps {
                0 => String::new(),
                1 => "1 step → ".into(),
                n => format!("{n} steps → "),
            };
            format!("{pre}session in {}", text(&action["spawn"], "cwd"))
        }
        "call" => format!("call {}", text(&action["call"], "method")),
        "shell" => format!("$ {}", text(&action["shell"], "command")),
        other => other.to_owned(),
    }
}

fn step_summary(step: &Value) -> String {
    let run = if step["kind"] == "call" {
        format!("call {}", step["call"]["method"].as_str().unwrap_or("?"))
    } else {
        format!("$ {}", step["shell"]["command"].as_str().unwrap_or("?"))
    };
    let pattern = step["skipUnlessMatch"].as_str().unwrap_or("");
    let guards: Vec<String> = [
        (step["skipIfEmpty"] == true).then(|| "skip if empty".to_owned()),
        (!pattern.is_empty()).then(|| format!("skip unless /{pattern}/")),
        (step["ignoreExitCode"] == true).then(|| "exit code ignored".to_owned()),
    ]
    .into_iter()
    .flatten()
    .collect();
    if guards.is_empty() {
        run
    } else {
        format!("{run}  ({})", guards.join(", "))
    }
}

/// `"in 5m"`, `"in 3h"`, `"due now"` for a time at or after `now` (ms).
pub fn until(at: i64, now: i64) -> String {
    let minutes = (at - now) / 60_000;
    match minutes {
        ..1 => "due now".into(),
        1..=59 => format!("in {minutes}m"),
        _ if minutes < 24 * 60 => format!("in {}h", (minutes + 30) / 60),
        _ => format!("in {}d", (minutes + 12 * 60) / (24 * 60)),
    }
}

/// A run's local time of day: `"07:00"`, or `"7:00 AM"` on a 12-hour clock.
pub fn clock(at: i64, twelve_hour: bool) -> String {
    DateTime::<Utc>::from_timestamp_millis(at)
        .map(|t| {
            t.with_timezone(&Local)
                .format(if twelve_hour { "%-I:%M %p" } else { "%H:%M" })
                .to_string()
        })
        .unwrap_or_default()
}

/// `"just now"`, `"5m ago"`, `"3h ago"` for a time at or before `now` (ms).
pub fn since(at: i64, now: i64) -> String {
    let minutes = (now - at) / 60_000;
    match minutes {
        ..1 => "just now".into(),
        1..=59 => format!("{minutes}m ago"),
        _ if minutes < 24 * 60 => format!("{}h ago", (minutes + 30) / 60),
        _ => format!("{}d ago", (minutes + 12 * 60) / (24 * 60)),
    }
}

/// A job's trigger in plain words: "Every 4 hours", "Weekdays at 7:00 AM".
/// `None` for a kind this client does not know, which then reads as the
/// hub's own summary.
pub fn schedule_label(trigger: &Value, twelve_hour: bool) -> Option<String> {
    let time = |at: &str| -> String {
        match chrono::NaiveTime::parse_from_str(at, "%H:%M") {
            Ok(t) if twelve_hour => t.format("%-I:%M %p").to_string(),
            Ok(t) => t.format("%H:%M").to_string(),
            Err(_) => at.to_owned(),
        }
    };
    Some(match trigger["kind"].as_str()? {
        "event" => format!("When {}", event_words(trigger)?),
        "interval" => match trigger["everyMinutes"].as_i64()? {
            1 => "Every minute".into(),
            60 => "Every hour".into(),
            1440 => "Every day".into(),
            m if m > 0 && m % 1440 == 0 => format!("Every {} days", m / 1440),
            m if m > 0 && m % 60 == 0 => format!("Every {} hours", m / 60),
            m => format!("Every {m} minutes"),
        },
        "daily" => {
            let at = time(trigger["at"].as_str()?);
            let mut days: Vec<u64> = trigger["days"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d.as_u64().filter(|d| *d < 7))
                .collect();
            days.sort_unstable();
            days.dedup();
            const NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
            const PLURAL: [&str; 7] = [
                "Sundays",
                "Mondays",
                "Tuesdays",
                "Wednesdays",
                "Thursdays",
                "Fridays",
                "Saturdays",
            ];
            match days.as_slice() {
                [] | [0, 1, 2, 3, 4, 5, 6] => format!("Every day at {at}"),
                [1, 2, 3, 4, 5] => format!("Weekdays at {at}"),
                [0, 6] => format!("Weekends at {at}"),
                [day] => format!("{} at {at}", PLURAL[*day as usize]),
                days => format!(
                    "{} at {at}",
                    days.iter()
                        .map(|d| NAMES[*d as usize])
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        }
        "once" => {
            let at = trigger["once"].as_str()?;
            match chrono::DateTime::parse_from_rfc3339(at) {
                Ok(t) => t
                    .with_timezone(&chrono::Local)
                    .format(if twelve_hour {
                        "Once, %a %b %-d at %-I:%M %p"
                    } else {
                        "Once, %a %b %-d at %H:%M"
                    })
                    .to_string(),
                Err(_) => format!("Once, {at}"),
            }
        }
        "manual" => "Only when run by hand".into(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed() -> Value {
        json!({"jobs":[
            {"id":"a","name":"Nightly tests","enabled":true,"createdAt":1,"updatedAt":2,
             "trigger":{"kind":"daily","at":"07:00","days":[1,2,3,4,5]},
             "action":{"kind":"spawn","spawn":{"cwd":"/work/api","prompt":"Triage:\n{{output}}",
                "provider":"claude","context":[{"kind":"shell","shell":{"command":"make test"},
                "ignoreExitCode":true,"skipUnlessMatch":"FAIL"}]}},
             "futureField":{"kept":true},
             "nextRunAt":5_000_000,"running":true,
             "lastRun":{"jobId":"a","startedAt":1000,"finishedAt":6000,"status":"skipped","detail":"no match"}},
            {"id":"p","name":"Nightly tests","enabled":false,"proposedBy":"helper","replaces":"a",
             "trigger":{"kind":"interval","everyMinutes":120},
             "action":{"kind":"shell","shell":{"command":"make test","cwd":"/work/api"}}},
            {"id":"","name":"no id is not a row"}
        ]})
    }

    #[test]
    fn an_event_reads_as_words() {
        let on = |event: &str| json!({"kind":"event","event":event});
        let known = on("checks-failed");
        let plain = "When checks fail on your pull request";
        assert_eq!(schedule_label(&known, true).as_deref(), Some(plain));
        assert_eq!(
            trigger_summary(&known),
            "when checks fail on your pull request"
        );
        // One a newer hub has.
        assert_eq!(schedule_label(&on("pushed"), true), None);
        assert_eq!(trigger_summary(&on("pushed")), "on pushed");
    }

    #[test]
    fn list_puts_proposals_first_and_keeps_the_spec_without_live_fields() {
        let jobs = parse_list(&listed());
        assert_eq!(jobs.len(), 2);
        let (change, job) = (&jobs[0], &jobs[1]);
        assert!(change.proposal() && change.change());
        assert!(!job.proposal());
        assert_eq!(job.next_run_at, Some(5_000_000));
        assert!(job.running);
        let run = job.last_run.as_ref().unwrap();
        assert_eq!((run.label(), run.duration().as_str()), ("skipped", "5s"));
        for field in LIVE_FIELDS {
            assert!(job.spec.get(field).is_none(), "{field} is not spec");
        }
        assert_eq!(job.spec["futureField"], json!({"kept":true}));
    }

    #[test]
    fn writes_are_whole_specs_with_one_change() {
        let jobs = parse_list(&listed());
        let approval = jobs[0].approval();
        assert!(approval.get("proposedBy").is_none());
        assert_eq!(approval["enabled"], true);
        assert_eq!(
            approval["replaces"], "a",
            "the hub applies it to the target"
        );
        assert_eq!(approval["id"], "p");
        let paused = jobs[1].with_enabled(false);
        assert_eq!(paused["enabled"], false);
        assert_eq!(paused["futureField"], json!({"kept":true}));
        assert!(paused.get("nextRunAt").is_none());
    }

    /// Every job says what it may do without the user. An older hub that
    /// reports no access is read from the spec.
    #[test]
    fn access_is_always_said_in_words() {
        let job = |value: Value| Job::parse(&value).unwrap();
        let spawn = |provider: &str, mode: Value, access: Value| {
            job(
                json!({"id":"j","name":"J","proposedBy":"helper","trigger":{"kind":"manual"},
                "access":access,
                "action":{"kind":"spawn","spawn":{"cwd":"/w","prompt":"p",
                    "provider":provider,"permissionMode":mode}}}),
            )
        };
        let words = |job: &Job| {
            let rows = job.details();
            let row = rows.into_iter().find(|(label, _)| label == "Access");
            row.expect("an Access row").1
        };
        let none = Value::Null;
        for ask in [
            spawn("", none.clone(), none.clone()),
            spawn("claude", json!("default"), none.clone()),
            // Codex ignores a job's mode, so it asks.
            spawn("codex", json!("bypassPermissions"), none.clone()),
        ] {
            assert_eq!(ask.access, Access::Session(Permission::Ask));
            assert!(words(&ask).contains("will wait for you"), "{}", words(&ask));
            assert!(!ask.access.full());
        }
        let full = spawn("claude", json!("bypassPermissions"), none.clone());
        assert!(full.access.full() && words(&full).starts_with("Full access"));
        assert!(!words(&full).contains("wait"));
        // The hub's word wins: a setting makes an ordinary job full access.
        let setting = json!({"mode":"bypassPermissions","source":"setting"});
        let set = spawn("claude", none.clone(), setting);
        assert!(set.access.full() && words(&set).contains("settings"));
        assert!(
            set.access_choices(&[]).is_empty(),
            "a mode would change nothing"
        );
        assert!(
            set.approval().get("access").is_none(),
            "not part of the spec"
        );
        assert!(words(&spawn("claude", json!("dontAsk"), none)).contains("dontAsk"));
        let shell = job(json!({"id":"s","action":{"kind":"shell","shell":{"command":"true"}}}));
        assert_eq!(words(&shell), "Runs as you, without asking");
    }

    #[test]
    fn the_user_picks_the_access_a_proposal_is_approved_with() {
        let proposal = |provider: &str, by: &str| {
            Job::parse(
                &json!({"id":"j","name":"J","proposedBy":"helper","createdBy":by,
                "trigger":{"kind":"manual"},
                "action":{"kind":"spawn","spawn":{"cwd":"/w","prompt":"p","provider":provider}}}),
            )
            .unwrap()
        };
        let mine = proposal("claude", "");
        assert_eq!(
            mine.access_choices(&[]),
            Permission::choices(&Provider::Claude)
        );
        let picked = mine.with_access(Permission::AcceptEdits);
        assert_eq!(picked.access, Access::Session(Permission::AcceptEdits));
        let approval = picked.approval();
        assert_eq!(approval["action"]["spawn"]["permissionMode"], "acceptEdits");
        assert_eq!(approval["action"]["spawn"]["prompt"], "p");
        assert_eq!(approval["enabled"], true);
        // The assistant's jobs never skip approvals.
        assert_eq!(
            proposal("claude", "lookout").access_choices(&[]),
            [Permission::Ask, Permission::AcceptEdits, Permission::Plan]
        );
    }

    #[test]
    fn a_codex_job_takes_the_sandboxed_levels_and_never_full_access() {
        use Permission::{Ask, ReadOnly, Workspace};
        let levels = ["read-only", "workspace", "ask", "yolo"].map(String::from);
        let proposal = |mode: Value, access: Value| {
            Job::parse(
                &json!({"id":"j","name":"J","proposedBy":"helper","trigger":{"kind":"manual"},
                "access":access,
                "action":{"kind":"spawn","spawn":{"cwd":"/w","prompt":"p","provider":"codex",
                    "permissionMode":mode}}}),
            )
            .unwrap()
        };
        let asks = proposal(Value::Null, json!({"mode":"default","source":"job"}));
        assert!(asks.access_choices(&[]).is_empty(), "an older hub");
        assert_eq!(asks.access_choices(&levels), [ReadOnly, Workspace, Ask]);
        let picked = asks.with_access(Workspace);
        assert_eq!(
            picked.approval()["action"]["spawn"]["permissionMode"],
            "workspace"
        );
        assert_eq!(
            asks.with_access(Ask).approval()["action"]["spawn"]["permissionMode"],
            "default"
        );
        for (mode, access, words) in [
            ("read-only", ReadOnly, "Reads files"),
            ("workspace", Workspace, "Never asks"),
            // From a newer release: the least access.
            ("network", ReadOnly, "Reads files"),
        ] {
            let job = proposal(json!(mode), json!({"mode":mode,"source":"job"}));
            assert_eq!(job.access, Access::Session(access));
            assert!(!job.access.full());
            assert!(job.access.words().starts_with(words));
            // Asking could turn into full access through a setting.
            assert_eq!(job.access_choices(&levels), [ReadOnly, Workspace]);
        }
        // An older hub says nothing of access and starts the job asking.
        assert_eq!(
            proposal(json!("workspace"), Value::Null).access,
            Access::Session(Ask)
        );
    }

    #[test]
    fn host_and_priority_survive_every_write() {
        let mut listed = listed();
        listed["jobs"][0]["host"] = json!("gpu-box");
        listed["jobs"][0]["priority"] = json!(3);
        listed["jobs"][1]["host"] = json!("any");
        listed["jobs"][1]["priority"] = json!(-1);
        let jobs = parse_list(&listed);
        let (proposal, job) = (&jobs[0], &jobs[1]);
        assert_eq!((job.host(), job.priority()), ("gpu-box", 3));
        assert_eq!(job.host_label(), "queue · gpu-box · priority 3");
        assert_eq!(proposal.host_label(), "queue · best fit · priority -1");
        for write in [
            job.with_enabled(false),
            job.with_enabled(true),
            proposal.approval(),
        ] {
            let host = write["host"].as_str().unwrap();
            assert!(host == "gpu-box" || host == "any", "{write}");
            assert!(write["priority"].is_i64(), "{write}");
        }
        assert_eq!(job.with_enabled(false)["priority"], 3);
        assert_eq!(proposal.approval()["host"], "any");
        assert_eq!(proposal.approval()["priority"], -1);
        let details = job.details();
        assert!(details.contains(&("Host".into(), "queue · gpu-box · priority 3".into())));

        // No host: inline, as every job ran before the queue.
        let plain = parse_list(&super::tests::listed()).remove(1);
        assert_eq!((plain.host(), plain.priority()), ("", 0));
        assert_eq!(plain.host_label(), "inline");
        assert!(plain.with_enabled(false).get("host").is_none());
    }

    #[test]
    fn summaries_and_details_read_like_the_desktop() {
        let jobs = parse_list(&listed());
        let job = &jobs[1];
        assert_eq!(job.trigger_summary(), "daily 07:00 · Mon Tue Wed Thu Fri");
        assert_eq!(job.action_summary(), "1 step → session in /work/api");
        assert_eq!(jobs[0].trigger_summary(), "every 2h");
        assert_eq!(jobs[0].action_summary(), "$ make test");
        let details = job.details();
        let get = |label: &str| {
            details
                .iter()
                .find(|(l, _)| l == label)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("Session in"), Some("/work/api"));
        assert_eq!(get("Using"), Some("claude"));
        assert_eq!(
            get("Step 1"),
            Some("$ make test  (skip unless /FAIL/, exit code ignored)")
        );
        assert_eq!(get("Prompt"), Some("Triage:\n{{output}}"));
        assert_eq!(jobs[0].details()[2], ("Runs".into(), "$ make test".into()));
        assert_eq!(trigger_summary(&json!({"kind":"manual"})), "manual");
        assert_eq!(
            trigger_summary(&json!({"kind":"interval","everyMinutes":45})),
            "every 45m"
        );
        assert_eq!(
            action_summary(&json!({"kind":"call","call":{"method":"x.y"}})),
            "call x.y"
        );
    }

    #[test]
    fn history_and_relative_times() {
        let runs = parse_runs(&json!({"runs":[
            {"startedAt":10,"finishedAt":130_010,"status":"error","detail":"boom"},
            {"status":"ok"}
        ]}));
        assert_eq!(runs.len(), 1);
        assert_eq!(
            (runs[0].label(), runs[0].duration().as_str()),
            ("failed", "2m 10s")
        );
        let min = 60_000;
        assert_eq!(until(0, 0), "due now");
        assert_eq!(until(5 * min, 0), "in 5m");
        assert_eq!(until(150 * min, 0), "in 3h");
        assert_eq!(until(3 * 24 * 60 * min, 0), "in 3d");
        assert_eq!(since(0, 30_000), "just now");
        assert_eq!(since(0, 90 * min), "2h ago");
    }

    #[test]
    fn a_job_can_work_in_a_worktree_of_its_own() {
        let list = |action: Value| {
            parse_list(
                &json!({"jobs":[{"id":"a","name":"A","trigger":{"kind":"manual"},
                "action":action,"future":1}]}),
            )
            .remove(0)
        };
        let job = list(json!({"kind":"spawn","spawn":{"cwd":"/w","prompt":"p"}}));
        assert!(job.starts_session() && !job.worktree());
        let on = job.with_worktree(true);
        assert!(on.worktree());
        assert!(on.details().iter().any(|(label, _)| label == "Worktree"));
        assert_eq!(on.spec["action"]["spawn"]["worktree"], true);
        assert_eq!(on.spec["future"], 1, "the rest of the spec is kept");
        assert!(!on.with_worktree(false).worktree());

        let shell = list(json!({"kind":"shell","shell":{"command":"true"}}));
        assert!(!shell.starts_session());
        assert_eq!(shell.with_worktree(true).spec, shell.spec);
    }

    #[test]
    fn runs_across_jobs_summarize_and_group_by_day() {
        let runs = parse_runs(&json!({"runs":[
            {"jobId":"tests","startedAt":10,"status":"error","detail":"\n  FAIL cart\nmore"},
            {"jobId":"wake","startedAt":5,"status":"ok","detail":"spawned s-1"},
            {"startedAt":1,"status":"ok","detail":"spawned two words"}
        ]}));
        assert_eq!(runs[0].job_id, "tests");
        assert_eq!(runs[0].summary(), "FAIL cart");
        assert_eq!(runs[0].spawned(), None);
        assert_eq!(runs[1].spawned(), Some("s-1"));
        assert_eq!(runs[2].job_id, "");
        assert_eq!(runs[2].spawned(), None);

        let now = Utc::now().timestamp_millis();
        assert_eq!(clock(now, false).len(), 5);
        assert!(clock(now, true).ends_with('M'));
    }
}
