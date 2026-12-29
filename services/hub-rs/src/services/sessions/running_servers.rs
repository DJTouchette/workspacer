//! Running servers: the TCP ports that programs started by this hub's
//! sessions and terminals listen on, and those of any other program at work
//! in a session's folder (a dev server started from an outside terminal).
//!
//! A program belongs to, in this order:
//! 1. the terminal it runs in, by its parents;
//! 2. the session in its environment ([`SESSION_ID_ENV`]), which every agent
//!    is given and passes on, also to a server it left in the background;
//! 3. the sessions whose folder its working directory is in, the deepest.
//!
//! Anything else on the machine is left out, as are the hub and the agent
//! CLIs themselves, which listen for their own editors and tools.
use super::terminals::Terminals;
use crate::services::{launch::session_facade::SESSION_ID_ENV, platform::paths};
use anyhow::{Result, anyhow};
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
use tokio::sync::Mutex;

/// Every client showing the list asks again every few seconds.
const FRESH: Duration = Duration::from_secs(2);
/// The commands that answer on macOS and Windows take well under a second.
#[cfg(not(target_os = "linux"))]
const SCAN: Duration = Duration::from_secs(10);

/// One program listening on one port.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Server {
    port: u16,
    /// Other machines can reach it: it listens beyond this one's loopback.
    exposed: bool,
    pid: u32,
    /// What runs, as a person would call it: `vite`, `http.server`.
    program: String,
    /// The working directory.
    cwd: Option<String>,
    /// The session that started it.
    session_id: Option<String>,
    /// The terminal it runs in, and the project command typed there.
    terminal_id: Option<String>,
    command: Option<SavedCommand>,
    /// The folder of that terminal or session, else the one it was found by.
    folder: Option<String>,
    /// The sessions at work in `folder`.
    sessions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct SavedCommand {
    project: String,
    name: String,
}

/// What the list needs to know about a process. The last three are only read
/// for one that listens.
#[derive(Clone, Debug, Default)]
struct Process {
    parent: Option<u32>,
    /// Seconds since the epoch.
    started: u64,
    argv: Vec<String>,
    cwd: Option<PathBuf>,
    session: Option<String>,
}

/// A plain terminal or a session, with its folder as it is on disk.
#[derive(Clone, Debug)]
struct Place {
    id: String,
    cwd: String,
    folder: PathBuf,
}

struct Terminal {
    place: Place,
    command: Option<(String, String)>,
}

/// Everything known at one moment.
struct Evidence {
    /// This process.
    hub: u32,
    /// Folders too wide to say anything: the home folder and what holds it.
    home: Option<PathBuf>,
    listening: Vec<(SocketAddr, u32)>,
    processes: BTreeMap<u32, Process>,
    /// By the process id of their shell.
    terminals: BTreeMap<u32, Terminal>,
    sessions: Vec<Place>,
}

impl Evidence {
    /// `pid` and the processes it comes from, nearest first.
    fn lineage(&self, pid: u32) -> Vec<u32> {
        let mut line = vec![pid];
        let mut at = pid;
        while let Some(process) = self.processes.get(&at)
            && let Some(parent) = process.parent
            && !line.contains(&parent)
            // A parent that ended leaves its id to whatever starts next.
            && self
                .processes
                .get(&parent)
                .is_some_and(|parent| parent.started <= process.started)
        {
            line.push(parent);
            at = parent;
        }
        line
    }

    /// The sessions whose folder is `folder`.
    fn sessions_at(&self, folder: &Path) -> Vec<String> {
        let here = self.sessions.iter().filter(|s| s.folder == folder);
        here.map(|session| session.id.clone()).collect()
    }

    /// The deepest session folder that holds `cwd`.
    fn holding(&self, cwd: &Path) -> Option<&Place> {
        self.sessions
            .iter()
            .filter(|s| cwd.starts_with(&s.folder) && !self.too_wide(&s.folder))
            .max_by_key(|s| s.folder.components().count())
    }

    fn too_wide(&self, folder: &Path) -> bool {
        folder.parent().is_none() || { self.home.as_deref() }
            .is_some_and(|home| home.starts_with(folder))
    }

    fn servers(&self) -> Vec<Server> {
        // By port and program: one address each for IPv4 and IPv6 is normal.
        let mut found: BTreeMap<(u16, u32), bool> = BTreeMap::new();
        for (address, pid) in &self.listening {
            let exposed = found.entry((address.port(), *pid)).or_default();
            *exposed |= !address.ip().to_canonical().is_loopback();
        }
        let mut servers = Vec::new();
        for (&(port, pid), &exposed) in &found {
            let line = self.lineage(pid);
            // Workers that share their parent's socket.
            if pid == self.hub || line[1..].iter().any(|up| found.contains_key(&(port, *up))) {
                continue;
            }
            servers.extend(self.server(port, pid, exposed, &line));
        }
        servers
    }

    fn server(&self, port: u16, pid: u32, exposed: bool, line: &[u32]) -> Option<Server> {
        let process = self.processes.get(&pid)?;
        let mut server = Server {
            port,
            exposed,
            pid,
            program: program(&process.argv),
            cwd: process.cwd.as_ref().map(|cwd| text(cwd)),
            session_id: None,
            terminal_id: None,
            command: None,
            folder: None,
            sessions: Vec::new(),
        };
        let place = if let Some(terminal) = line.iter().find_map(|pid| self.terminals.get(pid)) {
            server.terminal_id = Some(terminal.place.id.clone());
            server.command =
                { terminal.command.clone() }.map(|(project, name)| SavedCommand { project, name });
            &terminal.place
        } else if is_agent(&process.argv) {
            return None;
        } else if let Some(id) = &process.session
            && let Some(session) = self.sessions.iter().find(|session| session.id == *id)
        {
            // The agent's own process.
            if process.parent == Some(self.hub) {
                return None;
            }
            server.session_id = Some(id.clone());
            session
        } else if line.contains(&self.hub) {
            // A helper of the hub's, in whatever folder the hub was started.
            return None;
        } else {
            self.holding(process.cwd.as_deref()?)?
        };
        server.folder = Some(place.cwd.clone());
        server.sessions = self.sessions_at(&place.folder);
        Some(server)
    }
}

/// The agent CLIs open ports for their own editors and tools.
fn is_agent(argv: &[String]) -> bool {
    let named = argv.first().map(|program| stem(program));
    matches!(named.as_deref(), Some("claude" | "codex")) || { argv.iter().take(3) }.any(|arg| {
        let arg = arg.replace('\\', "/");
        arg.contains("@anthropic-ai/claude-code/") || arg.contains("@openai/codex/")
    })
}

/// A program's file name, without what says it is a program.
fn stem(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let ends = [".exe", ".js", ".mjs", ".cjs", ".ts", ".py", ".rb"];
    let end = ends.iter().find(|end| name.to_lowercase().ends_with(*end));
    match end {
        Some(end) if name.len() > end.len() => name[..name.len() - end.len()].to_owned(),
        _ => name.to_owned(),
    }
}

/// What a person would call the program: the script or module an interpreter
/// runs, else the program itself. Never its other arguments, which can hold a
/// password.
fn program(argv: &[String]) -> String {
    let Some(first) = argv.first() else {
        return String::new();
    };
    // A program can write its own title there, version and all.
    let first = first.split(" (").next().unwrap_or(first);
    let own = stem(first);
    let interpreter = own.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let known = ["node", "bun", "deno", "python", "Python", "ruby", "php"];
    if !known.contains(&interpreter) {
        return own;
    }
    let mut args = argv[1..].iter();
    while let Some(arg) = args.next() {
        if arg == "-m" {
            return args.next().cloned().unwrap_or(own);
        }
        // Code, not a file.
        if matches!(arg.as_str(), "-c" | "-e" | "-p" | "--eval" | "--print") {
            return own;
        }
        // Options that take a file or name first.
        if matches!(arg.as_str(), "-r" | "--require" | "--import" | "--loader") {
            args.next();
        } else if !arg.starts_with('-') && !matches!(arg.as_str(), "run" | "x") {
            return stem(arg);
        }
    }
    own
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// One spelling per folder, for one that exists.
fn on_disk(path: &Path) -> PathBuf {
    paths::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// The processes of this machine, with what is only read for `listening`.
fn processes(listening: &BTreeSet<u32>) -> BTreeMap<u32, Process> {
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, ProcessRefreshKind::new());
    let pids: Vec<Pid> = listening.iter().map(|pid| Pid::from_u32(*pid)).collect();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        ProcessRefreshKind::new()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always)
            .with_environ(UpdateKind::Always),
    );
    let prefix = format!("{SESSION_ID_ENV}=");
    { system.processes().iter() }
        .filter(|(_, process)| process.thread_kind().is_none())
        .map(|(pid, process)| {
            let mut read = Process {
                parent: process.parent().map(Pid::as_u32),
                started: process.start_time(),
                ..Process::default()
            };
            if listening.contains(&pid.as_u32()) {
                let words = process.cmd().iter();
                read.argv = words.map(|w| w.to_string_lossy().into_owned()).collect();
                if read.argv.is_empty() {
                    read.argv = vec![process.name().to_string_lossy().into_owned()];
                }
                read.cwd = process.cwd().map(on_disk);
                read.session = { process.environ().iter() }
                    .find_map(|entry| entry.to_str()?.strip_prefix(&prefix).map(str::to_owned));
            }
            (pid.as_u32(), read)
        })
        .collect()
}

#[cfg(target_os = "linux")]
async fn listening() -> Result<Vec<(SocketAddr, u32)>> {
    Ok(
        tokio::task::spawn_blocking(crate::services::topology::idle_host::sockets::listening)
            .await?,
    )
}

/// What a system command that lists sockets printed.
#[cfg(not(target_os = "linux"))]
async fn printed(program: &str, args: &[&str]) -> Result<String> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let output = tokio::time::timeout(SCAN, command.output())
        .await
        .map_err(|_| anyhow!("{program} took too long to list the open ports"))?
        .map_err(|error| anyhow!("could not run {program} to list the open ports: {error}"))?;
    // lsof answers 1 when nothing listens, or for a process it may not read.
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(all(unix, not(target_os = "linux")))]
async fn listening() -> Result<Vec<(SocketAddr, u32)>> {
    let lsof = "/usr/sbin/lsof";
    let args = ["-nP", "-w", "-iTCP", "-sTCP:LISTEN", "-Fpn"];
    Ok(from_lsof(&printed(lsof, &args).await?))
}

#[cfg(windows)]
async fn listening() -> Result<Vec<(SocketAddr, u32)>> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let netstat = format!(r"{root}\System32\netstat.exe");
    Ok(from_netstat(&printed(&netstat, &["-ano"]).await?))
}

/// `lsof -Fpn`: a `p<pid>` line, then an `n<address>` line for each socket.
#[cfg(any(test, all(unix, not(target_os = "linux"))))]
fn from_lsof(text: &str) -> Vec<(SocketAddr, u32)> {
    let mut pid = None;
    let mut found = Vec::new();
    for line in text.lines() {
        if let Some(id) = line.strip_prefix('p') {
            pid = id.parse().ok();
        } else if let Some(address) = line.strip_prefix('n')
            && let Some(pid) = pid
        {
            // `*` is every address, of either family.
            let address = address.replacen('*', "0.0.0.0", 1);
            found.extend(address.parse().ok().map(|address| (address, pid)));
        }
    }
    found
}

/// `netstat -ano`: protocol, local address, foreign address, state, pid. The
/// state is in the system's language; only a listener has no foreign port.
#[cfg(any(test, windows))]
fn from_netstat(text: &str) -> Vec<(SocketAddr, u32)> {
    text.lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let (&"TCP", local, foreign, pid) =
                (words.first()?, words.get(1)?, words.get(2)?, words.last()?)
            else {
                return None;
            };
            let foreign: SocketAddr = foreign.parse().ok()?;
            let listens = foreign.port() == 0 && foreign.ip().is_unspecified();
            Some((local.parse().ok()?, pid.parse().ok()?)).filter(|_| listens)
        })
        .collect()
}

struct RunningServers {
    engine: EmbeddedClient,
    terminals: Arc<Terminals>,
    home: PathBuf,
    /// Held while looking, so clients that ask at once share one answer.
    last: Mutex<Option<(Instant, Value)>>,
}

impl RunningServers {
    async fn list(&self) -> Result<Value> {
        let mut last = self.last.lock().await;
        if let Some((at, answer)) = &*last
            && at.elapsed() < FRESH
        {
            return Ok(answer.clone());
        }
        let answer = json!({"servers": self.look().await?});
        *last = Some((Instant::now(), answer.clone()));
        Ok(answer)
    }

    async fn look(&self) -> Result<Vec<Server>> {
        let rows = self
            .engine
            .request(Command::Request {
                method: "GET".into(),
                path: "/sessions?state_only=true&include_empty=true".into(),
                payload: None,
            })
            .await?;
        let rows = rows
            .as_array()
            .ok_or_else(|| anyhow!("the engine did not list its sessions"))?
            .clone();
        let listening = listening().await?;
        if listening.is_empty() {
            return Ok(Vec::new());
        }
        let home = self.home.clone();
        let owned = self.terminals.owned_shell_ids();
        let mut commands = self.terminals.commands().await;
        // Reads of folders and of every process.
        tokio::task::spawn_blocking(move || {
            let mut terminals = BTreeMap::new();
            let mut sessions = Vec::new();
            for row in &rows {
                let (Some(id), Some(cwd)) = (row["session_id"].as_str(), row["cwd"].as_str())
                else {
                    continue;
                };
                let place = Place {
                    id: id.to_owned(),
                    cwd: cwd.to_owned(),
                    folder: on_disk(Path::new(cwd)),
                };
                if !owned.contains(id) {
                    sessions.push(place);
                } else if let Some(shell) = claudemon::shell_jobs::shell_pid(id) {
                    let command = commands.remove(id);
                    terminals.insert(shell, Terminal { place, command });
                }
            }
            let pids = listening.iter().map(|(_, pid)| *pid).collect();
            Evidence {
                hub: std::process::id(),
                home: Some(on_disk(&home)),
                processes: processes(&pids),
                listening,
                terminals,
                sessions,
            }
            .servers()
        })
        .await
        .map_err(Into::into)
    }
}

/// Registers `sessions.servers`: `{servers: [{port, exposed, pid, program,
/// cwd, sessionId, terminalId, command, folder, sessions}]}`, by port.
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    engine: EmbeddedClient,
    terminals: Arc<Terminals>,
    home: PathBuf,
) {
    let servers = Arc::new(RunningServers {
        engine,
        terminals,
        home,
        last: Mutex::default(),
    });
    registrar.handler(
        workspacer_kernel::methods::SESSIONS_SERVERS,
        move |_, _: Value| {
            let servers = servers.clone();
            async move { servers.list().await }
        },
    );
}

#[cfg(test)]
mod tests;
