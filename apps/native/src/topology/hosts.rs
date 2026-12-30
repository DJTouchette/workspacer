//! Hosts and their work queues, as the native Hosts view and the launch host
//! picker show them (`docs/host-work-queue.md`).
//!
//! Every reply is parsed leniently: a field the hub leaves out or sends as
//! `null` is *unknown*, which renders as "—" and never as zero, because a
//! zero pressure or zero free memory would read as a fact. A hub that
//! predates the queue answers its methods with "no provider for …" (or
//! "unknown method"); that is a state of its own ([`Support::Unsupported`]),
//! not an error to retry.
//!
//! Live updates arrive as `hosts.resources` and `queue.changed` events. They
//! are folded into [`Live`], an overlay over the last snapshot: a resource
//! sample replaces an older one, and an item replaces the listed one unless
//! the list already shows it in a later state (queued → running → finished).
use crate::kernel::{Provider, events};
use crate::launch::LaunchProvider;
use crate::workspace::project_links::{Directory, Suggestion, Via};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The local hub, wherever a host is keyed by name.
pub const LOCAL: &str = "local";
/// Items a host's overlay keeps from events between snapshots.
const MAX_LIVE_ITEMS: usize = 256;
/// Finished items a card lists under its queued and running ones.
pub const FINISHED_SHOWN: usize = 4;
/// Shown for any unknown value.
pub const UNKNOWN: &str = "—";
/// How much of the past a card's graphs show, as the hub keeps it.
pub const HISTORY_MS: i64 = 10 * 60_000;
/// Two readings further apart than this are not joined: the hub samples
/// every 5 s and its events come every 15 s.
pub const HISTORY_GAP_MS: i64 = 40_000;
const HISTORY_POINTS: usize = 240;

/// Whether an error says the hub does not offer the method at all.
pub fn unsupported(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("no provider for")
        || lower.contains("unknown method")
        || lower.contains("method not found")
        || lower.contains("not offered")
}

fn num(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| v.is_finite())
}

fn int(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| num(value).map(|v| v.round() as i64))
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or("").trim().to_owned()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `"23%"`, `"—"`.
pub fn pct(value: Option<f64>) -> String {
    match value {
        Some(v) => format!("{}%", v.round() as i64),
        None => UNKNOWN.into(),
    }
}

/// `"700 MB"`, `"12.0 GB"`, `"1.2 TB"`, or `"—"`.
pub fn megabytes(mb: Option<f64>) -> String {
    match mb {
        None => UNKNOWN.into(),
        Some(mb) if mb < 1024. => format!("{} MB", mb.round() as i64),
        Some(mb) if mb < 1024. * 1024. => format!("{:.1} GB", mb / 1024.),
        Some(mb) => format!("{:.1} TB", mb / (1024. * 1024.)),
    }
}

/// A hub's reason as a sentence shows it: `"CPU use 96% ≥ 90% over a
/// minute"` for `"cpu use 96% >= 90% over a minute"`.
pub fn readable(reason: &str) -> String {
    let text = reason.replace(">=", "≥").replace("<=", "≤");
    match text.strip_prefix("cpu ") {
        Some(rest) => format!("CPU {rest}"),
        None => text,
    }
}

/// Memory as hardware is described: `"32 GB"`, `"768 MB"`.
fn capacity(mb: f64) -> String {
    if mb < 1024. {
        megabytes(Some(mb))
    } else {
        format!("{} GB", (mb / 1024.).round() as i64)
    }
}

fn plural(n: u64, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// `"AMD Ryzen 7 7840U"` out of `"AMD Ryzen(TM) 7 7840U w/ Radeon 780M"`,
/// `"Intel Xeon"` out of `"Intel(R) Xeon(R) CPU @ 2.80GHz"`.
fn tidy_cpu(model: &str) -> String {
    let mut name = model
        .replace("(R)", " ")
        .replace("(TM)", " ")
        .replace("(r)", " ")
        .replace("(tm)", " ");
    for cut in [" @", " w/", " with "] {
        if let Some(at) = name.find(cut) {
            name.truncate(at);
        }
    }
    name.split_whitespace()
        .filter(|word| *word != "CPU" && *word != "Processor" && !word.contains("-Core"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `"up 3d 4h"`, `"up 5h"`, `"up 12m"`.
fn uptime(seconds: i64) -> String {
    let minutes = seconds / 60;
    let (days, hours) = (minutes / 1440, minutes / 60 % 24);
    match (days, hours) {
        (0, 0) => format!("up {minutes}m"),
        (0, h) => format!("up {h}h"),
        (d, 0) => format!("up {d}d"),
        (d, h) => format!("up {d}d {h}h"),
    }
}

/// How a metric stands against what makes a machine hold work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    #[default]
    Normal,
    /// Getting full; work still starts.
    High,
    /// Past its limit, and why the machine holds work.
    Over,
}

/// One reading of a machine's graphs; `None` is unknown and leaves a gap.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub at: i64,
    pub cpu: Option<f64>,
    pub memory: Option<f64>,
}

/// `hosts.resources {history: true}`'s columns, as readings that end at the
/// sample's own time. Empty when the hub sent none.
fn parse_history(value: &Value, sampled_at: Option<i64>) -> Vec<Point> {
    let every = int(&value["everyMs"]).filter(|&ms| ms > 0).unwrap_or(5_000);
    let column = |key: &str| value[key].as_array().map_or(&[][..], Vec::as_slice);
    let (cpu, memory) = (column("cpuPct"), column("memoryPct"));
    let count = cpu.len().max(memory.len());
    let Some(end) = sampled_at else {
        return Vec::new();
    };
    // A shorter column is missing its oldest readings.
    let read = |column: &[Value], ix: usize| {
        (ix + column.len())
            .checked_sub(count)
            .and_then(|ix| num(&column[ix]))
    };
    (count.saturating_sub(HISTORY_POINTS)..count)
        .map(|ix| Point {
            at: end - (count - 1 - ix) as i64 * every,
            cpu: read(cpu, ix),
            memory: read(memory, ix),
        })
        .collect()
}

/// The hub's history with the live readings taken after it, at their own
/// times (an event is three samples after the last), cut to the last ten
/// minutes. Without a history the live readings are the graph.
fn join(history: &[Point], live: &[Point]) -> Vec<Point> {
    let last = history.last().map_or(i64::MIN, |p| p.at);
    let mut points = history.to_vec();
    points.extend(live.iter().filter(|p| p.at > last));
    let from = points.last().map_or(0, |p| p.at) - HISTORY_MS;
    points.retain(|p| p.at >= from);
    points
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gate {
    pub open: bool,
    pub reasons: Vec<String>,
}

/// The machine is short of something, by its hub's word.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Overload {
    /// When it started; what a dismissal of the warning is about.
    pub since: i64,
    pub cpu: bool,
    pub memory: bool,
    /// Memory is free again; the hub waits whether it stays so.
    pub memory_eases: bool,
}

/// One agent and what it uses, its builds and everything else it started
/// included. CPU is a share of the whole machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentUse {
    /// The id its own hub knows it by.
    pub session: String,
    pub cpu_pct: Option<f64>,
    pub memory_mb: Option<f64>,
    pub processes: Option<u64>,
    /// Its heaviest programs and how many of each run.
    pub programs: Vec<(String, u64)>,
}

impl AgentUse {
    fn parse(value: &Value) -> Option<Self> {
        let session = text(value, "sessionId");
        (!session.is_empty()).then(|| Self {
            session,
            cpu_pct: num(&value["cpuPct"]),
            memory_mb: num(&value["memoryMb"]),
            processes: value["processes"].as_u64(),
            programs: value["programs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|program| {
                    let count = program["count"].as_u64().unwrap_or(1);
                    (text(program, "name"), count)
                })
                .filter(|(name, _)| !name.is_empty())
                .collect(),
        })
    }

    /// `"62% CPU · 6.1 GB"`; unknown parts are left out.
    pub fn use_line(&self) -> String {
        [
            self.cpu_pct.map(|v| format!("{} CPU", pct(Some(v)))),
            self.memory_mb.map(|mb| megabytes(Some(mb))),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// `"8 rustc, cargo, claude"`.
    pub fn programs_line(&self) -> String {
        self.programs
            .iter()
            .map(|(name, count)| match count {
                0 | 1 => name.clone(),
                n => format!("{n} {name}"),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// An agent using less than this, in percent of the machine, of both CPU and
/// memory is not what weighs on it.
const WEIGHS: f64 = 5.;
/// Memory use, in percent, that by itself explains an overload.
const MEMORY_FULL: f64 = 90.;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resources {
    /// The hub's own name for itself.
    pub host: String,
    pub sampled_at: Option<i64>,
    pub cpu_model: String,
    pub cores: Option<u64>,
    pub load1: Option<f64>,
    /// The last 5 s.
    pub cpu_pct: Option<f64>,
    /// The mean of the last minute, which the gate reads.
    pub cpu_avg_pct: Option<f64>,
    pub cpu_pressure: Option<f64>,
    pub memory_total_mb: Option<f64>,
    pub memory_available_mb: Option<f64>,
    pub swap_total_mb: Option<f64>,
    pub swap_free_mb: Option<f64>,
    pub memory_pressure: Option<f64>,
    pub io_pressure: Option<f64>,
    pub disk_path: String,
    pub disk_free_mb: Option<f64>,
    pub disk_total_mb: Option<f64>,
    pub os: String,
    pub arch: String,
    pub uptime_sec: Option<i64>,
    /// Every live session on the host, and those mid-turn.
    pub sessions_live: Option<u64>,
    pub sessions_working: Option<u64>,
    /// What all its agents use together, CPU as a share of the machine.
    pub agents_cpu_pct: Option<f64>,
    /// What agents that have ended still make up of the last minute's CPU use.
    pub ended_cpu_pct: Option<f64>,
    pub agents_memory_mb: Option<f64>,
    /// The agents that use most, heaviest first. `None` when unknown.
    pub heaviest: Option<Vec<AgentUse>>,
    pub overload: Option<Overload>,
    pub shell_slots: Option<u64>,
    pub shell_running: Option<u64>,
    pub queued: Option<u64>,
    /// `None` when the hub did not say.
    pub gate: Option<Gate>,
    /// The last ten minutes; empty when not asked for or not sent.
    pub history: Vec<Point>,
}

/// Who uses one thing the machine is short of, in percent of all there is.
struct Part {
    what: &'static str,
    agents: f64,
    /// Agents that have ended: their part of the last minute's CPU use. Memory
    /// is a figure of now.
    ended: f64,
    all: f64,
}

/// `"62% of the CPU and 10% of the memory"`.
fn shares(parts: &[Part], of: fn(&Part) -> f64) -> String {
    let each = { parts.iter() }.map(|part| format!("{} of the {}", pct(Some(of(part))), part.what));
    each.collect::<Vec<_>>().join(" and ")
}

impl Resources {
    /// `None` for anything that is not an object (a peer with no sample).
    pub fn parse(value: &Value) -> Option<Self> {
        if !value.is_object() {
            return None;
        }
        let (cpu, memory, disk, queue) = (
            &value["cpu"],
            &value["memory"],
            &value["disk"],
            &value["queue"],
        );
        let (system, sessions) = (&value["system"], &value["sessions"]);
        let sampled_at = int(&value["sampledAt"]).filter(|&at| at > 0);
        let count = |v: &Value| v.as_u64();
        let gate = &queue["gate"];
        Some(Self {
            host: text(value, "host"),
            sampled_at,
            cpu_model: tidy_cpu(&text(cpu, "model")),
            cores: count(&cpu["cores"]),
            load1: num(&cpu["load1"]),
            cpu_pct: num(&cpu["usagePct"]),
            cpu_avg_pct: num(&cpu["usageAvgPct"]),
            cpu_pressure: num(&cpu["pressureAvg10"]),
            memory_total_mb: num(&memory["totalMb"]),
            memory_available_mb: num(&memory["availableMb"]),
            swap_total_mb: num(&memory["swapTotalMb"]),
            swap_free_mb: num(&memory["swapFreeMb"]),
            memory_pressure: num(&memory["pressureAvg10"]),
            io_pressure: num(&value["io"]["pressureAvg10"]),
            disk_path: text(disk, "path"),
            disk_free_mb: num(&disk["freeMb"]),
            disk_total_mb: num(&disk["totalMb"]),
            os: text(system, "os"),
            arch: text(system, "arch"),
            uptime_sec: int(&system["uptimeSec"]).filter(|&s| s > 0),
            sessions_live: count(&sessions["live"]),
            sessions_working: count(&sessions["working"]),
            agents_cpu_pct: num(&sessions["uses"]["cpuPct"]),
            ended_cpu_pct: num(&sessions["uses"]["endedCpuPct"]),
            agents_memory_mb: num(&sessions["uses"]["memoryMb"]),
            heaviest: sessions["heaviest"]
                .as_array()
                .map(|rows| rows.iter().filter_map(AgentUse::parse).collect()),
            overload: int(&value["overload"]["since"]).map(|since| {
                let causes = strings(&value["overload"]["causes"]);
                let has = |cause: &str| causes.iter().any(|c| c == cause);
                Overload {
                    since,
                    cpu: has("cpu"),
                    memory: has("memory"),
                    memory_eases: value["overload"]["memoryEases"] == true,
                }
            }),
            shell_slots: count(&queue["shellSlots"]),
            shell_running: count(&queue["shellRunning"]),
            queued: count(&queue["queued"]),
            gate: gate["open"].as_bool().map(|open| Gate {
                open,
                reasons: strings(&gate["reasons"]),
            }),
            history: parse_history(&value["history"], sampled_at),
        })
    }

    /// What the machine is: `"Arch Linux x86_64 · AMD Ryzen 7 7840U ·
    /// 8 cores · 31 GB RAM · up 3d 4h"`. Unknown parts are left out.
    pub fn machine_line(&self) -> String {
        let os = format!("{} {}", self.os, self.arch);
        [
            os.trim().to_owned(),
            self.cpu_model.clone(),
            self.cores.map(|n| plural(n, "core")).unwrap_or_default(),
            self.memory_total_mb
                .map(|mb| format!("{} RAM", capacity(mb)))
                .unwrap_or_default(),
            self.uptime_sec.map(uptime).unwrap_or_default(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// `"20% over a minute · load 1.2"`, `"Not measured"`.
    pub fn cpu_line(&self) -> String {
        let line = [
            self.cpu_avg_pct
                .map(|avg| format!("{} over a minute", pct(Some(avg)))),
            self.load1.map(|load| format!("load {load:.1}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        match (line.is_empty(), self.cpu_pct) {
            (false, _) => line,
            (true, Some(_)) => "right now".into(),
            (true, None) => NOT_MEASURED.into(),
        }
    }

    pub fn memory_pct(&self) -> Option<f64> {
        let total = self.memory_total_mb.filter(|&mb| mb > 0.)?;
        Some((100. * (1. - self.memory_available_mb? / total)).clamp(0., 100.))
    }

    /// `"19.1 of 31.1 GB · 1.2 GB swap"`; swap only while some is in use.
    pub fn memory_line(&self) -> String {
        let mut line = match (self.memory_total_mb, self.memory_available_mb) {
            (Some(total), Some(free)) => share(total - free, total),
            (Some(total), None) => format!("{} in total", megabytes(Some(total))),
            (None, Some(free)) => format!("{} free", megabytes(Some(free))),
            (None, None) => return NOT_MEASURED.into(),
        };
        if let Some(swap) = self.swap_used_mb().filter(|&mb| mb >= 100.) {
            line.push_str(&format!(" · {} swap", megabytes(Some(swap))));
        }
        line
    }

    fn swap_used_mb(&self) -> Option<f64> {
        Some((self.swap_total_mb? - self.swap_free_mb?).max(0.))
    }

    pub fn disk_pct(&self) -> Option<f64> {
        let total = self.disk_total_mb.filter(|&mb| mb > 0.)?;
        Some((100. * (1. - self.disk_free_mb? / total)).clamp(0., 100.))
    }

    /// `"78.1 GB free of 488.3 GB"` on the hub's state disk.
    pub fn disk_line(&self) -> String {
        match (self.disk_free_mb, self.disk_total_mb) {
            (None, _) => NOT_MEASURED.into(),
            (free, None) => format!("{} free", megabytes(free)),
            (free, total) => format!("{} free of {}", megabytes(free), megabytes(total)),
        }
    }

    /// Linux's stall shares, `"CPU 3.1% · memory 0.0% · disk 0.4%"`;
    /// `None` where the system has none (macOS, Windows).
    pub fn pressure_line(&self) -> Option<String> {
        let parts: Vec<String> = [
            ("CPU", self.cpu_pressure),
            ("memory", self.memory_pressure),
            ("disk", self.io_pressure),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some(format!("{name} {:.1}%", value?)))
        .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// `"5 agents · 2 working"`, `"No agents"`, `"— agents"`.
    pub fn agents_line(&self) -> String {
        match (self.sessions_live, self.sessions_working) {
            (None, _) => format!("{UNKNOWN} agents"),
            (Some(0), _) => "No agents".into(),
            (Some(live), Some(working)) if working > 0 => {
                format!("{} · {working} working", plural(live, "agent"))
            }
            (Some(live), Some(_)) => format!("{} · none working", plural(live, "agent")),
            (Some(live), None) => plural(live, "agent"),
        }
    }

    /// `"1 of 2 scripts"`: scripts are the one kind of work with a count
    /// limit. `None` while none runs.
    pub fn scripts_line(&self) -> Option<String> {
        let running = self.shell_running.filter(|&n| n > 0)?;
        Some(match self.shell_slots {
            Some(slots) => format!("{running} of {} running", plural(slots, "script")),
            None => format!("{} running", plural(running, "script")),
        })
    }

    /// The agents that weigh on the machine, heaviest first.
    pub fn weighing(&self) -> Vec<&AgentUse> {
        if self.spread() {
            return self.heaviest.iter().flatten().collect();
        }
        self.heavy().collect()
    }

    /// The agents that use much each by itself.
    fn heavy(&self) -> impl Iterator<Item = &AgentUse> {
        self.heaviest.iter().flatten().filter(|agent| {
            agent.cpu_pct.is_some_and(|v| v >= WEIGHS)
                || self.of_memory(agent.memory_mb).is_some_and(|v| v >= WEIGHS)
        })
    }

    /// Many agents fill the machine, and those that use much each are the
    /// smaller part of it.
    fn spread(&self) -> bool {
        let Some(overload) = &self.overload else {
            return false;
        };
        if !overload.cpu && !self.fills_memory() {
            return false;
        }
        // The agents that run now are not most of it.
        if { self.parts() }.is_some_and(|parts| parts.iter().all(|p| p.agents < p.all / 2.)) {
            return false;
        }
        let cpu: f64 = self.heavy().filter_map(|agent| agent.cpu_pct).sum();
        let memory: f64 = self.heavy().filter_map(|agent| agent.memory_mb).sum();
        let small = |heavy: f64, all: Option<f64>| all.is_some_and(|all| heavy < all / 2.);
        self.heavy().next().is_none()
            || overload.cpu && small(cpu, self.agents_cpu_pct)
            || self.fills_memory() && small(memory, self.agents_memory_mb)
    }

    /// Memory as a share of the machine's.
    fn of_memory(&self, mb: Option<f64>) -> Option<f64> {
        Some(100. * mb? / self.memory_total_mb.filter(|total| *total > 0.)?)
    }

    /// What the machine is short of: `"CPU 97% over a minute · memory 95%
    /// used"`.
    pub fn overload_line(&self) -> String {
        let overload = self.overload.clone().unwrap_or_default();
        [
            overload.cpu.then(|| match self.cpu_avg_pct {
                Some(avg) => format!("CPU {} over a minute", pct(Some(avg))),
                None => "CPU busy".into(),
            }),
            overload.memory.then(|| match self.memory_pct() {
                Some(used) if overload.memory_eases => {
                    format!("memory back to {} used", pct(Some(used)))
                }
                // The system can be short of it with some still free.
                Some(used) if used < MEMORY_FULL => "memory under pressure".into(),
                Some(used) => format!("memory {} used", pct(Some(used))),
                None => "memory short".into(),
            }),
            (!overload.cpu && !overload.memory).then(|| "short of resources".into()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// Whether who uses the memory explains that it is short: not once it is
    /// free again, nor while the system only stalls with some still free.
    fn fills_memory(&self) -> bool {
        { self.overload.as_ref() }.is_some_and(|o| o.memory && !o.memory_eases)
            && self.memory_pct().is_none_or(|used| used >= MEMORY_FULL)
    }

    /// Who uses each thing the machine is short of now. `None` when not all is
    /// known, or it no longer is.
    fn parts(&self) -> Option<Vec<Part>> {
        let overload = self.overload.as_ref()?;
        self.heaviest.as_ref()?;
        let mut parts = Vec::new();
        if overload.cpu {
            parts.push(Part {
                what: "CPU",
                agents: self.agents_cpu_pct?,
                // Older hubs do not say.
                ended: self.ended_cpu_pct.unwrap_or(0.),
                all: self.cpu_avg_pct?,
            });
        }
        if self.fills_memory() {
            parts.push(Part {
                what: "memory",
                agents: self.of_memory(self.agents_memory_mb)?,
                ended: 0.,
                all: self.memory_pct()?,
            });
        }
        (!parts.is_empty()).then_some(parts)
    }

    /// Said when what filled the machine is gone, as after a stop, and the
    /// warning is only not over yet.
    pub fn over_line(&self) -> Option<String> {
        let overload = self.overload.as_ref()?;
        if !overload.cpu && overload.memory_eases {
            return Some("Memory is free again. This goes away once it stays that way.".into());
        }
        let parts = self.parts()?;
        { parts.iter() }.all(|p| p.ended >= p.all / 2.).then(|| {
            "The agents that used most of it have ended. This goes away once use stays low.".into()
        })
    }

    /// Said when stopping agents would not help much: all that the machine
    /// is short of is mostly used by something else. `None` when it is
    /// agents, also ones that have ended, or not known.
    pub fn elsewhere_line(&self) -> Option<String> {
        let parts = self.parts()?;
        { parts.iter() }
            .all(|p| p.agents + p.ended < p.all / 2.)
            .then(|| {
                // Windows does not count a process that ended between two
                // readings, such as a compiler's.
                let rest = if self.os.contains("Windows") {
                    "something else, or programs too short-lived to count"
                } else {
                    "something else on this machine"
                };
                let agents = shares(&parts, |p| p.agents);
                if let Some(cpu) = parts.iter().find(|p| p.ended >= 1.) {
                    let ended = shares(std::slice::from_ref(cpu), |p| p.ended);
                    return format!(
                        "Agents use {agents}, and ones that just ended used {ended}. The rest is {rest}."
                    );
                }
                format!("Agents use {agents}. The rest is {rest}.")
            })
    }

    /// Said when it is agents, but no one of them stands out.
    pub fn together_line(&self) -> Option<String> {
        let parts = self.parts()?;
        let listed = self.heaviest.as_ref()?;
        (self.spread() && !listed.is_empty()).then(|| {
            format!(
                "Many agents share it. Together they use {}.",
                shares(&parts, |p| p.agents)
            )
        })
    }

    /// `"3 queued"`, `"Nothing queued"`, `"— queued"`.
    pub fn queued_line(&self) -> String {
        match self.queued {
            Some(0) => "Nothing queued".into(),
            Some(n) => format!("{n} queued"),
            None => format!("{UNKNOWN} queued"),
        }
    }

    /// The load in one line, for a picker: `"12% CPU · 18.2 GB free ·
    /// accepting work"`. Unknown parts are left out.
    pub fn load_line(&self) -> String {
        let parts: Vec<String> = [
            self.cpu_pct.map(|v| format!("{} CPU", pct(Some(v)))),
            self.memory_available_mb
                .map(|mb| format!("{} free", megabytes(Some(mb)))),
            self.gate
                .as_ref()
                .map(|_| self.state_label().to_lowercase()),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            "load unknown".into()
        } else {
            parts.join(" · ")
        }
    }

    /// `"Accepting work"`, `"Holding work"`, `"State unknown"`.
    pub fn state_label(&self) -> &'static str {
        match &self.gate {
            Some(g) if g.open => "Accepting work",
            Some(_) => "Holding work",
            None => "State unknown",
        }
    }

    /// Whether the hub says it holds new work.
    pub fn holding(&self) -> bool {
        self.gate.as_ref().is_some_and(|g| !g.open)
    }

    /// Cores not in use, by the last minute's mean when known.
    pub fn idle_cores(&self) -> Option<f64> {
        let busy = self.cpu_avg_pct.or(self.cpu_pct)?;
        Some(self.cores? as f64 * (1. - busy.clamp(0., 100.) / 100.))
    }

    pub fn cpu_level(&self, limits: Option<&QueueLimits>) -> Level {
        let max = limit(limits, "maxCpuUsage");
        let busy = self.cpu_avg_pct.or(self.cpu_pct);
        self.level(
            (max < 100. && busy.is_some_and(|v| v >= max))
                || self
                    .cpu_pressure
                    .is_some_and(|v| v >= limit(limits, "maxCpuPressure")),
            busy.is_some_and(|v| v >= 80.),
        )
    }

    pub fn memory_level(&self, limits: Option<&QueueLimits>) -> Level {
        self.level(
            self.memory_available_mb
                .is_some_and(|mb| mb < limit(limits, "minAvailableMemoryMb"))
                || self
                    .memory_pressure
                    .is_some_and(|v| v >= limit(limits, "maxMemoryPressure")),
            self.memory_pct().is_some_and(|v| v >= 85.),
        )
    }

    pub fn disk_level(&self, limits: Option<&QueueLimits>) -> Level {
        self.level(
            self.disk_free_mb
                .is_some_and(|mb| mb < limit(limits, "minFreeDiskMb")),
            self.disk_pct().is_some_and(|v| v >= 90.),
        )
    }

    /// A peer's own limits are not known here, so nothing is over one while
    /// the machine says it accepts work.
    fn level(&self, over: bool, high: bool) -> Level {
        match (over, high) {
            (true, _) if self.holding() => Level::Over,
            (false, false) => Level::Normal,
            _ => Level::High,
        }
    }

    fn point(&self) -> Option<Point> {
        Some(Point {
            at: self.sampled_at?,
            cpu: self.cpu_pct,
            memory: self.memory_pct(),
        })
    }

    pub fn gate_reasons(&self) -> &[String] {
        self.gate.as_ref().map_or(&[], |g| &g.reasons)
    }
}

const NOT_MEASURED: &str = "Not measured";

/// `"19.1 of 31.1 GB"`; both units when they differ.
fn share(used: f64, total: f64) -> String {
    let (used, total) = (megabytes(Some(used)), megabytes(Some(total)));
    match (used.split_once(' '), total.split_once(' ')) {
        (Some((n, a)), Some((_, b))) if a == b => format!("{n} of {total}"),
        _ => format!("{used} of {total}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
    Unknown,
    /// A state this client does not know; shown as the hub spelled it.
    Other(String),
}

impl State {
    fn parse(value: &str) -> Self {
        match value {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "cancelled" | "canceled" => Self::Cancelled,
            "unknown" => Self::Unknown,
            other => Self::Other(other.to_owned()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Unknown => "outcome unknown",
            Self::Other(other) => other,
        }
    }

    /// Queued, then running, then any finished state: an item only moves
    /// forward, so the later state of two copies is the newer one.
    pub fn rank(&self) -> u8 {
        match self {
            Self::Queued => 0,
            Self::Running => 1,
            _ => 2,
        }
    }

    pub fn finished(&self) -> bool {
        self.rank() == 2
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    /// `spawn` or `shell`.
    pub kind: String,
    pub label: String,
    pub priority: i64,
    pub state: State,
    /// `job`, `prompt`, `agent` or `remote`.
    pub source: String,
    pub origin: String,
    pub job_id: String,
    pub enqueued_at: Option<i64>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub session_id: String,
    pub exit_code: Option<i64>,
    pub detail: String,
    pub wait_reason: String,
    pub provider: String,
    pub cwd: String,
    /// The submitter's own folder when the hub translated it to this
    /// host's path (`source.originCwd`).
    pub origin_cwd: String,
    pub prompt: String,
    pub command: String,
}

impl Item {
    pub fn parse(value: &Value) -> Option<Self> {
        let id = text(value, "id");
        if id.is_empty() {
            return None;
        }
        let at = |key: &str| int(&value[key]).filter(|&at| at > 0);
        let (spawn, shell, source) = (&value["spawn"], &value["shell"], &value["source"]);
        let kind = match text(value, "kind") {
            kind if !kind.is_empty() => kind,
            _ if shell.is_object() => "shell".into(),
            _ => "spawn".into(),
        };
        let cwd = if kind == "shell" {
            text(shell, "cwd")
        } else {
            text(spawn, "cwd")
        };
        Some(Self {
            id,
            kind,
            label: text(value, "label"),
            priority: int(&value["priority"]).unwrap_or(0),
            state: State::parse(value["state"].as_str().unwrap_or("")),
            source: text(source, "kind"),
            origin: text(source, "origin"),
            job_id: text(source, "jobId"),
            enqueued_at: at("enqueuedAt"),
            started_at: at("startedAt"),
            finished_at: at("finishedAt"),
            session_id: text(value, "sessionId"),
            exit_code: value["exitCode"].as_i64(),
            detail: text(value, "detail"),
            wait_reason: text(value, "waitReason"),
            provider: text(spawn, "provider"),
            origin_cwd: text(source, "originCwd"),
            cwd,
            prompt: text(spawn, "prompt"),
            command: text(shell, "command"),
        })
    }

    /// The label, else the first line of the prompt or the command.
    pub fn title(&self) -> String {
        if !self.label.is_empty() {
            return self.label.clone();
        }
        let first = |s: &str| {
            s.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_owned)
        };
        if self.kind == "shell" {
            first(&self.command)
                .map(|c| format!("$ {c}"))
                .unwrap_or_else(|| "shell".into())
        } else {
            first(&self.prompt).unwrap_or_else(|| match self.provider.as_str() {
                "" => "Session".into(),
                _ => format!("{} session", self.provider_name()),
            })
        }
    }

    fn provider_name(&self) -> &str {
        match Provider::known(&self.provider) {
            Some(Provider::Claude) => "Claude",
            Some(Provider::Codex) => "Codex",
            _ if self.provider.is_empty() => "Agent",
            _ => &self.provider,
        }
    }

    /// `"Claude in /work/api"`, `"$ make test in /work/api"`.
    pub fn what(&self) -> String {
        let base = if self.kind == "shell" {
            format!("shell · $ {}", self.command)
        } else {
            self.provider_name().to_owned()
        };
        match (self.cwd.as_str(), self.origin_cwd.as_str()) {
            ("", _) => base,
            (cwd, origin) if origin.is_empty() || origin == cwd => format!("{base} in {cwd}"),
            (cwd, origin) => format!("{base} in {cwd} (from {origin})"),
        }
    }

    /// Kind, priority (when not 0) and where it came from: `"spawn · p2 · job"`.
    pub fn tags(&self) -> String {
        let mut tags = vec![self.kind.clone()];
        if self.priority != 0 {
            tags.push(format!("p{}", self.priority));
        }
        match (self.source.as_str(), self.origin.as_str()) {
            ("", _) => {}
            ("remote", origin) if !origin.is_empty() => tags.push(format!("from {origin}")),
            (source, _) => tags.push(source.to_owned()),
        }
        tags.join(" · ")
    }

    /// When it entered its current state: `"queued 5m ago"`,
    /// `"started 2m ago"`, `"finished 1h ago"`.
    pub fn when(&self, now: i64) -> String {
        let (verb, at) = match self.state {
            State::Queued => ("queued", self.enqueued_at),
            State::Running => ("started", self.started_at.or(self.enqueued_at)),
            _ => (
                "finished",
                self.finished_at.or(self.started_at).or(self.enqueued_at),
            ),
        };
        match at {
            Some(at) => format!("{verb} {}", crate::fleet::jobs::since(at, now)),
            None => verb.to_owned(),
        }
    }

    /// Only queued work can be cancelled; the hub refuses running items.
    pub fn cancellable(&self) -> bool {
        self.state == State::Queued
    }

    /// The line under the row: why it waits, how it ended, or its session.
    pub fn note(&self) -> String {
        match self.state {
            State::Queued if !self.wait_reason.is_empty() => {
                format!("Waiting: {}", readable(&self.wait_reason))
            }
            State::Queued => String::new(),
            State::Running if !self.session_id.is_empty() => format!("Session {}", self.session_id),
            _ => {
                let first = self
                    .detail
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("");
                let exit = self
                    .exit_code
                    .filter(|&code| code != 0)
                    .map(|code| format!("exit {code}"));
                [exit, (!first.is_empty()).then(|| first.to_owned())]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ")
            }
        }
    }
}

/// Queued and running first (running, then by priority and age as the hub
/// admits them), then the newest finished items, at most `finished`.
pub fn ordered(mut items: Vec<Item>, finished: usize) -> Vec<Item> {
    items.sort_by(|a, b| {
        let (a_done, b_done) = (a.state.finished(), b.state.finished());
        a_done.cmp(&b_done).then_with(|| {
            if a_done {
                b.finished_at.cmp(&a.finished_at)
            } else {
                (b.state == State::Running)
                    .cmp(&(a.state == State::Running))
                    .then(b.priority.cmp(&a.priority))
                    .then(a.enqueued_at.cmp(&b.enqueued_at))
            }
        })
    });
    let open = items.iter().filter(|i| !i.state.finished()).count();
    items.truncate(open + finished);
    items
}

fn parse_items(value: &Value) -> Vec<Item> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Item::parse)
        .collect()
}

/// One host's rows from `queue.list`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostQueue {
    /// The hub's own name (local) or the peer's.
    pub host: String,
    pub ok: bool,
    pub error: String,
    pub items: Vec<Item>,
}

/// `queue.list {includePeers: true}`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueueList {
    pub local: HostQueue,
    pub peers: Vec<HostQueue>,
}

pub fn parse_list(value: &Value) -> QueueList {
    QueueList {
        local: HostQueue {
            host: text(value, "host"),
            ok: true,
            error: String::new(),
            items: parse_items(&value["items"]),
        },
        peers: value["peers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|peer| {
                let host = text(peer, "peer");
                (!host.is_empty()).then(|| HostQueue {
                    ok: peer["ok"] != false,
                    error: text(peer, "error"),
                    items: parse_items(&peer["items"]),
                    host,
                })
            })
            .collect(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderState {
    pub provider: String,
    pub found: bool,
    pub authenticated: bool,
}

/// One entry of `queue.targets`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    /// `local` or the peer's name.
    pub host: String,
    pub local: bool,
    pub connected: bool,
    pub dispatch: bool,
    pub resources: Option<Resources>,
    pub providers: Vec<ProviderState>,
    /// The folders it offers: directory objects, or plain paths from older
    /// hubs (name derived, remote unknown).
    pub cwds: Vec<Directory>,
    pub eligible: bool,
    pub score: Option<f64>,
    pub reasons: Vec<String>,
    /// With a `cwd` asked: that folder translated to this host's own path,
    /// and how (`None` when nothing matched, or an older hub).
    pub resolved_cwd: Option<String>,
    pub resolved_via: Option<Via>,
    /// Folders that may be the asked one, used only once linked.
    pub suggestions: Vec<Suggestion>,
}

impl Target {
    fn parse(value: &Value) -> Option<Self> {
        let host = text(value, "host");
        if host.is_empty() {
            return None;
        }
        Some(Self {
            local: value["local"] == true || host == LOCAL,
            connected: value["connected"] == true,
            dispatch: value["dispatch"] == true,
            resources: Resources::parse(&value["resources"]),
            providers: value["providers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    let provider = text(p, "provider");
                    (!provider.is_empty()).then(|| ProviderState {
                        provider,
                        found: p["found"] == true,
                        authenticated: p["authenticated"] == true,
                    })
                })
                .collect(),
            cwds: Directory::parse_list(&value["cwds"]),
            eligible: value["eligible"] == true,
            score: num(&value["score"]),
            reasons: strings(&value["reasons"]),
            resolved_cwd: value["resolvedCwd"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            resolved_via: Via::parse(&value["resolvedVia"]),
            suggestions: Suggestion::parse_list(&value["suggestions"]),
            host,
        })
    }

    /// The folders' paths, in the hub's order.
    pub fn paths(&self) -> Vec<String> {
        self.cwds.iter().map(|d| d.path.clone()).collect()
    }

    /// How the asked folder matched here, for the launch picker:
    /// `"linked"`, `"git remote"`, `"same path"`.
    pub fn match_label(&self) -> Option<&str> {
        self.resolved_cwd.as_ref()?;
        self.resolved_via.as_ref().map(Via::short)
    }

    /// `"This machine"` or the peer's name.
    pub fn name(&self) -> &str {
        if self.local {
            "This machine"
        } else {
            &self.host
        }
    }
}

/// `queue.targets`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Targets {
    pub targets: Vec<Target>,
    /// The host placement would choose now.
    pub best: Option<String>,
}

impl Targets {
    pub fn peers(&self) -> impl Iterator<Item = &Target> {
        self.targets.iter().filter(|t| !t.local)
    }

    pub fn find(&self, host: &str) -> Option<&Target> {
        self.targets.iter().find(|t| t.host == host)
    }
}

pub fn parse_targets(value: &Value) -> Option<Targets> {
    let targets = value["targets"].as_array()?;
    Some(Targets {
        targets: targets.iter().filter_map(Target::parse).collect(),
        best: value["best"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    })
}

/// The six `queue.*` limits, wire key → (label, unit, the hub's default).
/// There is no agent limit: a machine's measured load decides.
pub const LIMITS: [(&str, &str, &str, f64); 6] = [
    ("maxCpuUsage", "CPU use reaches", "%", 90.),
    ("maxCpuPressure", "CPU pressure reaches", "%", 60.),
    ("maxMemoryPressure", "Memory pressure reaches", "%", 25.),
    (
        "minAvailableMemoryMb",
        "Free memory falls below",
        "MB",
        1024.,
    ),
    ("minFreeDiskMb", "Free disk falls below", "MB", 2048.),
    ("maxShell", "Scripts at once", "", 2.),
];

/// The effective limit, or the hub's default for a machine whose limits
/// this client cannot read.
fn limit(limits: Option<&QueueLimits>, key: &str) -> f64 {
    limits.and_then(|l| l.get(key)).unwrap_or_else(|| {
        LIMITS
            .iter()
            .find(|(k, ..)| *k == key)
            .map_or(f64::MAX, |(.., default)| *default)
    })
}

/// `queue.config`: the effective limit for each key, `None` when unsent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueueLimits {
    pub values: BTreeMap<&'static str, Option<f64>>,
}

impl QueueLimits {
    pub fn parse(value: &Value) -> Option<Self> {
        value.is_object().then(|| Self {
            values: LIMITS
                .iter()
                .map(|(key, ..)| (*key, num(&value[*key])))
                .collect(),
        })
    }

    pub fn get(&self, key: &str) -> Option<f64> {
        self.values.get(key).copied().flatten()
    }

    /// The value as a field shows it: `"60"`, `"1024"`, or empty.
    pub fn text(&self, key: &str) -> String {
        self.get(key).map(format_limit).unwrap_or_default()
    }
}

fn format_limit(value: f64) -> String {
    if value.fract() == 0. {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// The `queue.setConfig` patch for the fields that differ from `current`:
/// each must be a non-negative number, counts and MB whole. Empty fields are
/// left alone. `None` when nothing changed.
pub fn config_patch(
    current: &QueueLimits,
    fields: &[(&'static str, String)],
) -> Result<Option<Value>, String> {
    let mut patch = serde_json::Map::new();
    for (key, raw) in fields {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let (label, unit) = LIMITS
            .iter()
            .find(|(k, ..)| k == key)
            .map_or((*key, ""), |(_, label, unit, _)| (*label, *unit));
        let percent = unit == "%";
        let value: f64 = raw
            .parse()
            .ok()
            .filter(|v: &f64| v.is_finite() && *v >= 0.)
            .ok_or_else(|| format!("“{label}” must be a number of 0 or more."))?;
        if !percent && value.fract() != 0. {
            return Err(format!("“{label}” must be a whole number."));
        }
        if percent && value > 100. {
            return Err(format!("“{label}” is a percentage (0–100)."));
        }
        if current.get(key) == Some(value) {
            continue;
        }
        patch.insert(
            (*key).to_owned(),
            if value.fract() == 0. {
                json!(value as i64)
            } else {
                json!(value)
            },
        );
    }
    Ok((!patch.is_empty()).then_some(Value::Object(patch)))
}

/// What the Hosts view read: one part per method, each with its own error.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub resources: Result<Resources, String>,
    pub list: Result<QueueList, String>,
    pub targets: Result<Targets, String>,
    pub limits: Result<QueueLimits, String>,
    /// Each connected peer's own `hosts.resources`, with its history. One
    /// that did not answer in time is missing, which costs only its graph.
    pub peers: BTreeMap<String, Resources>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Support {
    #[default]
    Supported,
    /// The hub predates the work queue.
    Unsupported,
}

impl Snapshot {
    /// The combined reply the Hosts read builds: `{resources, list, targets,
    /// config}`, each the method's result or `{"error": "..."}`, and
    /// `peers`, the `hosts.resources` answers by peer name.
    pub fn parse(value: &Value) -> Self {
        fn part<T>(value: &Value, parse: impl Fn(&Value) -> Option<T>) -> Result<T, String> {
            if let Some(error) = value.get("error").and_then(Value::as_str)
                && value.as_object().is_some_and(|m| m.len() == 1)
            {
                return Err(error.to_owned());
            }
            parse(value).ok_or_else(|| "The hub returned an unexpected reply.".to_owned())
        }
        Self {
            resources: part(&value["resources"], Resources::parse),
            list: part(&value["list"], |v| v.is_object().then(|| parse_list(v))),
            targets: part(&value["targets"], parse_targets),
            limits: part(&value["config"], QueueLimits::parse),
            peers: value["peers"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(peer, v)| Some((peer.clone(), Resources::parse(v)?)))
                .collect(),
        }
    }

    /// Unsupported when the queue itself (`queue.list`) and the resources
    /// are both missing: a hub with neither has no queue to show.
    pub fn support(&self) -> Support {
        match (&self.list, &self.resources) {
            (Err(a), Err(b)) if unsupported(a) && unsupported(b) => Support::Unsupported,
            _ => Support::Supported,
        }
    }
}

/// One card of the Hosts view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    /// `local` for this hub, else the peer's name (as `queue.cancel` and
    /// `queue.submit` take it).
    pub host: String,
    /// What the card is titled.
    pub name: String,
    pub local: bool,
    /// Peers only: from `queue.targets`; `None` when it did not list them.
    pub connected: Option<bool>,
    pub dispatch: Option<bool>,
    pub resources: Option<Resources>,
    /// The graphs' readings, oldest first.
    pub history: Vec<Point>,
    /// Queued and running work, then recent finished items.
    pub items: Vec<Item>,
    /// Why this host's queue could not be listed.
    pub error: String,
}

impl Card {
    /// A peer this hub is not linked to now; its numbers are not current.
    pub fn offline(&self) -> bool {
        self.connected == Some(false)
    }
}

/// What the reachable machines add up to. A total counts the machines that
/// measured it, and is `None` when none did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fleet {
    pub machines: usize,
    pub online: usize,
    pub cores: Option<u64>,
    pub idle_cores: Option<f64>,
    pub memory_mb: Option<f64>,
    pub memory_free_mb: Option<f64>,
    pub agents: Option<u64>,
    pub working: Option<u64>,
    pub holding: usize,
}

/// The totals over `cards`, or `None` for a single machine.
pub fn fleet(cards: &[Card]) -> Option<Fleet> {
    if cards.len() < 2 {
        return None;
    }
    fn add<T: std::ops::Add<Output = T> + Copy>(sum: &mut Option<T>, value: T) {
        *sum = Some(sum.map_or(value, |held| held + value));
    }
    let mut fleet = Fleet {
        machines: cards.len(),
        online: cards.iter().filter(|c| !c.offline()).count(),
        ..Default::default()
    };
    for r in cards
        .iter()
        .filter(|c| !c.offline())
        .filter_map(|c| c.resources.as_ref())
    {
        if let (Some(cores), Some(idle)) = (r.cores, r.idle_cores()) {
            add(&mut fleet.cores, cores);
            add(&mut fleet.idle_cores, idle);
        }
        if let (Some(total), Some(free)) = (r.memory_total_mb, r.memory_available_mb) {
            add(&mut fleet.memory_mb, total);
            add(&mut fleet.memory_free_mb, free);
        }
        if let (Some(live), Some(working)) = (r.sessions_live, r.sessions_working) {
            add(&mut fleet.agents, live);
            add(&mut fleet.working, working);
        }
        fleet.holding += usize::from(r.holding());
    }
    Some(fleet)
}

/// Local first, then each peer named by `queue.list` or `queue.targets`, in
/// that order, with the live overlay folded in.
pub fn cards(snapshot: &Snapshot, live: &Live) -> Vec<Card> {
    let targets = snapshot.targets.as_ref().ok();
    let list = snapshot.list.as_ref().ok();
    let local_name = snapshot
        .resources
        .as_ref()
        .ok()
        .map(|r| r.host.clone())
        .filter(|h| !h.is_empty())
        .or_else(|| list.map(|l| l.local.host.clone()).filter(|h| !h.is_empty()));
    let mut local = Card {
        host: LOCAL.into(),
        name: local_name.unwrap_or_else(|| "This machine".into()),
        local: true,
        resources: newer(
            snapshot.resources.as_ref().ok().cloned(),
            live.resources.get(LOCAL),
        ),
        history: join(
            snapshot
                .resources
                .as_ref()
                .map_or(&[][..], |r| r.history.as_slice()),
            live.trail(LOCAL),
        ),
        items: merge(
            list.map(|l| l.local.items.clone()).unwrap_or_default(),
            live.items.get(LOCAL),
        ),
        error: match &snapshot.list {
            Err(e) => e.clone(),
            Ok(_) => String::new(),
        },
        ..Default::default()
    };
    if local.resources.is_none()
        && let Some(target) = targets.and_then(|t| t.targets.iter().find(|t| t.local))
    {
        local.resources = target.resources.clone();
    }
    let mut cards = vec![local];
    let mut names: Vec<String> = Vec::new();
    for name in list
        .into_iter()
        .flat_map(|l| l.peers.iter().map(|p| p.host.clone()))
        .chain(
            targets
                .into_iter()
                .flat_map(|t| t.peers().map(|p| p.host.clone())),
        )
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    for name in names {
        let target = targets.and_then(|t| t.find(&name)).filter(|t| !t.local);
        let queue = list.and_then(|l| l.peers.iter().find(|p| p.host == name));
        let own = snapshot.peers.get(&name);
        cards.push(Card {
            connected: target.map(|t| t.connected),
            dispatch: target.map(|t| t.dispatch),
            resources: newer(
                newer(target.and_then(|t| t.resources.clone()), own),
                live.resources.get(&name),
            ),
            history: join(
                own.map_or(&[][..], |r| r.history.as_slice()),
                live.trail(&name),
            ),
            items: merge(
                queue.map(|q| q.items.clone()).unwrap_or_default(),
                live.items.get(&name),
            ),
            error: queue
                .filter(|q| !q.ok)
                .map(|q| {
                    if q.error.is_empty() {
                        "This peer did not list its queue.".into()
                    } else {
                        q.error.clone()
                    }
                })
                .unwrap_or_default(),
            name: name.clone(),
            host: name,
            local: false,
        });
    }
    cards
}

fn newer(listed: Option<Resources>, live: Option<&Resources>) -> Option<Resources> {
    match (listed, live) {
        (Some(listed), Some(live)) if live.sampled_at > listed.sampled_at => Some(live.clone()),
        (None, Some(live)) => Some(live.clone()),
        (listed, _) => listed,
    }
}

/// The listed items with each live copy that is at least as far along, plus
/// live items the list does not have yet.
pub fn merge(mut listed: Vec<Item>, live: Option<&BTreeMap<String, Item>>) -> Vec<Item> {
    for item in live.into_iter().flat_map(BTreeMap::values) {
        match listed.iter_mut().find(|i| i.id == item.id) {
            Some(row) if item.state.rank() > row.state.rank() => *row = item.clone(),
            Some(_) => {}
            None => listed.push(item.clone()),
        }
    }
    ordered(listed, FINISHED_SHOWN)
}

/// Events since the last snapshot, keyed by host (`local` or the peer).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    pub resources: BTreeMap<String, Resources>,
    pub items: BTreeMap<String, BTreeMap<String, Item>>,
    /// The graphs between snapshots: the last history read, and each
    /// sample since.
    pub trails: BTreeMap<String, Vec<Point>>,
}

impl Live {
    /// Whether `topic` is one [`Live::apply`] folds: the controller routes
    /// exactly these to the Hosts view, so the gate and the fold cannot drift.
    pub fn handles(topic: &str) -> bool {
        matches!(topic, events::HOSTS_RESOURCES | events::QUEUE_CHANGED)
    }

    /// Fold a `hosts.resources` or `queue.changed` event. `hub` is the peer a
    /// forwarded event came from; `None` (or empty) is this hub. Returns
    /// whether anything changed.
    pub fn apply(&mut self, topic: &str, hub: Option<&str>, data: &Value) -> bool {
        let host = hub
            .filter(|h| !h.is_empty())
            .or_else(|| data["hub"].as_str().filter(|h| !h.is_empty()))
            .unwrap_or(LOCAL)
            .to_owned();
        match topic {
            events::HOSTS_RESOURCES => {
                let Some(sample) = Resources::parse(data) else {
                    return false;
                };
                if self
                    .resources
                    .get(&host)
                    .is_some_and(|held| held.sampled_at > sample.sampled_at)
                {
                    return false;
                }
                if let Some(point) = sample.point() {
                    let trail = join(self.trail(&host), &[point]);
                    self.trails.insert(host.clone(), trail);
                }
                self.resources.insert(host, sample);
                true
            }
            events::QUEUE_CHANGED => {
                let Some(item) = Item::parse(&data["item"]) else {
                    return false;
                };
                let items = self.items.entry(host).or_default();
                if items
                    .get(&item.id)
                    .is_some_and(|held| held.state.rank() > item.state.rank())
                {
                    return false;
                }
                items.insert(item.id.clone(), item);
                if items.len() > MAX_LIVE_ITEMS {
                    // Forget the oldest finished item, else the oldest.
                    let drop = items
                        .values()
                        .filter(|i| i.state.finished())
                        .min_by_key(|i| i.finished_at)
                        .or_else(|| items.values().min_by_key(|i| i.enqueued_at))
                        .map(|i| i.id.clone());
                    if let Some(id) = drop {
                        items.remove(&id);
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn trail(&self, host: &str) -> &[Point] {
        self.trails.get(host).map_or(&[], Vec::as_slice)
    }

    /// Drop what a fresh snapshot already shows at least as far along, and
    /// take up its histories. A peer that did not answer this time keeps
    /// the graph it had.
    pub fn settle(&mut self, snapshot: &Snapshot) {
        if let Ok(list) = &snapshot.list {
            for queue in std::iter::once(&list.local).chain(&list.peers) {
                let key = if std::ptr::eq(queue, &list.local) {
                    LOCAL
                } else {
                    queue.host.as_str()
                };
                if let Some(items) = self.items.get_mut(key) {
                    items.retain(|id, item| {
                        !queue
                            .items
                            .iter()
                            .any(|row| &row.id == id && row.state.rank() >= item.state.rank())
                    });
                }
            }
        }
        let local = snapshot.resources.iter().map(|r| (LOCAL, r));
        let peers = snapshot.peers.iter().map(|(name, r)| (name.as_str(), r));
        for (host, read) in local.chain(peers) {
            if !read.history.is_empty() {
                let trail = join(&read.history, self.trail(host));
                self.trails.insert(host.to_owned(), trail);
            }
        }
        if let Ok(resources) = &snapshot.resources
            && self
                .resources
                .get(LOCAL)
                .is_some_and(|held| held.sampled_at <= resources.sampled_at)
        {
            self.resources.remove(LOCAL);
        }
    }
}

/// Where a launch runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HostChoice {
    /// This machine, through today's direct `launch.spawn` unless queued.
    #[default]
    Local,
    Peer(String),
    /// Placement picks (`host: "any"`).
    Best,
}

impl HostChoice {
    /// `host` as `queue.submit` takes it.
    pub fn wire(&self) -> &str {
        match self {
            Self::Local => LOCAL,
            Self::Peer(peer) => peer,
            Self::Best => "any",
        }
    }
}

/// One option of the launch host picker.
#[derive(Clone, Debug, PartialEq)]
pub struct HostOption {
    pub choice: HostChoice,
    pub label: String,
    /// A short state line: its measured load, or why it cannot take the work.
    pub detail: String,
    pub enabled: bool,
    pub reasons: Vec<String>,
}

/// This machine, each peer `queue.targets` lists, and Best fit (enabled
/// while any target is eligible).
pub fn host_options(targets: &Targets) -> Vec<HostOption> {
    let state = |t: &Target| {
        t.resources
            .as_ref()
            .map(Resources::load_line)
            .unwrap_or_default()
    };
    let local = targets.targets.iter().find(|t| t.local);
    let mut options = vec![HostOption {
        choice: HostChoice::Local,
        label: "This machine".into(),
        detail: local.map(state).unwrap_or_default(),
        enabled: true,
        reasons: Vec::new(),
    }];
    for peer in targets.peers() {
        let mut reasons = peer.reasons.clone();
        if reasons.is_empty() && !peer.eligible {
            if !peer.connected {
                reasons.push("not connected".into());
            } else if !peer.dispatch {
                reasons.push("dispatch is off for this peer".into());
            }
        }
        options.push(HostOption {
            choice: HostChoice::Peer(peer.host.clone()),
            label: peer.host.clone(),
            detail: if peer.eligible {
                state(peer)
            } else {
                "unavailable".into()
            },
            enabled: peer.eligible,
            reasons: if peer.eligible { Vec::new() } else { reasons },
        });
    }
    let any = targets.targets.iter().any(|t| t.eligible);
    options.push(HostOption {
        choice: HostChoice::Best,
        label: "Best fit".into(),
        detail: match (&targets.best, any) {
            (_, false) => "no host can take it now".into(),
            (Some(best), true) if best == LOCAL => "now: this machine".into(),
            (Some(best), true) => format!("now: {best}"),
            (None, true) => String::new(),
        },
        enabled: any,
        reasons: Vec::new(),
    });
    options
}

/// A launch that goes through the queue.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpawnSubmit {
    pub host: HostChoice,
    pub provider: Provider,
    pub cwd: String,
    pub prompt: String,
    pub model: String,
    pub effort: String,
    pub permission_mode: String,
    pub label: String,
    /// On a branch of its own, in a new worktree on the host that runs it.
    pub worktree: bool,
}

impl SpawnSubmit {
    /// `queue.submit` params, `kind: "spawn"`, source `prompt`.
    pub fn params(&self) -> Result<Value, String> {
        // An ACP agent is the hub owner's own config entry: the queue and
        // a peer cannot name it, so it only starts here, right away.
        if self.provider == crate::kernel::Provider::Acp {
            return Err(
                "ACP agents start only on this hub, right away; they cannot be queued or sent to a peer."
                    .into(),
            );
        }
        if !self.provider.launchable() {
            return Err("Choose Claude, Codex, or Antigravity.".into());
        }
        let cwd = self.cwd.trim();
        if !crate::launch::absolute_directory(cwd) {
            return Err("Choose a project folder on that host.".into());
        }
        if self.prompt.trim().is_empty() {
            return Err("A queued session needs a task: write what it should do.".into());
        }
        if self.prompt.len() > 65536 {
            return Err("The task must be at most 64 KiB.".into());
        }
        let mut spawn = json!({
            "provider": self.provider,
            "cwd": cwd,
            "prompt": self.prompt.trim(),
        });
        for (key, value) in [
            ("model", &self.model),
            ("effort", &self.effort),
            ("permissionMode", &self.permission_mode),
        ] {
            if !value.trim().is_empty() {
                spawn[key] = json!(value.trim());
            }
        }
        // Left out when off: an older hub refuses a field it does not know.
        if self.worktree {
            spawn["worktree"] = json!(true);
        }
        let mut params = json!({
            "host": self.host.wire(),
            "kind": "spawn",
            "spawn": spawn,
            "source": {"kind": "prompt"},
        });
        if !self.label.trim().is_empty() {
            params["label"] = json!(self.label.trim());
        }
        Ok(params)
    }
}

/// `queue.submit`'s answer: where it landed and the item.
pub fn parse_submitted(value: &Value) -> Option<(String, Item)> {
    let item = Item::parse(&value["item"])?;
    let host = value["host"].as_str().unwrap_or(LOCAL).trim();
    Some((if host.is_empty() { LOCAL } else { host }.to_owned(), item))
}

/// `"Queued on gpu-box as q_01J… in /srv/api."`, `"Started on this
/// machine as …"`; for Best fit, `"Best fit chose gpu-box: queued as …"`.
/// A peer's folder is named because the hub translated the local one.
pub fn submitted_line(host: &str, item: &Item, best: bool) -> String {
    let local = host == LOCAL || host.is_empty();
    let place = if local {
        "this machine".to_owned()
    } else {
        host.to_owned()
    };
    let verb = match item.state {
        State::Running => "Started",
        State::Queued => "Queued",
        _ => "Submitted",
    };
    let mut line = if best {
        format!(
            "Best fit chose {place}: {} as {}",
            verb.to_lowercase(),
            item.id
        )
    } else {
        format!("{verb} on {place} as {}", item.id)
    };
    if !local && !item.cwd.is_empty() {
        line.push_str(&format!(" in {}", item.cwd));
    }
    line.push('.');
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "host": "studio",
            "sampledAt": 1_762_300_000_000_i64,
            "cpu":    { "model": "AMD Ryzen 7 7840U w/ Radeon 780M Graphics", "cores": 8,
                        "load1": 1.2, "usagePct": 23.5, "usageAvgPct": 19.8, "pressureAvg10": 3.1 },
            "memory": { "totalMb": 31800, "availableMb": 12288, "swapTotalMb": 8192,
                        "swapFreeMb": 8192, "pressureAvg10": 0.0 },
            "io":     { "pressureAvg10": 0.4 },
            "disk":   { "path": "/home/me/.config/workspacer-hub", "freeMb": 80000, "totalMb": 500000 },
            "system": { "os": "Arch Linux", "arch": "x86_64", "uptimeSec": 273600 },
            "sessions": { "live": 5, "working": 2 },
            "queue":  {
                "agentsRunning": 1,
                "shellSlots": 2, "shellRunning": 0,
                "queued": 3,
                "gate": { "open": false, "reasons": ["memory pressure 34.0 >= 25.0"] }
            }
        })
    }

    /// What a hub from before `usageAvgPct`, `system`, `sessions` and the
    /// history sends: slots, and none of those.
    fn older() -> Value {
        json!({
            "host": "studio", "sampledAt": 1_762_300_000_000_i64,
            "cpu": { "cores": 8, "load1": 1.2, "usagePct": 23.5, "pressureAvg10": null },
            "memory": { "totalMb": 16384, "pressureAvg10": null },
            "io": { "pressureAvg10": null },
            "queue": { "agentSlots": 4, "agentsRunning": 1 }
        })
    }

    #[test]
    fn resources_render_known_and_unknown_values() {
        let r = Resources::parse(&sample()).unwrap();
        assert_eq!(
            r.machine_line(),
            "Arch Linux x86_64 · AMD Ryzen 7 7840U · 8 cores · 31 GB RAM · up 3d 4h"
        );
        assert_eq!(r.cpu_line(), "20% over a minute · load 1.2");
        assert_eq!(
            r.memory_line(),
            "19.1 of 31.1 GB",
            "unused swap is not news"
        );
        assert_eq!(pct(r.memory_pct()), "61%");
        assert_eq!(r.disk_line(), "78.1 GB free of 488.3 GB");
        assert_eq!(
            r.pressure_line().unwrap(),
            "CPU 3.1% · memory 0.0% · disk 0.4%",
            "zero is a reading"
        );
        assert_eq!(r.agents_line(), "5 agents · 2 working");
        assert_eq!(r.scripts_line(), None);
        assert_eq!(r.queued_line(), "3 queued");
        assert!((r.idle_cores().unwrap() - 6.416).abs() < 1e-9);
        assert_eq!(r.state_label(), "Holding work");
        assert_eq!(r.gate_reasons(), ["memory pressure 34.0 >= 25.0"]);
        assert_eq!(r.load_line(), "24% CPU · 12.0 GB free · holding work");

        // An older hub, on a Mac: null and missing are unknown, never zero.
        let r = Resources::parse(&older()).unwrap();
        assert_eq!(r.machine_line(), "8 cores · 16 GB RAM");
        assert_eq!(r.cpu_line(), "load 1.2");
        assert_eq!(r.pressure_line(), None);
        assert_eq!(r.memory_pct(), None);
        assert_eq!(r.memory_line(), "16.0 GB in total");
        assert_eq!(r.agents_line(), "— agents");
        assert_eq!(r.queued_line(), "— queued");
        assert_eq!(r.state_label(), "State unknown");
        assert!(r.history.is_empty() && !r.holding());
        assert_eq!(r.load_line(), "24% CPU");
        // Its CPU still counts by the last reading.
        assert!((r.idle_cores().unwrap() - 6.12).abs() < 1e-9);

        let bare = Resources::parse(&json!({})).unwrap();
        assert_eq!(bare.machine_line(), "");
        assert_eq!(
            [bare.cpu_line(), bare.memory_line(), bare.disk_line()],
            ["Not measured"; 3]
        );
        assert_eq!((bare.disk_pct(), bare.idle_cores()), (None, None));
        assert_eq!(bare.load_line(), "load unknown");
        assert!(Resources::parse(&Value::Null).is_none());
        assert_eq!(megabytes(Some(700.)), "700 MB");
        assert_eq!(megabytes(Some(2. * 1024. * 1024.)), "2.0 TB");
    }

    #[test]
    fn machines_are_described_in_plain_words() {
        for (model, name) in [
            (
                "Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz",
                "Intel Xeon E5-2680 v4",
            ),
            ("AMD Ryzen 9 7950X 16-Core Processor", "AMD Ryzen 9 7950X"),
            ("Apple M3 Max", "Apple M3 Max"),
            ("", ""),
        ] {
            assert_eq!(tidy_cpu(model), name);
        }
        assert_eq!(uptime(90), "up 1m");
        assert_eq!(uptime(5 * 3_600 + 60), "up 5h");
        assert_eq!(uptime(2 * 86_400), "up 2d");
        assert_eq!(
            readable("cpu use 96% >= 90% over a minute"),
            "CPU use 96% ≥ 90% over a minute"
        );
        let with = |key: &str, value: Value| {
            let mut v = sample();
            v[key] = value;
            Resources::parse(&v).unwrap()
        };
        let agents = |live, working| {
            with("sessions", json!({"live": live, "working": working})).agents_line()
        };
        assert_eq!(agents(0, 0), "No agents");
        assert_eq!(agents(1, 0), "1 agent · none working");
        let memory =
            json!({"totalMb": 1024, "availableMb": 512, "swapTotalMb": 4096, "swapFreeMb": 2048});
        assert_eq!(
            with("memory", memory).memory_line(),
            "512 MB of 1.0 GB · 2.0 GB swap"
        );
        let shell = json!({"shellSlots": 2, "shellRunning": 1});
        assert_eq!(
            with("queue", shell).scripts_line().unwrap(),
            "1 of 2 scripts running"
        );
    }

    #[test]
    fn a_metric_is_over_its_limit_only_while_the_machine_holds_work() {
        let limits = QueueLimits::parse(&json!({"maxCpuUsage": 50, "minFreeDiskMb": 1})).unwrap();
        let busy = |open: bool, avg: f64| {
            let mut v = sample();
            v["cpu"]["usageAvgPct"] = json!(avg);
            v["queue"]["gate"]["open"] = json!(open);
            v["memory"]["pressureAvg10"] = json!(30);
            Resources::parse(&v).unwrap()
        };
        assert_eq!(busy(false, 60.).cpu_level(Some(&limits)), Level::Over);
        assert_eq!(busy(false, 60.).cpu_level(None), Level::Normal);
        assert_eq!(busy(false, 92.).cpu_level(None), Level::Over);
        assert_eq!(busy(false, 60.).memory_level(None), Level::Over);
        // A peer with looser limits says it accepts work: believe it.
        assert_eq!(busy(true, 92.).cpu_level(None), Level::High);
        assert_eq!(busy(true, 10.).disk_level(None), Level::Normal);
        let off = QueueLimits::parse(&json!({"maxCpuUsage": 100})).unwrap();
        assert_eq!(busy(false, 100.).cpu_level(Some(&off)), Level::High);
        let blank = Resources::parse(&json!({})).unwrap();
        assert_eq!(blank.cpu_level(None), Level::Normal);
    }

    #[test]
    fn history_keeps_its_times_and_its_gaps() {
        let mut v = sample();
        v["sampledAt"] = json!(100_000);
        v["history"] = json!({"everyMs": 5_000, "cpuPct": [10, null, 30.5],
            "memoryPct": [61, 62], "cpuPressure": [0.0, 0.3, 0.1]});
        let read = Resources::parse(&v).unwrap();
        let point = |at, cpu, memory| Point { at, cpu, memory };
        assert_eq!(
            read.history,
            [
                point(90_000, Some(10.), None),
                point(95_000, None, Some(61.)),
                point(100_000, Some(30.5), Some(62.)),
            ]
        );
        // Live samples follow at their own times; the next read replaces
        // what it covers, and nothing older than ten minutes stays.
        let live = [
            point(98_000, Some(1.), None),
            point(115_000, Some(40.), None),
        ];
        let joined = join(&read.history, &live);
        assert_eq!(joined.len(), 4);
        assert_eq!(joined[3], live[1]);
        let late = join(&joined, &[point(90_001 + HISTORY_MS, None, None)]);
        assert_eq!(late.len(), 4, "the first reading aged out");
        assert_eq!(join(&[], &live), live);
        assert!(join(&[], &[]).is_empty());
        v["sampledAt"] = json!(0);
        assert!(Resources::parse(&v).unwrap().history.is_empty());
    }

    #[test]
    fn graphs_grow_with_events_and_survive_a_slow_peer() {
        let sampled = |at: i64, cpu: f64, history: bool| {
            let mut v = sample();
            v["sampledAt"] = json!(at);
            v["cpu"]["usagePct"] = json!(cpu);
            if history {
                v["history"] = json!({"everyMs": 5_000, "cpuPct": [1, 2, cpu], "memoryPct": []});
            }
            v
        };
        let mut read = snapshot_value();
        read["resources"] = sampled(50_000, 3., true);
        read["peers"] = json!({"gpu-box": sampled(40_000, 9., true), "nas": null});
        let first = Snapshot::parse(&read);
        assert_eq!(first.peers.len(), 1);
        let mut live = Live::default();
        let lengths = |snapshot: &Snapshot, live: &Live| -> Vec<usize> {
            cards(snapshot, live)
                .iter()
                .map(|c| c.history.len())
                .collect()
        };
        assert_eq!(lengths(&first, &live), [3, 3, 0, 0]);
        live.settle(&first);
        live.apply("hosts.resources", None, &sampled(65_000, 4., false));
        live.apply(
            "hosts.resources",
            Some("gpu-box"),
            &sampled(55_000, 5., false),
        );
        let shown = cards(&first, &live);
        assert_eq!(shown[0].history.last().unwrap().cpu, Some(4.));
        assert_eq!(shown[1].history.len(), 4);
        assert_eq!(shown[1].resources.as_ref().unwrap().cpu_pct, Some(5.));

        // The peer missed the next read: its sample and graph stay.
        read["resources"] = sampled(70_000, 6., true);
        read["peers"] = json!({});
        let second = Snapshot::parse(&read);
        live.settle(&second);
        let shown = cards(&second, &live);
        assert_eq!(shown[0].history.len(), 3, "the hub's own spacing again");
        assert_eq!(shown[1].history.len(), 4);
    }

    #[test]
    fn the_fleet_adds_up_only_what_was_measured() {
        let card = |resources: Option<Value>, connected| Card {
            resources: resources.as_ref().and_then(Resources::parse),
            connected,
            ..Default::default()
        };
        let local = card(Some(sample()), None);
        assert_eq!(fleet(std::slice::from_ref(&local)), None);
        let all = [
            local,
            card(Some(older()), Some(true)),
            card(Some(sample()), Some(false)),
        ];
        let fleet = fleet(&all).unwrap();
        assert_eq!((fleet.machines, fleet.online, fleet.holding), (3, 2, 1));
        assert_eq!(fleet.cores, Some(16));
        assert_eq!(fleet.memory_mb, Some(31_800.), "its free memory is unknown");
        assert_eq!((fleet.agents, fleet.working), (Some(5), Some(2)));
        let blank = super::fleet(&[card(None, None), card(None, Some(true))]).unwrap();
        assert_eq!((blank.agents, blank.idle_cores), (None, None));
    }

    fn item(id: &str, state: &str, priority: i64, enqueued: i64) -> Value {
        json!({"id": id, "kind": "spawn", "label": "", "priority": priority, "state": state,
            "source": {"kind": "job", "jobId": "j1", "origin": ""},
            "spawn": {"provider": "claude", "cwd": "/work/api", "prompt": "Triage the failures\nmore"},
            "enqueuedAt": enqueued, "startedAt": 0, "finishedAt": 0, "exitCode": null,
            "detail": "", "waitReason": "the last agent is still being measured"})
    }

    #[test]
    fn items_parse_label_and_order() {
        let list = parse_list(&json!({
            "host": "studio",
            "items": [
                item("a", "queued", 0, 10),
                item("b", "queued", 5, 20),
                item("c", "running", 0, 5),
                {"id": "d", "kind": "shell", "state": "failed", "label": "nightly",
                 "shell": {"command": "make test", "cwd": "/work/api"},
                 "enqueuedAt": 1, "startedAt": 2, "finishedAt": 3, "exitCode": 2,
                 "detail": "\nFAIL cart\n"},
                {"id": "", "state": "queued"},
                {"id": "e", "state": "weird"}
            ],
            "peers": [
                {"peer": "gpu-box", "ok": true, "items": [item("p1", "queued", 0, 1)]},
                {"peer": "laptop", "ok": false, "error": "timed out", "items": []},
                {"ok": true}
            ]
        }));
        assert_eq!(list.local.host, "studio");
        assert_eq!(list.local.items.len(), 5);
        assert_eq!(list.peers.len(), 2);
        assert!(!list.peers[1].ok);
        let ids: Vec<_> = ordered(list.local.items.clone(), 8)
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, ["c", "b", "a", "d", "e"].map(String::from));

        let queued = &list.local.items[0];
        assert_eq!(queued.title(), "Triage the failures");
        assert_eq!(queued.what(), "Claude in /work/api");
        assert_eq!(queued.tags(), "spawn · job");
        assert!(queued.cancellable());
        assert_eq!(
            queued.note(),
            "Waiting: the last agent is still being measured"
        );
        assert_eq!(queued.when(10 + 5 * 60_000), "queued 5m ago");
        assert_eq!(list.local.items[1].tags(), "spawn · p5 · job");

        let failed = &list.local.items[3];
        assert_eq!(failed.title(), "nightly");
        assert_eq!(failed.what(), "shell · $ make test in /work/api");
        assert_eq!(failed.state.label(), "failed");
        assert!(!failed.cancellable());
        assert_eq!(failed.note(), "exit 2 · FAIL cart");
        assert_eq!(list.local.items[4].state.label(), "weird");
        assert_eq!(
            State::parse("unknown").label(),
            "outcome unknown",
            "never re-run, so say so"
        );
    }

    #[test]
    fn targets_and_host_options() {
        let targets = parse_targets(&json!({
            "targets": [
                {"host": "local", "local": true, "connected": true, "dispatch": true,
                 "resources": sample(), "providers": [{"provider": "claude", "found": true, "authenticated": true}],
                 "cwds": [], "eligible": true, "score": 3.5, "reasons": []},
                {"host": "gpu-box", "local": false, "connected": true, "dispatch": true,
                 "resources": null, "providers": [], "cwds": ["/srv/api", "", "/srv/web"],
                 "eligible": true, "score": 1, "reasons": []},
                {"host": "laptop", "connected": false, "dispatch": true, "eligible": false,
                 "reasons": ["not connected"]},
                {"host": "nas", "connected": true, "dispatch": false, "eligible": false}
            ],
            "best": "gpu-box"
        }))
        .unwrap();
        assert_eq!(targets.targets.len(), 4);
        assert_eq!(
            targets.find("gpu-box").unwrap().paths(),
            ["/srv/api", "/srv/web"]
        );
        assert_eq!(targets.find("gpu-box").unwrap().cwds[0].name, "api");
        assert_eq!(targets.find("gpu-box").unwrap().match_label(), None);
        assert!(targets.find("gpu-box").unwrap().resources.is_none());
        let options = host_options(&targets);
        let labels: Vec<_> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(
            labels,
            ["This machine", "gpu-box", "laptop", "nas", "Best fit"]
        );
        assert_eq!(options[0].detail, "24% CPU · 12.0 GB free · holding work");
        assert!(options[1].enabled);
        assert!(!options[2].enabled);
        assert_eq!(options[2].reasons, ["not connected"]);
        assert_eq!(options[3].reasons, ["dispatch is off for this peer"]);
        assert_eq!(options[4].detail, "now: gpu-box");
        assert_eq!(options[4].choice.wire(), "any");
        assert_eq!(options[1].choice.wire(), "gpu-box");
        assert!(parse_targets(&json!({})).is_none());
        let none = host_options(&Targets::default());
        assert_eq!(none.len(), 2);
        assert!(!none[1].enabled);
    }

    #[test]
    fn targets_carry_directory_objects_and_resolution() {
        let targets = parse_targets(&json!({"targets": [
            {"host": "local", "local": true, "eligible": true,
             "cwds": [{"path": "/home/dj/app", "name": "app", "remote": "github.com/dj/app"}],
             "resolvedCwd": "/home/dj/app", "resolvedVia": "exact", "suggestions": []},
            {"host": "gpu", "eligible": true,
             "cwds": [{"path": "/srv/app", "name": "app", "remote": "github.com/dj/app",
                       "git": true, "source": "project"}, "/srv/other"],
             "resolvedCwd": "/srv/app", "resolvedVia": "remote", "suggestions": []},
            {"host": "mac", "eligible": false,
             "cwds": [{"path": "/Users/dj/app", "remote": null}],
             "resolvedCwd": null, "resolvedVia": null,
             "suggestions": [{"path": "/Users/dj/app", "why": "name"}],
             "reasons": ["cwd /home/dj/app has no match on mac (suggested: /Users/dj/app — link it in Hosts → Projects)"]}
        ], "best": "gpu"}))
        .unwrap();
        let gpu = targets.find("gpu").unwrap();
        assert_eq!(gpu.resolved_cwd.as_deref(), Some("/srv/app"));
        assert_eq!(gpu.match_label(), Some("git remote"));
        assert_eq!(gpu.cwds[0].remote.as_deref(), Some("github.com/dj/app"));
        assert_eq!(gpu.paths(), ["/srv/app", "/srv/other"]);
        assert_eq!(gpu.cwds[1].remote, None);
        assert_eq!(
            targets.find("local").unwrap().match_label(),
            Some("same path")
        );
        let mac = targets.find("mac").unwrap();
        assert_eq!(mac.resolved_cwd, None);
        assert_eq!(mac.match_label(), None);
        assert_eq!(mac.suggestions[0].label(), "same name");
        assert_eq!(mac.cwds[0].name, "app");
    }

    #[test]
    fn limits_parse_and_patch() {
        let limits = QueueLimits::parse(
            &json!({"maxCpuUsage": 90, "maxShell": 2, "maxCpuPressure": 60,
            "maxMemoryPressure": 25.5, "minAvailableMemoryMb": 1024}),
        )
        .unwrap();
        assert_eq!(limits.text("maxCpuUsage"), "90");
        assert_eq!(limits.text("maxMemoryPressure"), "25.5");
        assert_eq!(limits.text("minFreeDiskMb"), "", "unsent is blank, not 0");
        let field = |k: &'static str, v: &str| (k, v.to_owned());
        assert_eq!(
            config_patch(
                &limits,
                &[field("maxCpuUsage", "90"), field("maxShell", " ")]
            )
            .unwrap(),
            None
        );
        assert_eq!(
            config_patch(
                &limits,
                &[
                    field("maxShell", "6"),
                    field("maxCpuPressure", "42.5"),
                    field("minFreeDiskMb", "4096")
                ]
            )
            .unwrap(),
            Some(json!({"maxShell": 6, "maxCpuPressure": 42.5, "minFreeDiskMb": 4096}))
        );
        assert!(
            config_patch(&limits, &[field("maxShell", "1.5")])
                .unwrap_err()
                .contains("whole")
        );
        assert!(config_patch(&limits, &[field("maxShell", "-1")]).is_err());
        assert!(config_patch(&limits, &[field("maxCpuPressure", "150")]).is_err());
        assert!(config_patch(&limits, &[field("maxCpuUsage", "101")]).is_err());
        assert_eq!(
            config_patch(&limits, &[field("maxCpuUsage", "82.5")]).unwrap(),
            Some(json!({"maxCpuUsage": 82.5}))
        );
        // The hub refuses `maxAgents`; one an older hub still sends is no limit.
        assert!(LIMITS.iter().all(|(key, ..)| *key != "maxAgents"));
        assert_eq!(
            QueueLimits::parse(&json!({"maxAgents": 4}))
                .unwrap()
                .get("maxAgents"),
            None
        );
        assert!(QueueLimits::parse(&Value::Null).is_none());
    }

    fn snapshot_value() -> Value {
        json!({
            "resources": sample(),
            "list": {"host": "studio", "items": [item("a", "queued", 0, 10)],
                     "peers": [{"peer": "gpu-box", "ok": true, "items": []},
                               {"peer": "laptop", "ok": false, "error": "timed out"}]},
            "targets": {"targets": [
                {"host": "local", "local": true, "connected": true, "eligible": true},
                {"host": "gpu-box", "connected": true, "dispatch": true, "eligible": true,
                 "resources": {"host": "gpu-box", "sampledAt": 5, "cpu": {"usagePct": 90}}},
                {"host": "nas", "connected": false, "dispatch": false, "eligible": false}
            ], "best": "local"},
            "config": {"maxCpuUsage": 90}
        })
    }

    #[test]
    fn snapshot_builds_cards_local_first() {
        let snapshot = Snapshot::parse(&snapshot_value());
        assert_eq!(snapshot.support(), Support::Supported);
        let cards = cards(&snapshot, &Live::default());
        let names: Vec<_> = cards.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["studio", "gpu-box", "laptop", "nas"]);
        assert_eq!(cards[0].host, "local");
        assert_eq!(cards[0].items.len(), 1);
        assert_eq!(cards[1].connected, Some(true));
        assert_eq!(cards[1].resources.as_ref().unwrap().load_line(), "90% CPU");
        assert_eq!(cards[2].error, "timed out");
        assert_eq!(cards[2].connected, None, "queue.targets did not list it");
        assert_eq!(cards[3].dispatch, Some(false));
        assert!(cards[3].offline() && !cards[2].offline() && !cards[0].offline());
        assert_eq!(snapshot.limits.as_ref().unwrap().text("maxCpuUsage"), "90");
    }

    #[test]
    fn older_hubs_are_unsupported_not_failed() {
        let missing = |m: &str| json!({"error": format!("no provider for {m}")});
        let old = Snapshot::parse(&json!({
            "resources": missing("hosts.resources"),
            "list": missing("queue.list"),
            "targets": missing("queue.targets"),
            "config": missing("queue.config"),
        }));
        assert_eq!(old.support(), Support::Unsupported);
        // Only the list failed for another reason: still a supported hub.
        let mut flaky = snapshot_value();
        flaky["list"] = json!({"error": "timed out"});
        let flaky = Snapshot::parse(&flaky);
        assert_eq!(flaky.support(), Support::Supported);
        let cards = cards(&flaky, &Live::default());
        assert_eq!(cards[0].error, "timed out");
        assert_eq!(cards.len(), 3, "peers still come from targets");
        assert!(unsupported("unknown method: queue.list"));
        assert!(!unsupported("permission denied"));
        // A missing part (not even an error) is an unexpected reply.
        assert!(Snapshot::parse(&json!({})).resources.is_err());
    }

    #[test]
    fn live_events_overlay_the_snapshot() {
        let snapshot = Snapshot::parse(&snapshot_value());
        let mut live = Live::default();
        // A newer local sample replaces the listed one; an older does not.
        let mut newer_sample = sample();
        newer_sample["sampledAt"] = json!(1_762_300_005_000_i64);
        newer_sample["queue"]["gate"] = json!({"open": true, "reasons": []});
        assert!(live.apply("hosts.resources", None, &newer_sample));
        assert!(!live.apply("hosts.resources", None, &sample()));
        // The item started; a stale queued copy cannot roll it back.
        let mut running = item("a", "running", 0, 10);
        running["sessionId"] = json!("s-9");
        assert!(live.apply("queue.changed", None, &json!({"item": running})));
        assert!(!live.apply(
            "queue.changed",
            None,
            &json!({"item": item("a", "queued", 0, 10)})
        ));
        // A forwarded peer event lands on the peer.
        assert!(live.apply(
            "queue.changed",
            Some("gpu-box"),
            &json!({"item": item("p9", "queued", 1, 50)})
        ));
        assert!(live.apply(
            "queue.changed",
            None,
            &json!({"hub": "gpu-box", "item": item("p8", "queued", 0, 40)})
        ));
        assert!(!live.apply("queue.changed", None, &json!({"item": {}})));
        assert!(!live.apply("sessions.snapshot", None, &json!({})));

        let cards = cards(&snapshot, &live);
        assert_eq!(
            cards[0].resources.as_ref().unwrap().state_label(),
            "Accepting work"
        );
        assert_eq!(cards[0].items[0].state, State::Running);
        assert_eq!(cards[0].items[0].note(), "Session s-9");
        let peer: Vec<_> = cards[1].items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(peer, ["p9", "p8"], "priority first");

        // A snapshot that shows the item running settles the overlay.
        let mut fresh = snapshot_value();
        fresh["list"]["items"] = json!([{"id": "a", "state": "running", "enqueuedAt": 10}]);
        fresh["resources"] = newer_sample;
        live.settle(&Snapshot::parse(&fresh));
        assert!(live.items.get(LOCAL).unwrap().is_empty());
        assert!(!live.resources.contains_key(LOCAL));
        assert_eq!(live.items.get("gpu-box").unwrap().len(), 2);
    }

    #[test]
    fn spawn_submissions() {
        let submit = SpawnSubmit {
            host: HostChoice::Peer("gpu-box".into()),
            provider: "claude".into(),
            cwd: "/srv/api".into(),
            prompt: " Fix the flaky test ".into(),
            model: "opus".into(),
            effort: String::new(),
            permission_mode: "default".into(),
            label: "flaky".into(),
            worktree: false,
        };
        assert_eq!(
            submit.params().unwrap(),
            json!({"host": "gpu-box", "kind": "spawn", "label": "flaky",
                "source": {"kind": "prompt"},
                "spawn": {"provider": "claude", "cwd": "/srv/api", "prompt": "Fix the flaky test",
                          "model": "opus", "permissionMode": "default"}})
        );
        let best = SpawnSubmit {
            host: HostChoice::Best,
            label: String::new(),
            worktree: true,
            ..submit.clone()
        };
        assert_eq!(best.params().unwrap()["host"], "any");
        assert_eq!(best.params().unwrap()["spawn"]["worktree"], true);
        assert!(best.params().unwrap().get("label").is_none());
        assert!(
            SpawnSubmit {
                prompt: " ".into(),
                ..submit.clone()
            }
            .params()
            .is_err()
        );
        assert!(
            SpawnSubmit {
                cwd: "relative".into(),
                ..submit.clone()
            }
            .params()
            .is_err()
        );
        assert!(
            SpawnSubmit {
                provider: "x".into(),
                ..submit
            }
            .params()
            .is_err()
        );

        let (host, item) = parse_submitted(&json!({"host": "gpu-box",
            "item": {"id": "q_1", "state": "queued", "kind": "spawn"}}))
        .unwrap();
        assert_eq!(
            submitted_line(&host, &item, false),
            "Queued on gpu-box as q_1."
        );
        let (host, item) =
            parse_submitted(&json!({"item": {"id": "q_2", "state": "running"}})).unwrap();
        assert_eq!(
            submitted_line(&host, &item, false),
            "Started on this machine as q_2."
        );
        // Best fit names where it went and the peer's translated folder.
        let (host, item) = parse_submitted(&json!({"host": "mac",
            "item": {"id": "q_3", "state": "queued", "kind": "spawn",
                     "spawn": {"cwd": "/Users/dj/app"}, "source": {"originCwd": "/home/dj/app"}}}))
        .unwrap();
        assert_eq!(
            submitted_line(&host, &item, true),
            "Best fit chose mac: queued as q_3 in /Users/dj/app."
        );
        assert_eq!(item.what(), "Agent in /Users/dj/app (from /home/dj/app)");
        let (host, item) = parse_submitted(&json!({"host": "local",
            "item": {"id": "q_4", "state": "running", "spawn": {"cwd": "/home/dj/app"}}}))
        .unwrap();
        assert_eq!(
            submitted_line(&host, &item, true),
            "Best fit chose this machine: started as q_4."
        );
        assert!(parse_submitted(&json!({"host": "x"})).is_none());
    }

    #[test]
    fn a_stopped_agent_is_not_something_else() {
        // 32 GB, 10 of them in use, with one idle agent left. The CPU mean and
        // the ended agent's part of it.
        let after = |causes: &[&str], eases: bool, cpu: f64, ended: f64| {
            let machine = Resources::parse(&json!({
                "cpu": {"usagePct": 11.0, "usageAvgPct": cpu},
                "memory": {"totalMb": 32_000, "availableMb": 22_400},
                "overload": {"since": 1, "causes": causes, "memoryEases": eases},
                "sessions": {"live": 1, "working": 0,
                    "uses": {"cpuPct": 0.5, "memoryMb": 300, "endedCpuPct": ended},
                    "heaviest": [{"sessionId": "idle", "cpuPct": 0.5, "memoryMb": 300}]}}))
            .unwrap();
            assert!(machine.weighing().is_empty(), "the idle one is not it");
            assert_eq!(machine.together_line(), None);
            (
                machine.over_line(),
                machine.elsewhere_line(),
                machine.overload_line(),
            )
        };
        let (over, elsewhere, _) = after(&["cpu"], false, 95., 85.);
        assert!(over.unwrap().contains("have ended") && elsewhere.is_none());
        let (over, elsewhere, what) = after(&["cpu", "memory"], true, 95., 85.);
        assert!(over.unwrap().contains("have ended") && elsewhere.is_none());
        assert_eq!(what, "CPU 95% over a minute · memory back to 30% used");
        // Whoever gave it back, ended or not.
        let (over, elsewhere, what) = after(&["memory"], true, 40., 0.);
        assert!(over.unwrap().starts_with("Memory is free again.") && elsewhere.is_none());
        assert_eq!(what, "memory back to 30% used");
        // Free, and the system has not said so yet.
        let (over, elsewhere, what) = after(&["memory"], false, 40., 0.);
        assert_eq!((over, elsewhere), (None, None));
        assert_eq!(what, "memory under pressure");
        // Something else uses more: it is said, and what ended is named.
        let (over, elsewhere, _) = after(&["cpu"], false, 93., 40.);
        assert_eq!(over, None);
        assert_eq!(
            elsewhere.unwrap(),
            "Agents use 1% of the CPU, and ones that just ended used 40% of the CPU. \
             The rest is something else on this machine."
        );
        // About half each: neither is said.
        let (over, elsewhere, _) = after(&["cpu"], false, 95., 47.2);
        assert_eq!((over, elsewhere), (None, None));
    }

    #[test]
    fn an_overload_says_whose_use_it_is() {
        let sample = |agents: f64, overload: Value, heaviest: Value| {
            Resources::parse(&json!({
                "cpu": {"usageAvgPct": 96.0},
                "memory": {"totalMb": 32_000, "availableMb": 1_600},
                "overload": overload,
                "sessions": {"live": 1, "working": 1,
                    "uses": {"cpuPct": agents, "memoryMb": 3_200}, "heaviest": heaviest}}))
            .unwrap()
        };
        let agents = json!([
            {"sessionId": "a", "cpuPct": 61.5, "memoryMb": 6_246, "processes": 9,
             "programs": [{"name": "rustc", "count": 8}, {"name": "cargo", "count": 1}]},
            {"sessionId": "big", "cpuPct": null, "memoryMb": 1_600},
            {"sessionId": "idle", "cpuPct": 1.0, "memoryMb": 300}]);
        let cpu = json!({"since": 1, "causes": ["cpu"]});
        let own = sample(70., cpu.clone(), agents.clone());
        assert_eq!(own.overload_line(), "CPU 96% over a minute");
        assert_eq!(own.elsewhere_line(), None);
        let listed = own.weighing();
        assert_eq!(listed.len(), 2, "the idle one is left out");
        assert_eq!(listed[0].use_line(), "62% CPU · 6.1 GB");
        assert_eq!(listed[0].programs_line(), "8 rustc, cargo");
        assert_eq!(listed[1].use_line(), "1.6 GB");
        let other = sample(20., cpu.clone(), agents.clone());
        assert!(
            other
                .elsewhere_line()
                .unwrap()
                .starts_with("Agents use 20% of the CPU.")
        );
        let both = json!({"since": 1, "causes": ["cpu", "memory"]});
        let both = sample(70., both, agents.clone());
        assert_eq!(
            both.overload_line(),
            "CPU 96% over a minute · memory 95% used"
        );
        let memory = sample(70., json!({"since": 1, "causes": ["memory"]}), agents);
        assert!(
            memory
                .elsewhere_line()
                .unwrap()
                .starts_with("Agents use 10% of the memory.")
        );
        // Short of both, and agents hold one of them: stopping them helps.
        let mut held = both.clone();
        (held.agents_cpu_pct, held.agents_memory_mb) = (Some(10.), Some(20_000.));
        assert_eq!(held.elsewhere_line(), None);
        // Pressure with memory still free is not "40% used".
        let mut pressed = both.clone();
        pressed.memory_available_mb = Some(19_200.);
        assert_eq!(
            pressed.overload_line(),
            "CPU 96% over a minute · memory under pressure"
        );
        // Many agents, none large: listed, and never called something else.
        let small: Vec<Value> = (0..8)
            .map(|n| json!({"sessionId": format!("s{n}"), "cpuPct": 4.0, "memoryMb": 200}))
            .collect();
        let many = sample(80., cpu.clone(), json!(small));
        assert_eq!((many.weighing().len(), many.elsewhere_line()), (8, None));
        assert_eq!(
            many.together_line().unwrap(),
            "Many agents share it. Together they use 80% of the CPU."
        );
        assert_eq!(own.together_line(), None);
        // Nor does one that is a little larger hide the others.
        let mut mixed = many.clone();
        mixed.heaviest.as_mut().unwrap()[0].cpu_pct = Some(6.);
        assert_eq!(mixed.weighing().len(), 8);
        assert!(mixed.together_line().is_some());
        // Not measured yet is not "something else" either.
        let mut unmeasured = many.clone();
        unmeasured.agents_cpu_pct = None;
        assert_eq!(unmeasured.elsewhere_line(), None);
        assert_eq!(unmeasured.weighing().len(), 8);
        // Calm, nothing small is worth a row.
        let calm = sample(8., Value::Null, json!(small));
        assert!(calm.weighing().is_empty());
        // An older hub, or an engine that did not answer: unknown is not none.
        let unknown = sample(0., cpu, Value::Null);
        assert_eq!(
            (unknown.heaviest.is_none(), unknown.elsewhere_line()),
            (true, None)
        );
        assert_eq!(Resources::parse(&json!({})).unwrap().overload, None);
    }
}
