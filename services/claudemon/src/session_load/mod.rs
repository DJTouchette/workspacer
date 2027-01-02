//! What each session's agent uses of this machine, its builds, servers and
//! every other process it started included.
//!
//! **Whose is a process?** No one mark says so. A process group does not:
//! Claude Code gives every command it runs a group of its own. The parent
//! does not always: a server started in the background loses its parent and
//! goes to init. So a process belongs to a session when any of these holds,
//! and once it does it stays that session's until it exits:
//!
//! - it is an agent the engine started for the session ([`note_agent`]);
//! - the nearest of its ancestors that belongs to a session belongs to it;
//! - it shares a process group with one that does (never this engine's own).
//!
//! A pid alone names nothing for long, so everything remembered here is a pid
//! with the start time read beside it ([`Id`]).
//!
//! **What does it use?** CPU is the difference between two reads of the
//! process table, over the last minute. A build is hundreds of processes that
//! live shorter than the time between two reads; their time is found in the
//! parent that waited for them ([`table::Process::waited`]). Nothing is
//! measured until somebody asks ([`sample`]).
//!
//! Measuring only observes. A session's processes are ended in one case: a
//! person stopped it and asked for that ([`Leftovers`]).

mod end;
#[cfg(unix)]
mod files;
mod table;

pub(crate) use end::Leftovers;
#[cfg(unix)]
pub(crate) use files::written_in_terminal;
#[cfg(windows)]
pub(crate) use table::started;

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};
use table::Process;

/// CPU use is a mean of this long.
const WINDOW: Duration = Duration::from_secs(60);
/// Two reads closer than this say little about use, so the last one answers.
const SHORTEST: Duration = Duration::from_secs(1);
/// Programs named for one session.
const PROGRAMS: usize = 3;
const MB: u64 = 1024 * 1024;

/// A pid and its start: one process for good.
type Id = (u32, u64);

fn id(process: &Process) -> Id {
    (process.pid, process.started)
}

/// What one session's processes use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Load {
    pub id: String,
    /// CPU in use, in whole cores (2.5 is two and a half), as a mean of the
    /// last minute or since the agent started. `None` until measured.
    pub cpu_cores: Option<f64>,
    /// Memory that is its processes' own; shared program code is left out.
    pub memory_mb: u64,
    /// Processes running now.
    pub processes: usize,
    /// The programs that use most of it, heaviest first.
    pub programs: Vec<Program>,
}

/// The processes of one name in a session. A program's CPU includes what its
/// finished children used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Program {
    pub name: String,
    pub count: usize,
    pub cpu_cores: Option<f64>,
    pub memory_mb: u64,
}

/// The agent processes the engine started, by session. Apart from the
/// measuring state, so that starting an agent never waits for a read.
static AGENTS: Mutex<Vec<(Id, String)>> = Mutex::new(Vec::new());
static METER: Mutex<Option<Meter>> = Mutex::new(None);

/// The engine started, or picked up again, the process `pid` for `session`.
/// Call while the process cannot have been replaced: right after starting it.
pub(crate) fn note_agent(session: &str, pid: u32) {
    if let Some(process) = table::one(pid) {
        note(session, id(&process));
    }
}

/// [`note_agent`] for the agent `pid` of the shim `shim`. The shim outlives
/// its agent and goes on naming the pid, which may be a stranger's by then:
/// only the shim's own child counts.
pub(crate) fn note_shims_agent(session: &str, pid: u32, shim: u32) {
    if let Some(process) = table::one(pid).filter(|process| process.parent == shim) {
        note(session, id(&process));
    }
}

fn note(session: &str, id: Id) {
    let mut agents = AGENTS.lock().unwrap_or_else(|e| e.into_inner());
    agents.retain(|(known, _)| *known != id);
    agents.push((id, session.to_owned()));
}

/// Every session with processes on this machine and what they use, heaviest
/// first. Reads the process table: call it off the async workers.
pub fn sample() -> Vec<Load> {
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let meter = meter.get_or_insert_with(Meter::default);
    if meter
        .last
        .as_ref()
        .is_some_and(|last| last.at.elapsed() < SHORTEST)
    {
        return meter.loads.clone();
    }
    let agents = AGENTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if agents.is_empty() && meter.owners.is_empty() {
        // Nothing to look for; the next read starts afresh.
        *meter = Meter::default();
        return Vec::new();
    }
    let read = Read::new(Instant::now(), table::read());
    AGENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        // One noted since is not in this read.
        .retain(|(id, _)| read.has(*id) || !agents.iter().any(|(known, _)| known == id));
    meter.take(read, &agents, std::process::id(), table::memory);
    meter.loads.clone()
}

/// One read of the process table.
struct Read {
    at: Instant,
    processes: HashMap<u32, Process>,
}
impl Read {
    fn new(at: Instant, processes: Vec<Process>) -> Self {
        Self {
            at,
            processes: processes.into_iter().map(|p| (p.pid, p)).collect(),
        }
    }
    fn has(&self, id: Id) -> bool {
        self.get(id).is_some()
    }
    fn get(&self, (pid, started): Id) -> Option<&Process> {
        self.processes.get(&pid).filter(|p| p.started == started)
    }
    /// The process that started this one, if it still runs. A process cannot
    /// be older than its parent: then the parent's pid was reused.
    fn parent(&self, process: &Process) -> Option<&Process> {
        self.processes
            .get(&process.parent)
            .filter(|parent| parent.pid != process.pid && parent.started <= process.started)
    }
}

/// What a session used between two reads, in nanoseconds by program.
struct Reading {
    at: Instant,
    over: Duration,
    used: HashMap<String, u64>,
}

#[derive(Default)]
struct Meter {
    last: Option<Read>,
    /// Whose each process was at the last read.
    owners: HashMap<Id, String>,
    trails: HashMap<String, VecDeque<Reading>>,
    /// Time counted for children that were gone at the last read, whose
    /// parents had not shown it as collected yet.
    owed: HashMap<Id, u64>,
    loads: Vec<Load>,
}

impl Meter {
    fn take(
        &mut self,
        mut read: Read,
        agents: &[(Id, String)],
        engine: u32,
        memory: impl Fn(u32) -> Option<u64>,
    ) {
        // Some systems no longer tell an exited process's time. It counted
        // up to here, and is subtracted again once its parent collects it.
        if let Some(last) = &self.last {
            for process in read.processes.values_mut().filter(|p| p.exited) {
                if let Some(before) = last.get(id(process)) {
                    process.cpu = process.cpu.max(before.cpu);
                    process.waited = process.waited.max(before.waited);
                }
            }
        }
        let owners = owners(&read, agents, &self.owners, engine);
        let mut held: HashMap<&str, Vec<&Process>> = HashMap::new();
        for (id, session) in &owners {
            held.entry(session)
                .or_default()
                .extend(read.get(*id).filter(|p| !p.exited));
        }

        let over = |last: &Read| read.at.saturating_duration_since(last.at);
        // A mean over a longer time than that says nothing about now, so
        // measuring starts again.
        if self.last.as_ref().is_some_and(|last| over(last) > WINDOW) {
            self.last = None;
            self.trails.clear();
            self.owed.clear();
        }
        if let Some(last) = &self.last {
            let over = over(last);
            let (used, owed) = used(last, &read, &self.owed);
            self.owed = owed;
            let mut by_session: HashMap<&str, HashMap<String, u64>> = HashMap::new();
            for (id, session) in &owners {
                let programs = by_session.entry(session).or_default();
                if let (Some(process), Some(used)) = (read.get(*id), used.get(id)) {
                    *programs.entry(process.name.clone()).or_default() += used;
                }
            }
            for (session, used) in by_session {
                let trail = self.trails.entry(session.to_owned()).or_default();
                trail.push_back(Reading {
                    at: read.at,
                    over,
                    used,
                });
                while trail
                    .front()
                    .is_some_and(|r| read.at.saturating_duration_since(r.at) >= WINDOW)
                {
                    trail.pop_front();
                }
            }
        }
        self.trails
            .retain(|session, _| held.contains_key(session.as_str()));

        let mut loads: Vec<Load> = held
            .into_iter()
            .filter(|(_, processes)| !processes.is_empty())
            .map(|(session, processes)| {
                load(session, &processes, self.trails.get(session), &memory)
            })
            .collect();
        loads.sort_by(|a, b| {
            b.cpu_cores
                .unwrap_or(0.0)
                .total_cmp(&a.cpu_cores.unwrap_or(0.0))
                .then(b.memory_mb.cmp(&a.memory_mb))
                .then(a.id.cmp(&b.id))
        });
        self.loads = loads;
        self.owners = owners;
        self.last = Some(read);
    }
}

fn load(
    session: &str,
    processes: &[&Process],
    trail: Option<&VecDeque<Reading>>,
    memory: &impl Fn(u32) -> Option<u64>,
) -> Load {
    let seconds: f64 = trail
        .into_iter()
        .flatten()
        .map(|reading| reading.over.as_secs_f64())
        .sum();
    let mean = |nanoseconds: u64| {
        (seconds > 0.0).then(|| (nanoseconds as f64 / 1e9 / seconds * 100.0).round() / 100.0)
    };
    let mut used: HashMap<&str, u64> = HashMap::new();
    for (name, nanoseconds) in trail.into_iter().flatten().flat_map(|r| &r.used) {
        *used.entry(name).or_default() += nanoseconds;
    }
    // Count, bytes.
    let mut running: HashMap<&str, (usize, u64)> = HashMap::new();
    for process in processes {
        let (count, bytes) = running.entry(&process.name).or_default();
        *count += 1;
        *bytes += memory(process.pid).unwrap_or(0);
    }
    let bytes: u64 = running.values().map(|(_, bytes)| bytes).sum();
    let mut programs: Vec<Program> = running
        .into_iter()
        .map(|(name, (count, bytes))| Program {
            name: name.to_owned(),
            count,
            cpu_cores: mean(used.get(name).copied().unwrap_or(0)),
            memory_mb: bytes / MB,
        })
        .collect();
    programs.sort_by(|a, b| {
        b.cpu_cores
            .unwrap_or(0.0)
            .total_cmp(&a.cpu_cores.unwrap_or(0.0))
            .then(b.memory_mb.cmp(&a.memory_mb))
            .then(a.name.cmp(&b.name))
    });
    programs.truncate(PROGRAMS);
    Load {
        id: session.to_owned(),
        cpu_cores: mean(used.values().sum()),
        memory_mb: bytes / MB,
        processes: processes.len(),
        programs,
    }
}

/// Whose each process is; see the module docs for the rules.
fn owners(
    read: &Read,
    agents: &[(Id, String)],
    before: &HashMap<Id, String>,
    engine: u32,
) -> HashMap<Id, String> {
    // The engine and what runs it are no session's, also when an agent
    // started them: a session's use, and stopping it, must not reach them.
    let mut host: HashSet<u32> = HashSet::from([engine]);
    let mut above = read.processes.get(&engine).and_then(|p| read.parent(p));
    while let Some(process) = above.filter(|process| host.insert(process.pid)) {
        above = read.parent(process);
    }
    let mut owners: HashMap<Id, String> = before
        .iter()
        .chain(agents.iter().map(|(id, session)| (id, session)))
        .filter(|(id, _)| read.has(**id) && !host.contains(&id.0))
        .map(|(id, session)| (*id, session.clone()))
        .collect();
    let engine_group = read.processes.get(&engine).map_or(0, |p| p.group);
    // Oldest first, so that whose a shared group is never depends on the
    // order of a map.
    let mut processes: Vec<&Process> = read.processes.values().collect();
    processes.retain(|p| !host.contains(&p.pid));
    processes.sort_by_key(|p| (p.started, p.pid));
    loop {
        let known = owners.len();
        let mut no_ones: HashSet<u32> = HashSet::new();
        for process in &processes {
            let mut line = Vec::new();
            let mut at = Some(*process);
            let owner = loop {
                let Some(process) = at else { break None };
                if let Some(owner) = owners.get(&id(process)) {
                    break Some(owner.clone());
                }
                // Whatever the engine started that is not an agent (git, a
                // version check) is no session's.
                if host.contains(&process.pid)
                    || no_ones.contains(&process.pid)
                    || line.len() > read.processes.len()
                {
                    break None;
                }
                line.push(process);
                at = read.parent(process);
            };
            for process in line {
                match &owner {
                    Some(owner) => {
                        owners.insert(id(process), owner.clone());
                    }
                    None => {
                        no_ones.insert(process.pid);
                    }
                }
            }
        }
        let mut groups: HashMap<u32, String> = HashMap::new();
        for process in &processes {
            // 0 and 1 are the system's.
            if process.group > 1 && process.group != engine_group {
                if let Some(owner) = owners.get(&id(process)) {
                    groups.entry(process.group).or_insert_with(|| owner.clone());
                }
            }
        }
        for process in &processes {
            if let Some(owner) = groups.get(&process.group) {
                owners.entry(id(process)).or_insert_with(|| owner.clone());
            }
        }
        // One found by its group can have children in others.
        if owners.len() == known {
            return owners;
        }
    }
}

/// The CPU time each process used between two reads, with that of children
/// it collected meanwhile; and what is still owed (see [`Meter::owed`]).
///
/// A read takes a while: a child can be gone when its turn comes and not yet
/// be in what its parent, read before, had collected. What was counted of it
/// is then subtracted at the next read; no later, because some parents never
/// collect.
fn used(last: &Read, read: &Read, owed: &HashMap<Id, u64>) -> (HashMap<Id, u64>, HashMap<Id, u64>) {
    // What a parent collects is a child's whole life, of which the part up
    // to the last read was counted while it ran.
    let mut counted: HashMap<Id, u64> = HashMap::new();
    for process in last.processes.values().filter(|p| !read.has(id(p))) {
        let mut at = last.parent(process);
        let mut steps = 0;
        while let Some(parent) = at {
            if read.has(id(parent)) {
                // With what it had not shown as collected itself.
                *counted.entry(id(parent)).or_default() +=
                    process.cpu + process.waited + owed.get(&id(process)).copied().unwrap_or(0);
                break;
            }
            steps += 1;
            if steps > last.processes.len() {
                break;
            }
            at = last.parent(parent);
        }
    }
    let mut still_owed = HashMap::new();
    let used = read
        .processes
        .values()
        .map(|process| {
            let id = id(process);
            let used = match last.get(id) {
                Some(before) => {
                    let collected = process.waited.saturating_sub(before.waited);
                    let of = |map: &HashMap<Id, u64>| map.get(&id).copied().unwrap_or(0);
                    let collected_now = collected.saturating_sub(of(owed));
                    let left = of(&counted).saturating_sub(collected_now);
                    if left > 0 {
                        still_owed.insert(id, left);
                    }
                    process.cpu.saturating_sub(before.cpu)
                        + collected_now.saturating_sub(of(&counted))
                }
                // It started since.
                None => process.cpu + process.waited,
            };
            (id, used)
        })
        .collect();
    (used, still_owed)
}

#[cfg(test)]
mod tests;
