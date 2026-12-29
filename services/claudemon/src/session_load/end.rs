//! Ending what a session started, once a person asked for that.
//!
//! An agent that ends takes its own process group along, but not the builds
//! and servers it ran in others. [`Leftovers`] names them before the agent is
//! told to end, and [`Leftovers::end`] ends those that outlive it.
use super::{id, owners, table, Id, Read, AGENTS, METER};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// How long the agent has to end by itself, its commands with it.
const AGENT_ENDS: Duration = Duration::from_secs(3);
/// How long a process asked to end (SIGTERM) has before it is killed.
const PROCESS_ENDS: Duration = Duration::from_secs(5);
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// The processes that were a session's at one moment. They are kept by pid
/// and start, so whatever the session starts when it is continued meanwhile
/// is not among them.
pub(crate) struct Leftovers {
    session: String,
    processes: Vec<Id>,
}

impl Leftovers {
    /// What `session` runs now. Reads the process table: call it off the
    /// async workers.
    pub(crate) fn of(session: &str) -> Self {
        let agents = AGENTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let read = Read::new(Instant::now(), table::read());
        let known = known();
        let processes = owners(&read, &agents, &known, std::process::id())
            .into_iter()
            .filter(|(_, owner)| owner == session)
            .map(|(id, _)| id)
            .collect();
        Self {
            session: session.to_owned(),
            processes,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }

    /// Give the agent time to end, then end what is still there: by asking,
    /// and what does not listen by force. Windows cannot ask.
    pub(crate) async fn end(mut self) {
        for (wait, force) in [(AGENT_ENDS, false), (PROCESS_ENDS, true)] {
            let until = tokio::time::Instant::now() + wait;
            loop {
                let Ok((this, left)) = tokio::task::spawn_blocking(move || {
                    let left = self.left();
                    (self, left)
                })
                .await
                else {
                    return;
                };
                self = this;
                if left.is_empty() {
                    return;
                }
                if tokio::time::Instant::now() >= until {
                    tracing::info!(
                        session = %self.session,
                        processes = left.len(),
                        force,
                        "ending what a stopped session left running"
                    );
                    for process in left {
                        table::end(process, force);
                    }
                    break;
                }
                tokio::time::sleep(LOOK_EVERY).await;
            }
        }
    }

    /// Those still running, with what they started since.
    fn left(&mut self) -> Vec<Id> {
        let agents = AGENTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let read = Read::new(Instant::now(), table::read());
        self.processes = still(
            &read,
            &self.processes,
            &agents,
            &known(),
            &self.session,
            std::process::id(),
        );
        self.processes.clone()
    }
}

fn known() -> HashMap<Id, String> {
    METER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|meter| meter.owners.clone())
        .unwrap_or_default()
}

/// Which of `processes`, and of what they started, still run. An agent noted
/// since is not one of them, nor is what it started, whatever its session.
fn still(
    read: &Read,
    processes: &[Id],
    agents: &[(Id, String)],
    known: &HashMap<Id, String>,
    session: &str,
    engine: u32,
) -> Vec<Id> {
    // No session id is empty.
    let ending = String::new;
    let mut before: HashMap<Id, String> = known
        .iter()
        // What the meter gave this session since may be a continued one's.
        .filter(|(_, owner)| *owner != session)
        .map(|(id, owner)| (*id, owner.clone()))
        .collect();
    before.extend(processes.iter().map(|id| (*id, ending())));
    let agents: Vec<(Id, String)> = agents
        .iter()
        .filter(|(id, _)| !processes.contains(id))
        .cloned()
        .collect();
    owners(read, &agents, &before, engine)
        .into_iter()
        .filter(|(_, owner)| owner.is_empty())
        .filter_map(|(id, _)| read.get(id).filter(|p| !p.exited))
        .map(id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{agent, machine, process, ENGINE};
    use super::*;

    #[test]
    fn what_a_continued_session_starts_is_not_ended() {
        let ids = |pids: &[u32]| -> Vec<Id> { pids.iter().map(|p| (*p, u64::from(*p))).collect() };
        let agents = [agent(200, "a"), agent(300, "b"), agent(400, "a")];
        let known: HashMap<Id, String> = [(230, "a"), (401, "a"), (300, "b"), (240, "b")]
            .into_iter()
            .map(|(pid, owner)| ((pid, u64::from(pid)), owner.to_owned()))
            .collect();
        let read = Read::new(
            Instant::now(),
            machine(vec![
                // The first agent is gone and left its server, which has
                // started a worker since; another session runs below it.
                process(220, 1, 220, "vite"),
                process(230, 220, 230, "esbuild"),
                process(240, 220, 240, "claude"),
                process(300, ENGINE, 300, "codex"),
                process(400, ENGINE, 400, "claude"),
                process(401, 400, 401, "bash"),
            ]),
        );
        let mut left = still(&read, &ids(&[200, 210, 220]), &agents, &known, "a", ENGINE);
        left.sort_unstable();
        assert_eq!(left, ids(&[220, 230]));
    }

    /// The real thing: a build that does not listen to SIGTERM and outlives
    /// the agent that started it.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_build_that_outlives_its_agent_is_ended() {
        use std::os::unix::process::CommandExt;
        let run = |script: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .process_group(0)
                .spawn()
                .unwrap()
        };
        let mut agent = run("(trap '' TERM; while :; do sleep 1; done) & sleep 120");
        let mut other = run("sleep 120; :");
        let session = format!("end-{}", agent.id());
        super::super::note_agent(&session, agent.id());
        // The build is the agent's child that has one itself.
        let deadline = Instant::now() + Duration::from_secs(30);
        let build = loop {
            assert!(Instant::now() < deadline, "no build started");
            let table = table::read();
            let build = table.iter().find(|p| {
                p.parent == agent.id() && table.iter().any(|child| child.parent == p.pid)
            });
            if let Some(build) = build {
                break id(build);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let leftovers = Leftovers::of(&session);
        let named = leftovers.processes.contains(&build);
        agent.kill().unwrap();
        agent.wait().unwrap();
        leftovers.end().await;
        // Whoever collects it now may take its time.
        let gone =
            |(pid, started): Id| table::one(pid).is_none_or(|p| p.started != started || p.exited);
        for _ in 0..50 {
            if gone(build) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let ended = gone(build);
        let untouched = other.try_wait().unwrap().is_none();
        let _ = other.kill();
        let _ = other.wait();
        let group = nix::unistd::Pid::from_raw(agent.id() as i32);
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        assert!(named, "the build was not the session's");
        assert!(ended, "the build still runs");
        assert!(untouched, "a process of nobody's was ended");
    }
}
