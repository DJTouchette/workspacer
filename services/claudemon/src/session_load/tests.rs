use super::*;

const SECOND: u64 = 1_000_000_000;
pub(super) const ENGINE: u32 = 100;

/// `(pid, parent, group, name)`, started in the order of its pid.
pub(super) fn process(pid: u32, parent: u32, group: u32, name: &str) -> Process {
    Process {
        pid,
        parent,
        group,
        started: u64::from(pid),
        name: name.into(),
        ..Default::default()
    }
}

/// init, the desktop, and the engine in the desktop's group.
pub(super) fn machine(more: Vec<Process>) -> Vec<Process> {
    let mut all = vec![
        process(1, 0, 1, "init"),
        process(50, 1, 50, "desktop"),
        process(ENGINE, 50, 50, "wks-native"),
    ];
    all.extend(more);
    all
}

pub(super) fn agent(pid: u32, session: &str) -> (Id, String) {
    ((pid, u64::from(pid)), session.into())
}

struct Run {
    meter: Meter,
    start: Instant,
}
impl Run {
    fn new() -> Self {
        Self {
            meter: Meter::default(),
            start: Instant::now(),
        }
    }
    /// Read `processes` `at` seconds in; each holds 10 MB.
    fn at(&mut self, at: u64, processes: Vec<Process>, agents: &[(Id, String)]) -> &[Load] {
        let read = Read::new(self.start + Duration::from_secs(at), processes);
        self.meter.take(read, agents, ENGINE, |_| Some(10 * MB));
        &self.meter.loads
    }
    fn owned(&self, session: &str) -> Vec<u32> {
        let mut pids: Vec<u32> = self
            .meter
            .owners
            .iter()
            .filter(|(_, owner)| *owner == session)
            .map(|((pid, _), _)| *pid)
            .collect();
        pids.sort_unstable();
        pids
    }
}

/// Claude Code starts each command in a group of its own, and what that
/// leaves running goes to init.
#[test]
fn builds_and_background_servers_belong_to_the_agent_that_started_them() {
    let agents = [agent(200, "a"), agent(300, "b")];
    let mut run = Run::new();
    run.at(
        0,
        machine(vec![
            process(200, ENGINE, 200, "claude"),
            process(201, 200, 200, "node"),
            process(210, 200, 210, "bash"),
            process(211, 210, 210, "cargo"),
            process(212, 211, 210, "rustc"),
            process(220, 200, 220, "bash"),
            process(221, 220, 220, "vite"),
            process(300, 1, 300, "codex"),
            // The engine's own work, in its group and out of it.
            process(400, ENGINE, 50, "git"),
            process(401, ENGINE, 401, "git"),
            process(500, 50, 500, "firefox"),
        ]),
        &agents,
    );
    assert_eq!(run.owned("a"), [200, 201, 210, 211, 212, 220, 221]);
    assert_eq!(run.owned("b"), [300]);
    // The shells are gone: vite is init's child now, and its own later
    // children, one in a new group, are the agent's as well. One the agent
    // had started and left before anybody looked is found by its group.
    run.at(
        5,
        machine(vec![
            process(200, ENGINE, 200, "claude"),
            process(221, 1, 220, "vite"),
            process(230, 221, 230, "esbuild"),
            process(231, 1, 220, "worker"),
            process(300, 1, 300, "codex"),
        ]),
        &agents,
    );
    assert_eq!(run.owned("a"), [200, 221, 230, 231]);
    // The agent itself ends; what it left behind is still its.
    let loads = run.at(10, machine(vec![process(221, 1, 220, "vite")]), &[]);
    assert_eq!(loads.len(), 1);
    assert_eq!((loads[0].id.as_str(), loads[0].processes), ("a", 1));
    assert!(run.at(15, machine(vec![]), &[]).is_empty());
    assert!(run.meter.trails.is_empty());
}

#[test]
fn a_reused_pid_is_no_ones() {
    let mut run = Run::new();
    let agents = [agent(200, "a")];
    run.at(
        0,
        machine(vec![
            process(200, ENGINE, 200, "claude"),
            process(210, 200, 210, "bash"),
        ]),
        &agents,
    );
    let later = |mut process: Process| {
        process.started = 9_000;
        process
    };
    run.at(
        5,
        machine(vec![
            later(process(200, 50, 500, "firefox")),
            later(process(210, 50, 501, "mail")),
        ]),
        &agents,
    );
    assert!(run.meter.owners.is_empty());
    // A process older than the one its parent's pid names is not its child
    // (Windows keeps the number of a parent that is gone).
    run.at(
        10,
        machine(vec![
            process(150, 200, 0, "explorer"),
            process(200, ENGINE, 200, "claude"),
        ]),
        &agents,
    );
    assert_eq!(run.owned("a"), [200]);
}

/// An agent the engine shares its own group with (`opencode serve` is
/// started without one) does not take the engine and the desktop along.
#[test]
fn the_engines_own_group_is_never_a_sessions() {
    let mut run = Run::new();
    run.at(
        0,
        machine(vec![
            process(200, ENGINE, 50, "opencode"),
            process(201, ENGINE, 50, "git"),
        ]),
        &[agent(200, "a")],
    );
    assert_eq!(run.owned("a"), [200]);
}

#[test]
fn cpu_is_a_mean_over_the_last_minute() {
    let agents = [agent(200, "a"), agent(300, "b")];
    let busy = |cpu: u64| {
        let mut claude = process(200, ENGINE, 200, "claude");
        claude.cpu = 500 * SECOND + cpu * SECOND;
        machine(vec![claude, process(300, ENGINE, 300, "codex")])
    };
    let mut run = Run::new();
    // What it used before anybody looked is not use now.
    let loads = run.at(0, busy(0), &agents).to_vec();
    assert!(loads.iter().all(|load| load.cpu_cores.is_none()));
    let loads = run.at(5, busy(10), &agents);
    assert_eq!(loads[0].id, "a", "heaviest first");
    assert_eq!(loads[0].cpu_cores, Some(2.0));
    assert_eq!(loads[1].cpu_cores, Some(0.0));
    // Idle from here on: the mean falls, and is nothing after a minute.
    assert_eq!(run.at(10, busy(10), &agents)[0].cpu_cores, Some(1.0));
    for at in (15..=65).step_by(5) {
        run.at(at, busy(10), &agents);
    }
    assert!(run.meter.loads.iter().all(|l| l.cpu_cores == Some(0.0)));
}

/// Compilers come and go between two reads. Their time is counted once: as
/// they run, and from their parent for the rest.
#[test]
fn a_finished_childs_time_counts_once() {
    let agents = [agent(200, "a")];
    let build = |cargo_waited: u64, rustc: Option<u64>, more: Option<u64>| {
        let mut all = vec![process(200, ENGINE, 200, "claude")];
        let mut cargo = process(210, 200, 210, "cargo");
        cargo.waited = cargo_waited * SECOND;
        all.push(cargo);
        for (pid, cpu) in [(220, rustc), (230, more)] {
            if let Some(cpu) = cpu {
                let mut process = process(pid, 210, 210, "rustc");
                process.cpu = cpu * SECOND;
                all.push(process);
            }
        }
        machine(all)
    };
    let total = |run: &Run| {
        run.meter.trails["a"]
            .iter()
            .flat_map(|r| r.used.values())
            .sum::<u64>()
            / SECOND
    };
    let mut run = Run::new();
    run.at(0, build(0, None, None), &agents);
    // One that started since the last read counts in full.
    run.at(5, build(0, Some(4), None), &agents);
    assert_eq!(total(&run), 4);
    // It used 3 more and was collected (7 in all); another used 6 and came
    // and went unseen; a third runs.
    run.at(10, build(13, None, Some(2)), &agents);
    assert_eq!(total(&run), 4 + 3 + 6 + 2);
    let load = &run.meter.loads[0];
    assert_eq!(load.cpu_cores, Some(1.5));
    let names: Vec<(&str, usize)> = load
        .programs
        .iter()
        .map(|p| (p.name.as_str(), p.count))
        .collect();
    assert_eq!(names, [("cargo", 1), ("rustc", 1), ("claude", 1)]);
    // Its shell ends as well: the build's time reaches the agent that
    // collects it, and is not counted again there.
    let mut claude = process(200, ENGINE, 200, "claude");
    claude.waited = 15 * SECOND;
    run.at(15, machine(vec![claude]), &agents);
    assert_eq!(total(&run), 15);
}

/// A child that was gone when its turn in the read came, after its parent was
/// read without its time, is not counted again once the parent shows it.
#[test]
fn a_child_that_exits_during_a_read_counts_once() {
    let agents = [agent(200, "a")];
    let cargo = |waited: u64| {
        let mut cargo = process(200, ENGINE, 200, "cargo");
        cargo.waited = waited * SECOND;
        cargo
    };
    let mut rustc = process(210, 200, 200, "rustc");
    rustc.cpu = 30 * SECOND;
    let mut run = Run::new();
    run.at(0, machine(vec![cargo(0), rustc]), &agents);
    run.at(5, machine(vec![cargo(0)]), &agents);
    run.at(10, machine(vec![cargo(31)]), &agents);
    assert_eq!(run.meter.loads[0].cpu_cores, Some(0.1));
    // One nobody collects hides nothing for longer than that.
    run.at(15, machine(vec![cargo(36)]), &agents);
    assert_eq!(run.meter.loads[0].cpu_cores, Some(0.4));
}

/// The same when the shell between them ends as well: what it owed goes to
/// whoever collects the shell.
#[test]
fn a_child_and_its_shell_count_once() {
    let agents = [agent(200, "a")];
    let claude = |waited: u64| {
        let mut claude = process(200, ENGINE, 200, "claude");
        claude.waited = waited * SECOND;
        claude
    };
    let shell = || process(210, 200, 210, "bash");
    let mut rustc = process(220, 210, 210, "rustc");
    rustc.cpu = 30 * SECOND;
    let mut run = Run::new();
    run.at(0, machine(vec![claude(0), shell(), rustc]), &agents);
    run.at(5, machine(vec![claude(0), shell()]), &agents);
    run.at(10, machine(vec![claude(31)]), &agents);
    assert_eq!(run.meter.loads[0].cpu_cores, Some(0.1));
}

/// Nobody asked for an hour: that hour's mean is not what it uses now.
#[test]
fn a_long_pause_starts_the_measuring_again() {
    let agents = [agent(200, "a")];
    let busy = |cpu: u64| {
        let mut claude = process(200, ENGINE, 200, "claude");
        claude.cpu = cpu * SECOND;
        machine(vec![claude])
    };
    let mut run = Run::new();
    run.at(0, busy(0), &agents);
    assert_eq!(run.at(3600, busy(240), &agents)[0].cpu_cores, None);
    assert_eq!(run.at(3605, busy(260), &agents)[0].cpu_cores, Some(4.0));
}

/// An agent that starts the app it is developing, or restarts the hub, is not
/// given the engine and what runs it.
#[test]
fn what_runs_the_engine_is_no_sessions() {
    let mut run = Run::new();
    run.at(
        0,
        vec![
            process(1, 0, 1, "init"),
            process(20, 1, 20, "claude"),
            process(30, 20, 30, "bash"),
            process(40, 30, 30, "host"),
            process(ENGINE, 40, 40, "engine"),
            process(200, ENGINE, 200, "codex"),
            process(210, 30, 210, "vite"),
        ],
        &[agent(20, "outer"), agent(200, "a")],
    );
    assert_eq!(run.owned("a"), [200]);
    assert!(run.owned("outer").is_empty());
}

/// A shim names its agent's pid also after the agent is gone.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_shims_agent_must_be_its_child() {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let noted = |session: &str| AGENTS.lock().unwrap().iter().any(|(_, s)| s == session);
    note_shims_agent("shim-stranger", child.id(), 1);
    let stranger = noted("shim-stranger");
    note_shims_agent("shim-own", child.id(), std::process::id());
    let own = noted("shim-own");
    let _ = child.kill();
    let _ = child.wait();
    assert!(!stranger && own);
}

/// A process that exited but is not collected holds nothing, and a system
/// that no longer tells its time does not make it count again.
#[test]
fn an_exited_process_is_not_running_and_keeps_its_time() {
    let agents = [agent(200, "a")];
    let claude = |waited: u64| {
        let mut claude = process(200, ENGINE, 200, "claude");
        claude.waited = waited * SECOND;
        claude
    };
    let mut build = process(210, 200, 210, "make");
    build.cpu = 5 * SECOND;
    let mut gone = process(210, 200, 210, "make");
    gone.exited = true;
    let mut run = Run::new();
    run.at(0, machine(vec![claude(0)]), &agents);
    run.at(5, machine(vec![claude(0), build]), &agents);
    let loads = run.at(10, machine(vec![claude(0), gone]), &agents);
    assert_eq!((loads[0].processes, loads[0].memory_mb), (1, 10));
    run.at(15, machine(vec![claude(5)]), &agents);
    assert_eq!(run.meter.loads[0].cpu_cores, Some(0.33));
}

/// The real thing: an agent whose build runs in another session and process
/// group, as Claude Code starts one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_real_builds_use_is_its_agents() {
    use std::os::unix::process::CommandExt;
    // `set -m` gives a background job a group of its own.
    let mut agent = std::process::Command::new("/bin/sh")
        .args(["-c", "set -m; (while :; do :; done) & sleep 120"])
        .process_group(0)
        .spawn()
        .unwrap();
    let session = format!("load-{}", agent.id());
    note_agent(&session, agent.id());
    let mine = || sample().into_iter().find(|load| load.id == session);
    let deadline = Instant::now() + Duration::from_secs(60);
    let load = loop {
        if let Some(load) = mine()
            .filter(|load| load.processes >= 3 && load.cpu_cores.is_some_and(|cores| cores > 0.05))
        {
            break Some(load);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    let last = mine();
    let read = table::read();
    for process in read.iter().filter(|p| p.parent == agent.id()) {
        // SAFETY: a child of the unreaped shell above.
        unsafe { nix::libc::kill(process.pid as i32, nix::libc::SIGKILL) };
    }
    let _ = agent.kill();
    let _ = agent.wait();
    let load = load.unwrap_or_else(|| panic!("no such load: {last:?}"));
    assert!(load.cpu_cores.unwrap() < 1.5, "{load:?}");
}
