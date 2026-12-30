//! When a machine is overloaded, and which of its sessions use it most: the
//! `overload` and `sessions` members of `hosts.resources`.
//!
//! Apart from the work queue's gate (`host_resources::gate_reasons`), whose
//! limits say when *new work waits* and are the owner's to set as low as they
//! like. Overloaded is a fact about the machine, so its limits are fixed. It
//! only informs: nothing is stopped, slowed or refused because of it.
use super::host_resources::Sample;
use claudemon::session_load::Load;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// CPU use over the last minute, in percent, that starts an overload, and
/// what it has to fall below again to end it.
const CPU_FROM: f64 = 90.0;
const CPU_UNTIL: f64 = 80.0;
/// Once what filled the machine has ended, the last minute's mean says so
/// late. Then this little use, for so many samples (15 s), ends it too. A
/// build that pauses is no such end: it would warn on and off all day.
const CPU_CALM: f64 = 50.0;
const CALM_SAMPLES: u32 = 3;
/// Memory is short below this share of the total, in percent, but never
/// while there is this much of it: 5% of a large machine is plenty.
const MEMORY_SHARE: f64 = 5.0;
const MEMORY_PLENTY_MB: f64 = 4096.0;
/// Linux: the share of time something waited for memory (PSI "some avg10").
const MEMORY_PRESSURE: f64 = 25.0;
/// Memory is free again with this many times the room that counts as short,
/// so that a machine at the edge is not called free every other sample.
const MEMORY_ROOM: f64 = 2.0;
/// Samples in a row before memory counts as short (15 s): one large
/// allocation is not an overload. CPU use is a one-minute mean already.
const MEMORY_SAMPLES: u32 = 3;
/// Samples in a row without a cause that end it (30 s), so that a machine at
/// the edge does not warn on and off.
const CLEAR_SAMPLES: u32 = 6;
/// Sessions listed.
const HEAVIEST: usize = 5;
/// How long the engine's last answer holds: an overloaded machine answers
/// late.
const LOADS_KEPT: Duration = Duration::from_secs(60);
/// The machine's CPU use is a mean of this long, and so is a session's.
const MEAN: Duration = Duration::from_secs(60);

/// One thing the machine is short of. It holds until enough samples in a row
/// say it is over.
#[derive(Default)]
struct Cause {
    /// Samples in a row against its state now.
    against: u32,
    holds: bool,
}
impl Cause {
    /// `now`: whether this sample shows it; `None` when it does not measure
    /// it, which changes nothing.
    fn note(&mut self, now: Option<bool>, enough: u32) {
        match now {
            Some(now) if now != self.holds => self.against += 1,
            Some(_) => self.against = 0,
            None => return,
        }
        if self.against >= if self.holds { CLEAR_SAMPLES } else { enough } {
            self.holds = !self.holds;
            self.against = 0;
        }
    }
}

/// What the samples so far say.
#[derive(Default)]
pub(crate) struct Overload {
    cpu: Cause,
    memory: Cause,
    /// Samples in a row with little CPU use since sessions ended.
    calm: u32,
    /// Memory still counts as short, but has been free again since.
    memory_eases: bool,
    since: Option<i64>,
}
impl Overload {
    /// Take in a sample. Returns whether what there is to say changed.
    pub(crate) fn note(&mut self, sample: &Sample, loads: &Loads) -> bool {
        self.note_ended(sample, loads.ended_pct(sample.cores).unwrap_or(0.0))
    }

    /// `ended_pct`: what sessions that have ended account for in the sample's
    /// one-minute mean.
    fn note_ended(&mut self, sample: &Sample, ended_pct: f64) -> bool {
        let before = (self.causes(), self.memory_eases);
        let cpu_limit = if self.cpu.holds { CPU_UNTIL } else { CPU_FROM };
        self.cpu
            .note(sample.usage_avg_pct.map(|usage| usage >= cpu_limit), 1);
        // By the third calm sample a quarter of the mean's minute is calm, so
        // it cannot start again at once.
        let goes_on = sample.usage_avg_pct.map(|usage| usage - ended_pct);
        match sample.usage_pct.zip(goes_on) {
            Some((now, goes_on)) if now < CPU_CALM && goes_on < CPU_CALM => self.calm += 1,
            Some(_) => self.calm = 0,
            None => {}
        }
        if self.calm >= CALM_SAMPLES {
            self.cpu = Cause::default();
        }
        let short = memory_short(sample);
        self.memory.note(short, MEMORY_SAMPLES);
        self.memory_eases = self.memory.holds
            && short != Some(true)
            && (self.memory_eases || self.memory_roomy(sample));
        let causes = self.causes();
        self.since = (!causes.is_empty()).then(|| self.since.unwrap_or(sample.sampled_at));
        (causes, self.memory_eases) != before
    }

    fn causes(&self) -> Vec<&'static str> {
        [(&self.cpu, "cpu"), (&self.memory, "memory")]
            .into_iter()
            .filter_map(|(cause, name)| cause.holds.then_some(name))
            .collect()
    }

    fn memory_roomy(&self, sample: &Sample) -> bool {
        if sample.memory_critical.is_some() {
            // No figure to take a margin from: a second sample in a row.
            return self.memory.against >= 2;
        }
        let room = memory_left(sample).is_none_or(|(left, limit)| left >= limit * MEMORY_ROOM);
        room && { sample.memory_pressure }.is_none_or(|p| p < MEMORY_PRESSURE / MEMORY_ROOM)
    }

    /// `null` while the machine is not overloaded.
    pub(crate) fn wire(&self) -> Value {
        self.since.map_or(Value::Null, |since| {
            json!({"since": since, "causes": self.causes(),
                       "memoryEases": self.memory_eases})
        })
    }

    /// Memory is what runs short, and CPU does not.
    pub(crate) fn memory_only(&self) -> bool {
        self.memory.holds && !self.cpu.holds
    }
}

/// The memory available, and what it is short below, in MB.
fn memory_left(sample: &Sample) -> Option<(f64, f64)> {
    let total = sample.memory_total_mb.filter(|total| *total > 0)? as f64;
    let limit = (total * MEMORY_SHARE / 100.0).min(MEMORY_PLENTY_MB);
    Some((sample.memory_available_mb? as f64, limit))
}

fn memory_short(sample: &Sample) -> Option<bool> {
    if sample.memory_critical.is_some() {
        return sample.memory_critical;
    }
    let left = memory_left(sample).map(|(left, limit)| left < limit);
    let pressed = sample.memory_pressure.map(|p| p >= MEMORY_PRESSURE);
    match (left, pressed) {
        (None, None) => None,
        (left, pressed) => Some(left == Some(true) || pressed == Some(true)),
    }
}

/// The engine's last word on what each session uses.
#[derive(Default)]
pub(crate) struct Loads {
    last: Option<(Instant, Vec<Load>)>,
    /// When each session in `last` was first there.
    since: HashMap<String, Instant>,
    /// Those that ended in the last minute.
    ended: Vec<Ended>,
}

struct Ended {
    at: Instant,
    ran: Duration,
    /// What it used, as a mean of its last minute or of all it ran.
    cores: f64,
}
impl Ended {
    /// Its part of the machine's mean over the minute that ends `now`.
    fn cores_in_mean(&self, now: Instant) -> f64 {
        let left = MEAN.saturating_sub(now.duration_since(self.at));
        self.cores * self.ran.min(left).as_secs_f64() / MEAN.as_secs_f64()
    }
}

/// Cores as a share of the whole machine, in percent.
fn share(in_use: Option<f64>, cores: Option<u64>) -> Option<f64> {
    let cores = cores.filter(|cores| *cores > 0)? as f64;
    Some(((in_use? / cores * 1000.0).round() / 10.0).min(100.0))
}

impl Loads {
    pub(crate) fn set(&mut self, loads: Vec<Load>) {
        self.set_at(Instant::now(), loads);
    }

    fn set_at(&mut self, now: Instant, loads: Vec<Load>) {
        self.ended
            .retain(|ended| now.duration_since(ended.at) < MEAN);
        let before = { self.last.take() }
            .filter(|(at, _)| now.duration_since(*at) < LOADS_KEPT)
            .map_or(Vec::new(), |(_, before)| before);
        for load in before {
            if loads.iter().any(|now| now.id == load.id) {
                continue;
            }
            let since = self.since.get(&load.id).copied().unwrap_or(now);
            self.ended.push(Ended {
                at: now,
                ran: now.duration_since(since),
                cores: load.cpu_cores.unwrap_or(0.0),
            });
        }
        let started = |load: &Load| self.since.get(&load.id).copied().unwrap_or(now);
        self.since = { loads.iter() }
            .map(|load| (load.id.clone(), started(load)))
            .collect();
        self.last = Some((now, loads));
    }

    /// What sessions that have ended account for in the machine's one-minute
    /// CPU mean, in percent of the machine. One that runs again starts afresh
    /// with the engine, so its earlier part stays here.
    pub(crate) fn ended_pct(&self, cores: Option<u64>) -> Option<f64> {
        self.ended_pct_at(Instant::now(), cores)
    }

    fn ended_pct_at(&self, now: Instant, cores: Option<u64>) -> Option<f64> {
        let used = self.ended.iter().map(|ended| ended.cores_in_mean(now));
        share(Some(used.sum()), cores)
    }

    /// What all sessions use, and the heaviest of them, for `sessions`:
    /// `null` when unknown. CPU is a share of the whole machine, as the
    /// machine's own use is.
    pub(crate) fn wire(&self, cores: Option<u64>, by_memory: bool) -> (Value, Value) {
        let known = self
            .last
            .as_ref()
            .filter(|(at, _)| at.elapsed() < LOADS_KEPT);
        let Some((_, loads)) = known else {
            return (Value::Null, Value::Null);
        };
        let share = |in_use| share(in_use, cores);
        let mut heaviest: Vec<&Load> = loads.iter().collect();
        let cpu = |load: &Load| load.cpu_cores.unwrap_or(0.0);
        heaviest.sort_by(|a, b| {
            let by_cpu = cpu(b).total_cmp(&cpu(a));
            let memory = b.memory_mb.cmp(&a.memory_mb);
            if by_memory {
                memory.then(by_cpu)
            } else {
                by_cpu.then(memory)
            }
        });
        let listed: Vec<Value> = heaviest
            .into_iter()
            .take(HEAVIEST)
            .map(|load| {
                let programs: Vec<Value> = load
                    .programs
                    .iter()
                    .map(|program| {
                        json!({
                            "name": program.name,
                            "count": program.count,
                            "cpuPct": share(program.cpu_cores),
                            "memoryMb": program.memory_mb,
                        })
                    })
                    .collect();
                json!({
                    "sessionId": load.id,
                    "cpuPct": share(load.cpu_cores),
                    "memoryMb": load.memory_mb,
                    "processes": load.processes,
                    "programs": programs,
                })
            })
            .collect();
        // Unknown only while none is measured: no sessions use nothing.
        let measured: Vec<f64> = loads.iter().filter_map(|load| load.cpu_cores).collect();
        let in_use =
            (loads.is_empty() || !measured.is_empty()).then(|| measured.iter().sum::<f64>());
        let total = json!({
            "cpuPct": share(in_use),
            "memoryMb": loads.iter().map(|load| load.memory_mb).sum::<u64>(),
            "endedCpuPct": self.ended_pct(cores),
        });
        (total, json!(listed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudemon::session_load::Program;

    fn cpu(at: i64, usage: Option<f64>) -> Sample {
        Sample {
            sampled_at: at,
            usage_avg_pct: usage,
            ..Default::default()
        }
    }

    #[test]
    fn a_busy_minute_starts_an_overload_and_half_a_quiet_one_ends_it() {
        let mut overload = Overload::default();
        assert!(!overload.note_ended(&cpu(1, None), 0.0));
        assert!(!overload.note_ended(&cpu(2, Some(89.0)), 0.0));
        assert_eq!(overload.wire(), Value::Null);
        assert!(overload.note_ended(&cpu(3, Some(90.0)), 0.0));
        assert_eq!(
            overload.wire(),
            json!({"since": 3, "causes": ["cpu"], "memoryEases": false})
        );
        // Just under the limit it goes on, and a reading that is missing or
        // high again starts the quiet spell over or leaves it as it is.
        for at in 4..40 {
            assert!(!overload.note_ended(&cpu(at, Some(81.0)), 0.0));
        }
        for usage in [Some(50.0), None, Some(50.0), Some(85.0)] {
            assert!(!overload.note_ended(&cpu(40, usage), 0.0));
        }
        for at in 41..46 {
            assert!(!overload.note_ended(&cpu(at, Some(50.0)), 0.0), "{at}");
        }
        assert_eq!(overload.wire()["since"], 3);
        assert!(overload.note_ended(&cpu(46, Some(50.0)), 0.0));
        assert_eq!(overload.wire(), Value::Null);
    }

    /// Feeds an overload CPU readings as the monitor means them, over the
    /// last twelve, and says whether it holds after each.
    fn readings(overload: &mut Overload, readings: &[(f64, f64)]) -> Vec<bool> {
        let mut held = Vec::new();
        for ix in 0..readings.len() {
            let last = &readings[(ix + 1).saturating_sub(12)..=ix];
            let mean = last.iter().map(|(usage, _)| usage).sum::<f64>() / last.len() as f64;
            let sample = Sample {
                sampled_at: 1,
                usage_pct: Some(readings[ix].0),
                usage_avg_pct: (last.len() >= 6).then_some(mean),
                ..Default::default()
            };
            overload.note_ended(&sample, readings[ix].1);
            held.push(!overload.wire().is_null());
        }
        held
    }

    #[test]
    fn a_stop_ends_it_soon() {
        // The ended one's part of the mean leaves with its minute.
        let ended = |ix: usize| 85.0 * (1.0 - ix as f64 / 12.0);
        let mut samples = vec![(100.0, 0.0); 20];
        samples.extend((0..3).map(|ix| (11.0, ended(ix))));
        // Something new fills the machine: not before the mean says so.
        samples.extend((3..11).map(|ix| (100.0, ended(ix))));
        let held = readings(&mut Overload::default(), &samples);
        assert_eq!(held[19..23], [true, true, true, false]);
        assert!(held[23..].iter().all(|held| !held), "{held:?}");
        // Half the load goes on, below the limit.
        let mut half = vec![(95.0, 0.0); 20];
        half.extend((0..3).map(|ix| (45.0, 50.0 * (1.0 - ix as f64 / 12.0))));
        assert_eq!(
            readings(&mut Overload::default(), &half).last(),
            Some(&false)
        );
        // The rest still fills it.
        let mut full = vec![(100.0, 0.0); 20];
        full.extend((0..12).map(|ix| (92.0, 8.0 * (1.0 - ix as f64 / 12.0))));
        assert_eq!(
            readings(&mut Overload::default(), &full).last(),
            Some(&true)
        );
    }

    #[test]
    fn a_build_with_quiet_phases_warns_once() {
        let round = [vec![(100.0, 0.0); 18], vec![(30.0, 0.0); 3]].concat();
        let held = readings(&mut Overload::default(), &round.repeat(12));
        let changes = held.windows(2).filter(|pair| pair[0] != pair[1]);
        assert_eq!(changes.count(), 1);
    }

    #[test]
    fn what_an_ended_session_used_counts_until_its_minute_is_over() {
        let load = |id: &str, cores: f64| Load {
            id: id.into(),
            cpu_cores: Some(cores),
            memory_mb: 1,
            processes: 1,
            programs: Vec::new(),
        };
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut loads = Loads::default();
        let ended = |loads: &Loads, seconds| loads.ended_pct_at(at(seconds), Some(8)).unwrap();
        let idle = || load("idle", 0.0);
        loads.set_at(at(0), vec![load("build", 6.0), idle()]);
        loads.set_at(at(50), vec![load("build", 6.0), idle()]);
        assert_eq!(ended(&loads, 50), 0.0);
        loads.set_at(at(100), vec![idle()]);
        assert_eq!(ended(&loads, 100), 75.0);
        assert_eq!(ended(&loads, 130), 37.5);
        assert_eq!(ended(&loads, 160), 0.0);
        // Running again, it is measured afresh: the part before still counts.
        loads.set_at(at(130), vec![load("build", 1.0), idle()]);
        assert_eq!(ended(&loads, 130), 37.5);
        // It made up only as much of the minute as it ran.
        loads.set_at(at(145), vec![load("build", 8.0), idle()]);
        loads.set_at(at(161), vec![idle()]);
        assert_eq!(ended(&loads, 161), 51.7);
    }

    #[test]
    fn free_memory_is_said_before_the_overload_is_over() {
        // Of 32 GB, 1600 MB is the limit.
        let left = |left, pressure| Sample {
            sampled_at: 1,
            memory_total_mb: Some(32_000),
            memory_available_mb: Some(left),
            memory_pressure: pressure,
            ..Default::default()
        };
        let mut overload = Overload::default();
        let mut eases = |sample: &Sample| {
            let changed = overload.note_ended(sample, 0.0);
            let eases = overload.wire()["memoryEases"].as_bool();
            (eases, changed)
        };
        assert_eq!(eases(&left(1_500, None)), (None, false));
        assert_eq!(eases(&left(1_500, None)), (None, false));
        assert_eq!(eases(&left(1_500, None)), (Some(false), true));
        // At the edge there is nothing new to say.
        for at in [1_700, 1_500, 1_700, 1_500, 1_700] {
            assert_eq!(eases(&left(at, None)), (Some(false), false), "{at}");
        }
        // Pressure fades some seconds later than the memory is free.
        assert_eq!(eases(&left(20_000, Some(40.0))), (Some(false), false));
        assert_eq!(eases(&left(20_000, Some(20.0))), (Some(false), false));
        assert_eq!(eases(&left(20_000, Some(5.0))), (Some(true), true));
        // It stays said until memory is short again.
        assert_eq!(eases(&left(1_700, None)), (Some(true), false));
        assert_eq!(eases(&left(1_500, None)), (Some(false), true));

        let mac = |critical| Sample {
            sampled_at: 1,
            memory_critical: Some(critical),
            ..Default::default()
        };
        let mut overload = Overload::default();
        let samples = [true, true, true, false, false];
        let eased = samples.map(|critical| {
            overload.note_ended(&mac(critical), 0.0);
            overload.wire()["memoryEases"] == true
        });
        assert_eq!(eased, [false, false, false, false, true]);
    }

    #[test]
    fn a_stop_shows_in_what_is_sent_and_ends_the_overload() {
        let load = Load {
            id: "a".into(),
            cpu_cores: Some(4.0),
            memory_mb: 700,
            processes: 1,
            programs: Vec::new(),
        };
        let now = Instant::now();
        let Some(earlier) = now.checked_sub(Duration::from_secs(120)) else {
            return;
        };
        let mut loads = Loads::default();
        loads.set_at(earlier, vec![load.clone()]);
        loads.set_at(earlier + Duration::from_secs(50), vec![load.clone()]);
        loads.set_at(earlier + Duration::from_secs(100), vec![load]);
        loads.set_at(now, Vec::new());
        let uses = loads.wire(Some(8), false).0;
        assert!(uses["endedCpuPct"].as_f64().unwrap() > 45.0, "{uses}");
        assert_eq!(uses["cpuPct"], 0.0);
        let sample = |now, mean| Sample {
            cores: Some(8),
            usage_pct: Some(now),
            usage_avg_pct: Some(mean),
            ..Default::default()
        };
        let mut overload = Overload::default();
        overload.note(&sample(97.0, 97.0), &loads);
        for mean in [92.0, 88.0, 85.0] {
            assert!(!overload.wire().is_null());
            overload.note(&sample(40.0, mean), &loads);
        }
        assert_eq!(overload.wire(), Value::Null);
    }

    #[test]
    fn short_memory_must_last_and_keeps_the_first_causes_start() {
        let memory = |at, total, left, pressure| Sample {
            sampled_at: at,
            usage_avg_pct: Some(if at >= 5 { 95.0 } else { 10.0 }),
            memory_total_mb: Some(total),
            memory_available_mb: Some(left),
            memory_pressure: pressure,
            ..Default::default()
        };
        let mut overload = Overload::default();
        assert!(!overload.note_ended(&memory(1, 16_000, 700, None), 0.0));
        assert!(!overload.note_ended(&memory(2, 16_000, 700, None), 0.0));
        assert!(overload.note_ended(&memory(3, 16_000, 700, None), 0.0));
        assert!(overload.memory_only());
        assert_eq!(
            overload.wire(),
            json!({"since": 3, "causes": ["memory"], "memoryEases": false})
        );
        assert!(overload.note_ended(&memory(5, 16_000, 700, None), 0.0));
        assert_eq!(
            overload.wire(),
            json!({"since": 3, "causes": ["cpu", "memory"], "memoryEases": false})
        );
        assert!(!overload.memory_only());
        // 5% of a very large machine is not short, stalling is.
        assert_eq!(memory_short(&memory(1, 512_000, 6_000, None)), Some(false));
        assert_eq!(
            memory_short(&memory(1, 512_000, 90_000, Some(40.0))),
            Some(true)
        );
        assert_eq!(memory_short(&Sample::default()), None);
        // A Mac's own word goes before its count of available memory.
        let mac = Sample {
            memory_critical: Some(false),
            ..memory(1, 16_000, 0, None)
        };
        assert_eq!(memory_short(&mac), Some(false));
    }

    #[test]
    fn the_heaviest_sessions_lead_by_what_the_machine_is_short_of() {
        let load = |id: &str, cores: Option<f64>, memory_mb: u64| Load {
            id: id.into(),
            cpu_cores: cores,
            memory_mb,
            processes: 3,
            programs: vec![Program {
                name: "rustc".into(),
                count: 2,
                cpu_cores: cores,
                memory_mb,
            }],
        };
        let mut loads = Loads::default();
        assert_eq!(loads.wire(Some(8), false), (Value::Null, Value::Null));
        loads.set(vec![
            load("build", Some(6.0), 2_000),
            load("model", Some(0.5), 9_000),
            load("new", None, 10),
        ]);
        let (total, listed) = loads.wire(Some(8), false);
        assert_eq!(
            total,
            json!({"cpuPct": 81.3, "endedCpuPct": 0.0, "memoryMb": 11_010})
        );
        assert_eq!(
            listed[0],
            json!({"sessionId": "build", "cpuPct": 75.0, "memoryMb": 2_000, "processes": 3,
                   "programs": [{"name": "rustc", "count": 2, "cpuPct": 75.0, "memoryMb": 2_000}]})
        );
        assert_eq!(listed[2]["cpuPct"], Value::Null, "unknown is not zero");
        let ids = |listed: Value| -> Vec<String> {
            let rows = listed.as_array().unwrap().iter();
            rows.map(|row| row["sessionId"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(ids(listed), ["build", "model", "new"]);
        assert_eq!(ids(loads.wire(Some(8), true).1), ["model", "build", "new"]);
        assert_eq!(
            loads.wire(None, false).0,
            json!({"cpuPct": null, "endedCpuPct": null, "memoryMb": 11_010})
        );
        // No sessions is an answer.
        let mut none = Loads::default();
        none.set(Vec::new());
        assert_eq!(
            none.wire(Some(8), false),
            (
                json!({"cpuPct": 0.0, "endedCpuPct": 0.0, "memoryMb": 0}),
                json!([])
            )
        );
        let many = (0..9).map(|n| load(&n.to_string(), Some(1.0), n)).collect();
        loads.set(many);
        assert_eq!(ids(loads.wire(Some(8), false).1).len(), HEAVIEST);
    }
}
