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
use std::time::{Duration, Instant};

/// CPU use over the last minute, in percent, that starts an overload, and
/// what it has to fall below again to end it.
const CPU_FROM: f64 = 90.0;
const CPU_UNTIL: f64 = 80.0;
/// Whole samples below this (15 s) end it too: once the load is gone, the
/// last minute's mean says so late. By then a quarter of that minute is calm,
/// so the mean cannot start it again at once.
const CPU_CALM: f64 = 50.0;
const CALM_SAMPLES: u32 = 3;
/// Memory is short below this share of the total, in percent, but never
/// while there is this much of it: 5% of a large machine is plenty.
const MEMORY_SHARE: f64 = 5.0;
const MEMORY_PLENTY_MB: f64 = 4096.0;
/// Linux: the share of time something waited for memory (PSI "some avg10").
const MEMORY_PRESSURE: f64 = 25.0;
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
    /// Samples in a row with little CPU use.
    calm: u32,
    since: Option<i64>,
}
impl Overload {
    /// Take in a sample. Returns whether what there is to say changed.
    pub(crate) fn note(&mut self, sample: &Sample) -> bool {
        let before = self.causes();
        let cpu_limit = if self.cpu.holds { CPU_UNTIL } else { CPU_FROM };
        self.cpu
            .note(sample.usage_avg_pct.map(|usage| usage >= cpu_limit), 1);
        match sample.usage_pct {
            Some(usage) if usage < CPU_CALM => self.calm += 1,
            Some(_) => self.calm = 0,
            None => {}
        }
        if self.calm >= CALM_SAMPLES {
            self.cpu = Cause::default();
        }
        self.memory.note(memory_short(sample), MEMORY_SAMPLES);
        let causes = self.causes();
        self.since = (!causes.is_empty()).then(|| self.since.unwrap_or(sample.sampled_at));
        causes != before
    }

    fn causes(&self) -> Vec<&'static str> {
        [(&self.cpu, "cpu"), (&self.memory, "memory")]
            .into_iter()
            .filter_map(|(cause, name)| cause.holds.then_some(name))
            .collect()
    }

    /// `null` while the machine is not overloaded.
    pub(crate) fn wire(&self) -> Value {
        self.since.map_or(
            Value::Null,
            |since| json!({"since": since, "causes": self.causes()}),
        )
    }

    /// Memory is what runs short, and CPU does not.
    pub(crate) fn memory_only(&self) -> bool {
        self.memory.holds && !self.cpu.holds
    }
}

fn memory_short(sample: &Sample) -> Option<bool> {
    if sample.memory_critical.is_some() {
        return sample.memory_critical;
    }
    let left = sample
        .memory_available_mb
        .zip(sample.memory_total_mb.filter(|total| *total > 0))
        .map(|(left, total)| {
            let limit = (total as f64 * MEMORY_SHARE / 100.0).min(MEMORY_PLENTY_MB);
            (left as f64) < limit
        });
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
    /// Sessions that ended, since when, and the cores they used until then.
    ended: Vec<(Instant, String, f64)>,
}
impl Loads {
    pub(crate) fn set(&mut self, loads: Vec<Load>) {
        self.set_at(Instant::now(), loads);
    }

    fn set_at(&mut self, now: Instant, loads: Vec<Load>) {
        let runs = |id: &str| loads.iter().any(|load| load.id == id);
        self.ended
            .retain(|(at, id, _)| now.duration_since(*at) < MEAN && !runs(id));
        if let Some((at, before)) = self.last.take()
            && now.duration_since(at) < LOADS_KEPT
        {
            let gone = before.into_iter().filter(|load| !runs(&load.id));
            self.ended
                .extend(gone.filter_map(|load| Some((now, load.id, load.cpu_cores?))));
        }
        self.last = Some((now, loads));
    }

    /// The cores that ended sessions account for in the last minute's mean:
    /// less and less of it is from before they ended.
    fn ended_cores(&self, now: Instant) -> f64 {
        let ended = self.ended.iter().map(|(at, _, cores)| {
            let since = now.duration_since(*at).as_secs_f64();
            cores * (1.0 - since / MEAN.as_secs_f64()).max(0.0)
        });
        ended.sum()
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
        let share = |in_use: Option<f64>| {
            let cores = cores.filter(|cores| *cores > 0)? as f64;
            Some(((in_use? / cores * 1000.0).round() / 10.0).min(100.0))
        };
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
            "endedCpuPct": share(Some(self.ended_cores(Instant::now()))),
            "memoryMb": loads.iter().map(|load| load.memory_mb).sum::<u64>(),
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
        assert!(!overload.note(&cpu(1, None)));
        assert!(!overload.note(&cpu(2, Some(89.0))));
        assert_eq!(overload.wire(), Value::Null);
        assert!(overload.note(&cpu(3, Some(90.0))));
        assert_eq!(overload.wire(), json!({"since": 3, "causes": ["cpu"]}));
        // Just under the limit it goes on, and a reading that is missing or
        // high again starts the quiet spell over or leaves it as it is.
        for at in 4..40 {
            assert!(!overload.note(&cpu(at, Some(81.0))));
        }
        for usage in [Some(50.0), None, Some(50.0), Some(85.0)] {
            assert!(!overload.note(&cpu(40, usage)));
        }
        for at in 41..46 {
            assert!(!overload.note(&cpu(at, Some(50.0))), "{at}");
        }
        assert_eq!(overload.wire()["since"], 3);
        assert!(overload.note(&cpu(46, Some(50.0))));
        assert_eq!(overload.wire(), Value::Null);
    }

    #[test]
    fn a_load_that_is_gone_ends_it_sooner_and_a_short_pause_does_not() {
        let mut overload = Overload::default();
        // As the monitor means them: the last twelve readings.
        let mut readings: Vec<f64> = Vec::new();
        let mut after = |usage: f64| {
            readings.push(usage);
            let last = &readings[readings.len().saturating_sub(12)..];
            overload.note(&Sample {
                sampled_at: 1,
                usage_pct: Some(usage),
                usage_avg_pct: (last.len() >= 6)
                    .then(|| last.iter().sum::<f64>() / last.len() as f64),
                ..Default::default()
            });
            !overload.wire().is_null()
        };
        for _ in 0..20 {
            after(100.0);
        }
        // A build that links between two rounds.
        for usage in [20.0, 20.0, 100.0, 20.0, 100.0, 100.0] {
            assert!(after(usage));
        }
        for _ in 0..12 {
            after(100.0);
        }
        assert_eq!([11.0, 11.0, 11.0].map(&mut after), [true, true, false]);
        // The minute behind it does not start it again, a new one does.
        for _ in 0..8 {
            assert!(!after(100.0));
        }
        assert!((0..12).any(|_| after(100.0)));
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
        loads.set_at(at(0), vec![load("build", 6.0), load("idle", 0.1)]);
        assert_eq!(loads.ended_cores(at(0)), 0.0);
        loads.set_at(at(5), vec![load("idle", 0.1)]);
        assert_eq!(loads.ended_cores(at(5)), 6.0);
        loads.set_at(at(35), vec![load("idle", 0.1)]);
        assert_eq!(loads.ended_cores(at(35)), 3.0);
        assert_eq!(loads.ended_cores(at(65)), 0.0);
        // One that runs again is counted as itself.
        loads.set_at(at(40), vec![load("build", 1.0), load("idle", 0.1)]);
        assert_eq!(loads.ended_cores(at(40)), 0.0);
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
        assert!(!overload.note(&memory(1, 16_000, 700, None)));
        assert!(!overload.note(&memory(2, 16_000, 700, None)));
        assert!(overload.note(&memory(3, 16_000, 700, None)));
        assert!(overload.memory_only());
        assert_eq!(overload.wire(), json!({"since": 3, "causes": ["memory"]}));
        assert!(overload.note(&memory(5, 16_000, 700, None)));
        assert_eq!(
            overload.wire(),
            json!({"since": 3, "causes": ["cpu", "memory"]})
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
