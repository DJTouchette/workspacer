//! Host resource sampling: what `hosts.resources` reports, what the work
//! queue's admission gate reads and what placement compares machines by.
//!
//! Every metric is optional: `None` means unknown (not measured on this
//! platform, unreadable, or not sampled yet), never zero, and an unknown
//! metric never closes the gate. Linux PSI comes from `/proc/pressure/*`
//! ("some avg10"); elsewhere those fields stay unknown.
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

/// How often the monitor samples.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(5);
/// Samples kept for `hosts.resources {history: true}`: ten minutes.
pub const HISTORY: usize = 120;
/// Samples the sustained CPU use is a mean of: one minute.
const USAGE_WINDOW: usize = 12;
/// Readings needed before that mean is reported: half the window, so one
/// busy moment after a start does not read as sustained.
const USAGE_MIN_READINGS: usize = 6;
/// `queue.maxCpuUsage` at this value never closes the gate.
const USAGE_GATE_OFF: f64 = 100.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sample {
    pub sampled_at: i64,
    pub cores: Option<u64>,
    pub load1: Option<f64>,
    pub usage_pct: Option<f64>,
    /// `usage_pct` averaged over the last minute.
    pub usage_avg_pct: Option<f64>,
    pub cpu_pressure: Option<f64>,
    pub memory_total_mb: Option<u64>,
    pub memory_available_mb: Option<u64>,
    pub swap_total_mb: Option<u64>,
    pub swap_free_mb: Option<u64>,
    pub memory_pressure: Option<f64>,
    /// macOS: the system says that memory is critically short. Its count of
    /// available memory leaves out what it could still compress or drop, and
    /// is near zero on a Mac that is fine.
    #[serde(skip)]
    pub memory_critical: Option<bool>,
    pub io_pressure: Option<f64>,
    pub disk_path: String,
    pub disk_free_mb: Option<u64>,
    pub disk_total_mb: Option<u64>,
    pub uptime_sec: Option<u64>,
}
impl Sample {
    /// Memory in use, in percent of the total.
    fn memory_used_pct(&self) -> Option<f64> {
        let total = self.memory_total_mb.filter(|total| *total > 0)?;
        let used = total.saturating_sub(self.memory_available_mb?);
        Some(used as f64 / total as f64 * 100.0)
    }
    /// The `cpu`/`memory`/`io`/`disk` members of the `hosts.resources` wire
    /// object. The caller adds `host`, `sampledAt` and `queue`.
    pub fn wire(&self) -> Value {
        json!({
            "cpu": {"cores": self.cores, "load1": self.load1, "usagePct": self.usage_pct, "usageAvgPct": self.usage_avg_pct, "pressureAvg10": self.cpu_pressure},
            "memory": {"totalMb": self.memory_total_mb, "availableMb": self.memory_available_mb, "swapTotalMb": self.swap_total_mb, "swapFreeMb": self.swap_free_mb, "pressureAvg10": self.memory_pressure},
            "io": {"pressureAvg10": self.io_pressure},
            "disk": {"path": self.disk_path, "freeMb": self.disk_free_mb, "totalMb": self.disk_total_mb},
        })
    }
}

/// What does not change while the hub runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    /// The operating system's own name (`"Arch Linux"`, `"macOS 15.1"`).
    pub os: Option<String>,
    pub arch: Option<String>,
    pub cpu_model: Option<String>,
}
impl Machine {
    fn read(system: &sysinfo::System) -> Self {
        let said = |text: Option<String>| {
            text.map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        };
        Self {
            os: said(sysinfo::System::long_os_version()),
            arch: said(sysinfo::System::cpu_arch()),
            // Empty on Windows, where the CPUs are never listed (see
            // `Readings::cpu_usage`).
            cpu_model: said(system.cpus().first().map(|cpu| cpu.brand().to_owned())),
        }
    }
}

/// The gate thresholds (`queue.*` config keys).
#[derive(Clone, Debug, PartialEq)]
pub struct Thresholds {
    pub max_cpu_usage: f64,
    pub max_cpu_pressure: f64,
    pub max_memory_pressure: f64,
    pub min_available_memory_mb: u64,
    pub min_free_disk_mb: u64,
}

/// The "some avg10" figure of a PSI file (`/proc/pressure/{cpu,memory,io}`):
///
/// ```text
/// some avg10=1.23 avg60=0.50 avg300=0.10 total=12345
/// full avg10=0.00 avg60=0.00 avg300=0.00 total=0
/// ```
///
/// Anything unparseable is unknown.
pub fn parse_psi_some_avg10(text: &str) -> Option<f64> {
    let line = text
        .lines()
        .find(|line| line.split_whitespace().next() == Some("some"))?;
    line.split_whitespace()
        .find_map(|field| field.strip_prefix("avg10="))
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
}

/// Every reason the gate is closed; empty means open. Unknown metrics are
/// skipped, so a host that cannot measure something is never blocked by it.
pub fn gate_reasons(sample: &Sample, limits: &Thresholds) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(usage) = sample.usage_avg_pct
        && limits.max_cpu_usage < USAGE_GATE_OFF
        && usage >= limits.max_cpu_usage
    {
        reasons.push(format!(
            "cpu use {usage:.0}% >= {:.0}% over a minute",
            limits.max_cpu_usage
        ));
    }
    if let Some(pressure) = sample.cpu_pressure
        && pressure >= limits.max_cpu_pressure
    {
        reasons.push(format!(
            "cpu pressure {pressure:.1} >= {:.1}",
            limits.max_cpu_pressure
        ));
    }
    if let Some(pressure) = sample.memory_pressure
        && pressure >= limits.max_memory_pressure
    {
        reasons.push(format!(
            "memory pressure {pressure:.1} >= {:.1}",
            limits.max_memory_pressure
        ));
    }
    if let Some(available) = sample.memory_available_mb
        && available < limits.min_available_memory_mb
    {
        reasons.push(format!(
            "available memory {available} MB < {} MB",
            limits.min_available_memory_mb
        ));
    }
    if let Some(free) = sample.disk_free_mb
        && free < limits.min_free_disk_mb
    {
        reasons.push(format!(
            "free disk {free} MB < {} MB",
            limits.min_free_disk_mb
        ));
    }
    reasons
}

fn read_psi(root: &Path, name: &str) -> Option<f64> {
    std::fs::read_to_string(root.join(name))
        .ok()
        .as_deref()
        .and_then(parse_psi_some_avg10)
}

const MB: u64 = 1024 * 1024;

/// CPU time since boot, in any unit, summed over every core.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CpuTimes {
    idle: u64,
    /// Idle time included.
    total: u64,
}
#[cfg(any(windows, test))]
impl CpuTimes {
    /// The busy share between two readings, in percent; `None` when no time
    /// passed between them.
    fn usage_since(self, earlier: Self) -> Option<f64> {
        let total = self.total.checked_sub(earlier.total).filter(|t| *t > 0)?;
        let idle = self.idle.saturating_sub(earlier.idle).min(total);
        Some((total - idle) as f64 / total as f64 * 100.0)
    }
}
#[cfg(windows)]
fn cpu_times() -> Option<CpuTimes> {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetSystemTimes};
    let mut times = [FILETIME::default(); 3];
    let [idle, kernel, user] = &mut times;
    // SAFETY: three valid, distinct out pointers.
    if unsafe { GetSystemTimes(idle, kernel, user) } == 0 {
        return None;
    }
    let [idle, kernel, user] =
        times.map(|t| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime));
    // Kernel time includes idle time.
    Some(CpuTimes {
        idle,
        total: kernel + user,
    })
}

/// What reading the CPU keeps between samples: usage is a difference between
/// two readings.
#[derive(Default)]
struct Readings {
    system: Option<sysinfo::System>,
    #[cfg(windows)]
    cpu: Option<CpuTimes>,
}
impl Readings {
    /// CPU usage in percent; `None` on the first reading.
    ///
    /// Not sysinfo's: that opens a performance-counter (PDH) query, and the
    /// first one in a process loads every counter provider on the machine,
    /// which can take seconds and cannot be interrupted by a shutdown.
    #[cfg(windows)]
    fn cpu_usage(&mut self) -> Option<f64> {
        let now = cpu_times()?;
        self.cpu.replace(now).and_then(|last| now.usage_since(last))
    }
    /// CPU usage in percent; `None` on the first reading.
    #[cfg(not(windows))]
    fn cpu_usage(&mut self) -> Option<f64> {
        let first = self.system.is_none();
        let system = self.system.get_or_insert_with(sysinfo::System::new);
        system.refresh_cpu_usage();
        let usage = f64::from(system.global_cpu_usage());
        (!first && !system.cpus().is_empty() && usage.is_finite()).then_some(usage)
    }
}

/// The recent samples, oldest first.
#[derive(Default)]
struct History(VecDeque<Sample>);
impl History {
    /// Fill the sample's one-minute mean from the readings before it, then
    /// keep it.
    fn push(&mut self, sample: &mut Sample) {
        let readings: Vec<f64> = self
            .0
            .iter()
            .rev()
            .take(USAGE_WINDOW - 1)
            .filter_map(|earlier| earlier.usage_pct)
            .chain(sample.usage_pct)
            .collect();
        sample.usage_avg_pct = (readings.len() >= USAGE_MIN_READINGS)
            .then(|| readings.iter().sum::<f64>() / readings.len() as f64);
        if self.0.len() == HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(sample.clone());
    }
    /// One column per metric, oldest first; `null` is an unknown reading.
    fn wire(&self) -> Value {
        let column = |read: fn(&Sample) -> Option<f64>| -> Vec<Option<f64>> {
            self.0
                .iter()
                .map(|sample| read(sample).map(|v| (v * 10.0).round() / 10.0))
                .collect()
        };
        json!({
            "everyMs": SAMPLE_EVERY.as_millis() as u64,
            "cpuPct": column(|s| s.usage_pct),
            "memoryPct": column(Sample::memory_used_pct),
            "cpuPressure": column(|s| s.cpu_pressure),
            "memoryPressure": column(|s| s.memory_pressure),
            "ioPressure": column(|s| s.io_pressure),
        })
    }
}

/// What Activity Monitor shows as red memory pressure.
#[cfg(target_os = "macos")]
fn memory_critical() -> Option<bool> {
    // 1 is normal, 2 a warning (common on a Mac that is fine), 4 critical.
    let mut level: libc::c_int = 0;
    let mut size = size_of::<libc::c_int>();
    // SAFETY: a terminated name, and a buffer of the size given.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&raw mut level).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (result == 0 && level > 0).then_some(level >= 4)
}
#[cfg(not(target_os = "macos"))]
fn memory_critical() -> Option<bool> {
    None
}

/// Owns what a sample needs from the last one, and the latest sample.
/// `sample()` blocks briefly on file reads; call it from a blocking context.
pub struct Monitor {
    disk_path: PathBuf,
    psi_root: PathBuf,
    host: String,
    readings: Mutex<Readings>,
    latest: Mutex<Sample>,
    history: Mutex<History>,
    machine: OnceLock<Machine>,
}
impl Monitor {
    /// `disk_path` is the hub state directory whose free space the gate reads.
    pub fn new(disk_path: PathBuf) -> Self {
        let host = sysinfo::System::host_name()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "local".into());
        Self {
            latest: Mutex::new(Sample {
                disk_path: disk_path.display().to_string(),
                ..Default::default()
            }),
            disk_path,
            psi_root: PathBuf::from("/proc/pressure"),
            host,
            readings: Mutex::default(),
            history: Mutex::default(),
            machine: OnceLock::new(),
        }
    }
    /// This machine's name, reported as `host` on the wire.
    pub fn host(&self) -> &str {
        &self.host
    }
    /// The most recent sample (all unknown before the first one).
    pub fn latest(&self) -> Sample {
        self.latest.lock().unwrap().clone()
    }
    /// The operating system and processor (all unknown before the first
    /// sample).
    pub fn machine(&self) -> Machine {
        self.machine.get().cloned().unwrap_or_default()
    }
    /// The recent samples, as `hosts.resources {history: true}` answers them.
    pub fn history(&self) -> Value {
        self.history.lock().unwrap().wire()
    }
    /// Take a new sample and keep it as the latest.
    pub fn sample(&self) -> Sample {
        let mut sample = Sample {
            sampled_at: chrono::Utc::now().timestamp_millis(),
            disk_path: self.disk_path.display().to_string(),
            ..Default::default()
        };
        {
            let mut readings = self.readings.lock().unwrap();
            sample.usage_pct = readings.cpu_usage();
            let system = readings.system.get_or_insert_with(sysinfo::System::new);
            system.refresh_memory();
            let cores = system.cpus().len() as u64;
            sample.cores = (cores > 0).then_some(cores).or_else(|| {
                std::thread::available_parallelism()
                    .ok()
                    .map(|n| n.get() as u64)
            });
            let total = system.total_memory();
            if total > 0 {
                sample.memory_total_mb = Some(total / MB);
                sample.memory_available_mb = Some(system.available_memory() / MB);
                sample.swap_total_mb = Some(system.total_swap() / MB);
                sample.swap_free_mb = Some(system.free_swap() / MB);
            }
            self.machine.get_or_init(|| Machine::read(system));
        }
        sample.memory_critical = memory_critical();
        sample.uptime_sec = Some(sysinfo::System::uptime()).filter(|secs| *secs > 0);
        // Windows has no load average; sysinfo reports zeros there.
        if cfg!(unix) {
            let load = sysinfo::System::load_average().one;
            sample.load1 = (load.is_finite() && load >= 0.0).then_some(load);
        }
        if cfg!(target_os = "linux") {
            sample.cpu_pressure = read_psi(&self.psi_root, "cpu");
            sample.memory_pressure = read_psi(&self.psi_root, "memory");
            sample.io_pressure = read_psi(&self.psi_root, "io");
        }
        let disk = if self.disk_path.exists() {
            self.disk_path.clone()
        } else {
            // Not created yet: measure the nearest existing ancestor.
            self.disk_path
                .ancestors()
                .find(|path| path.exists())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.disk_path.clone())
        };
        sample.disk_free_mb = fs2::available_space(&disk).ok().map(|bytes| bytes / MB);
        sample.disk_total_mb = fs2::total_space(&disk).ok().map(|bytes| bytes / MB);
        self.history.lock().unwrap().push(&mut sample);
        *self.latest.lock().unwrap() = sample.clone();
        sample
    }
    #[cfg(test)]
    pub(crate) fn set_latest(&self, sample: Sample) {
        *self.latest.lock().unwrap() = sample;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Thresholds {
        Thresholds {
            max_cpu_usage: 90.0,
            max_cpu_pressure: 60.0,
            max_memory_pressure: 25.0,
            min_available_memory_mb: 1024,
            min_free_disk_mb: 2048,
        }
    }

    #[test]
    fn psi_reads_some_avg10_and_treats_anything_else_as_unknown() {
        let text = "some avg10=3.10 avg60=1.00 avg300=0.20 total=123\nfull avg10=9.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(parse_psi_some_avg10(text), Some(3.1));
        // `full` alone (or first) never stands in for `some`.
        assert_eq!(
            parse_psi_some_avg10(
                "full avg10=9.00 avg60=0 avg300=0 total=0\nsome avg10=0.40 avg60=0 avg300=0 total=1"
            ),
            Some(0.4)
        );
        assert_eq!(
            parse_psi_some_avg10("full avg10=9.00 avg60=0 avg300=0 total=0"),
            None
        );
        // The kernel's cpu file has only a `some` line on older kernels.
        assert_eq!(
            parse_psi_some_avg10("some avg10=0.00 avg60=0.00 avg300=0.00 total=0"),
            Some(0.0)
        );
        for broken in [
            "",
            "some",
            "some avg60=1.0",
            "some avg10=abc",
            "some avg10=-1",
            "some avg10=NaN",
        ] {
            assert_eq!(parse_psi_some_avg10(broken), None, "{broken:?}");
        }
    }

    #[test]
    fn each_threshold_closes_the_gate_at_its_boundary() {
        let healthy = Sample {
            cpu_pressure: Some(10.0),
            memory_pressure: Some(1.0),
            memory_available_mb: Some(8000),
            disk_free_mb: Some(50_000),
            ..Default::default()
        };
        assert!(gate_reasons(&healthy, &limits()).is_empty());

        let mut cpu = healthy.clone();
        cpu.cpu_pressure = Some(60.0);
        assert_eq!(gate_reasons(&cpu, &limits()), ["cpu pressure 60.0 >= 60.0"]);
        cpu.cpu_pressure = Some(59.9);
        assert!(gate_reasons(&cpu, &limits()).is_empty());

        let mut busy = healthy.clone();
        busy.usage_avg_pct = Some(90.0);
        assert_eq!(
            gate_reasons(&busy, &limits()),
            ["cpu use 90% >= 90% over a minute"]
        );
        busy.usage_avg_pct = Some(89.9);
        assert!(gate_reasons(&busy, &limits()).is_empty());
        // 100 turns the check off, even for a machine that is flat out.
        busy.usage_avg_pct = Some(100.0);
        let off = Thresholds {
            max_cpu_usage: 100.0,
            ..limits()
        };
        assert!(gate_reasons(&busy, &off).is_empty());

        let mut memory = healthy.clone();
        memory.memory_pressure = Some(34.0);
        assert_eq!(
            gate_reasons(&memory, &limits()),
            ["memory pressure 34.0 >= 25.0"]
        );

        let mut available = healthy.clone();
        available.memory_available_mb = Some(700);
        assert_eq!(
            gate_reasons(&available, &limits()),
            ["available memory 700 MB < 1024 MB"]
        );
        available.memory_available_mb = Some(1024);
        assert!(gate_reasons(&available, &limits()).is_empty());

        let mut disk = healthy.clone();
        disk.disk_free_mb = Some(2047);
        assert_eq!(
            gate_reasons(&disk, &limits()),
            ["free disk 2047 MB < 2048 MB"]
        );

        let mut all = healthy;
        all.cpu_pressure = Some(99.0);
        all.memory_pressure = Some(99.0);
        all.memory_available_mb = Some(1);
        all.disk_free_mb = Some(1);
        assert_eq!(gate_reasons(&all, &limits()).len(), 4);
    }

    #[test]
    fn unknown_metrics_never_close_the_gate() {
        let strict = Thresholds {
            max_cpu_usage: 0.0,
            max_cpu_pressure: 0.0,
            max_memory_pressure: 0.0,
            min_available_memory_mb: u64::MAX,
            min_free_disk_mb: u64::MAX,
        };
        assert!(gate_reasons(&Sample::default(), &strict).is_empty());
    }

    #[test]
    fn sustained_use_needs_half_a_minute_and_history_is_bounded() {
        let mut history = History::default();
        let mut push = |usage: Option<f64>| {
            let mut sample = Sample {
                usage_pct: usage,
                usage_avg_pct: None,
                memory_total_mb: Some(1000),
                memory_available_mb: Some(250),
                ..Default::default()
            };
            history.push(&mut sample);
            sample.usage_avg_pct
        };
        assert_eq!(push(None), None, "the first sample has no reading");
        for _ in 0..5 {
            assert_eq!(push(Some(100.0)), None);
        }
        assert_eq!(push(Some(40.0)), Some(90.0));
        // Only the last minute counts.
        for _ in 0..HISTORY {
            push(Some(20.0));
        }
        assert_eq!(push(Some(20.0)), Some(20.0));
        let wire = history.wire();
        assert_eq!(wire["everyMs"], 5000);
        assert_eq!(wire["cpuPct"].as_array().unwrap().len(), HISTORY);
        assert_eq!(wire["memoryPct"][0], 75.0);
        assert!(wire["ioPressure"][0].is_null(), "unknown, never zero");
    }

    #[test]
    fn cpu_usage_is_the_busy_share_between_two_readings() {
        let at = |idle, total| CpuTimes { idle, total };
        assert_eq!(at(175, 300).usage_since(at(100, 200)), Some(25.0));
        assert_eq!(at(100, 300).usage_since(at(100, 200)), Some(100.0));
        assert_eq!(at(200, 300).usage_since(at(100, 200)), Some(0.0));
        // Counters read a moment apart may disagree slightly; never below 0.
        assert_eq!(at(201, 300).usage_since(at(100, 200)), Some(0.0));
        assert_eq!(at(100, 200).usage_since(at(100, 200)), None);
        assert_eq!(at(0, 0).usage_since(at(100, 200)), None);
    }

    #[test]
    fn later_samples_report_cpu_usage() {
        let directory = tempfile::tempdir().unwrap();
        let monitor = Monitor::new(directory.path().to_owned());
        monitor.sample();
        std::thread::sleep(Duration::from_millis(300));
        let usage = monitor.sample().usage_pct.expect("a second sample");
        assert!((0.0..=100.5).contains(&usage), "{usage}");
    }

    #[test]
    fn a_real_sample_reports_this_machine_and_its_state_disk() {
        let directory = tempfile::tempdir().unwrap();
        let monitor = Monitor::new(directory.path().join("not-created-yet"));
        assert!(!monitor.host().is_empty());
        assert_eq!(monitor.latest().sampled_at, 0);
        let sample = monitor.sample();
        assert!(sample.sampled_at > 0);
        assert!(sample.cores.unwrap_or(1) >= 1);
        assert!(sample.disk_free_mb.is_some() && sample.disk_total_mb.is_some());
        assert!(sample.usage_pct.is_none(), "first sample has no CPU diff");
        assert_eq!(monitor.latest(), sample);
        assert!(monitor.machine().os.is_some() && monitor.machine().arch.is_some());
        assert_eq!(monitor.history()["cpuPct"], json!([null]));
        let wire = sample.wire();
        assert!(
            wire["disk"]["path"]
                .as_str()
                .unwrap()
                .ends_with("not-created-yet")
        );
        assert!(wire["cpu"].get("pressureAvg10").is_some());
        #[cfg(not(target_os = "linux"))]
        assert!(wire["io"]["pressureAvg10"].is_null());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_says_whether_its_memory_is_critical() {
        assert!(memory_critical().is_some());
    }
}
