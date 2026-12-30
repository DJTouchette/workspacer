//! Agent shells: one hub-owned shell per agent, attached while shown. The
//! loop's bookkeeping for each (`Shell`) and the window's projection
//! (`SessionsState::terminals`).
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

use crate::controller::*;
use crate::kernel::{SessionId, methods};
use crate::topology::federation;

pub(crate) enum ShellStep {
    Created(Result<Value>),
    /// A saved command was asked for again in the terminal it ran in.
    Again(Result<Value>),
    Attached(Result<Value>),
    Input(Result<Value>),
    Resized,
    Keepalive(Result<Value>),
}

/// Loop-side bookkeeping for one agent's shell; the window's projection is
/// `SessionsState::terminals`.
pub(crate) struct Shell {
    pub(crate) id: Option<String>,
    pub(crate) cwd: String,
    /// The window shows this terminal: keep its output streaming.
    pub(crate) wanted: bool,
    pub(crate) attached: bool,
    /// Its screen was shown here.
    pub(crate) seen: bool,
    /// Its screen was emptied for a replay that has not come.
    pub(crate) blank: bool,
    /// Bumped when the shell is replaced; older completions are ignored.
    pub(crate) generation: u64,
    pub(crate) input: Vec<u8>,
    pub(crate) input_busy: bool,
    pub(crate) size: (u16, u16),
    pub(crate) resize_pending: bool,
    pub(crate) resize_busy: bool,
    pub(crate) last_keepalive: Instant,
    /// Detaches the hub has not answered yet. It runs one connection's calls
    /// side by side, so an attach sent meanwhile could be served first and
    /// then undone: attaches wait for none.
    pub(crate) detaching: tokio::sync::watch::Sender<usize>,
}

impl Shell {
    fn new(cwd: String, size: (u16, u16)) -> Self {
        Self {
            id: None,
            cwd,
            wanted: false,
            attached: false,
            seen: false,
            blank: true,
            generation: 0,
            input: Vec::new(),
            input_busy: false,
            size,
            resize_pending: false,
            resize_busy: false,
            last_keepalive: Instant::now(),
            detaching: Default::default(),
        }
    }
}

/// Keyboard input is batched per call; this much may queue behind a slow hub.
pub(crate) const MAX_TERMINAL_INPUT: usize = 1024 * 1024;

pub(crate) const TERMINAL_KEEPALIVE: Duration = Duration::from_secs(8);

impl ControllerLoop {
    pub(crate) fn set_terminal(
        &mut self,
        agent: &str,
        f: impl FnOnce(&mut crate::sessions::terminal::Terminal),
    ) {
        let entry = self
            .view
            .sessions
            .terminals
            .entry(agent.into())
            .or_insert_with(|| crate::sessions::terminal::Terminal {
                agent: agent.to_owned(),
                ..Default::default()
            });
        f(entry);
        self.dirty = true;
    }

    pub(crate) fn forget_shell_row(&mut self, id: &str) {
        if self.sessions.remove(id).is_some() {
            self.fleet_dirty = true;
        }
    }

    /// Take on a running shell this connection did not start. Shown, it
    /// attaches; until then only its row is kept off the session list.
    pub(crate) fn adopt_shell(&mut self, agent: String, id: String) {
        use crate::sessions::terminal::{DEFAULT_COLS, DEFAULT_ROWS, Status};
        if id.is_empty() || crate::sessions::terminal::one_off(&agent) {
            return;
        }
        self.shell_generation += 1;
        self.forget_shell_row(&id);
        self.shells.insert(
            agent.clone(),
            Shell {
                id: Some(id.clone()),
                generation: self.shell_generation,
                ..Shell::new(String::new(), (DEFAULT_COLS, DEFAULT_ROWS))
            },
        );
        self.set_terminal(&agent, |t| {
            t.shell = Some(id);
            t.status = Status::Detached;
        });
    }

    /// `id` is the session's shell, as the window has it. One this connection
    /// holds and nobody has replaced stays: the window hears of it and
    /// decides between the two.
    async fn follow_shell(&mut self, agent: String, id: String) {
        use crate::sessions::terminal::Status;
        let Some(shell) = self.shells.get_mut(&agent) else {
            self.adopt_shell(agent, id);
            return;
        };
        let superseded = match &shell.id {
            Some(old) => *old != id && self.view.sessions.ended_shells.contains(old),
            // Not while one is starting here (a lost connection starts none).
            None => {
                !self.view.shell.connected
                    || self
                        .view
                        .sessions
                        .terminals
                        .get(agent.as_str())
                        .is_some_and(|t| matches!(t.status, Status::Exited | Status::Failed))
            }
        };
        if !superseded {
            return;
        }
        self.shell_generation += 1;
        shell.generation = self.shell_generation;
        shell.attached = false;
        shell.input.clear();
        shell.input_busy = false;
        shell.resize_busy = false;
        shell.resize_pending = true;
        let wanted = shell.wanted;
        let old = shell.id.replace(id.clone());
        self.forget_shell_row(&id);
        self.set_terminal(&agent, |t| {
            t.shell = Some(id);
            t.status = Status::Detached;
            t.error = None;
        });
        if let Some(old) = old {
            // Two chats started one at once: the other's was kept. (After a
            // restart this one is gone already.)
            self.kill_shell(old);
        }
        if wanted && self.view.shell.connected {
            self.attach_shell(&agent).await;
        }
    }

    fn shell_is_over(&mut self, id: String) {
        std::sync::Arc::make_mut(&mut self.view.sessions.ended_shells).insert(id);
        self.dirty = true;
    }

    pub(crate) async fn terminal(&mut self, command: crate::sessions::terminal::Command) {
        use crate::sessions::terminal::{Command as T, Status};
        match command {
            T::Adopt(known) => {
                for (agent, id) in known {
                    if !self.shells.contains_key(&agent) {
                        self.adopt_shell(agent, id);
                    }
                }
            }
            T::Track { shells, ended } => {
                let known = std::sync::Arc::make_mut(&mut self.view.sessions.ended_shells);
                let over: Vec<_> = ended.difference(known).cloned().collect();
                known.extend(over.iter().cloned());
                for id in over {
                    self.forget_shell_row(&id);
                }
                let hidden: Vec<_> = self
                    .shells
                    .iter()
                    .filter(|(_, shell)| !shell.wanted)
                    .filter_map(|(agent, shell)| Some((agent.clone(), shell.id.clone()?)))
                    .filter(|(_, id)| ended.contains(id))
                    .collect();
                for (agent, id) in hidden {
                    self.shells.remove(&agent);
                    self.view.sessions.terminal_feed.forget(&id);
                    self.view.sessions.terminals.remove(agent.as_str());
                    self.dirty = true;
                    if shells.contains_key(&agent) {
                        // It may be the one of two started at once that the
                        // window did not keep: nobody could reach it.
                        self.kill_shell(id);
                    }
                }
                for (agent, id) in shells {
                    if !self.view.sessions.ended_shells.contains(&id) {
                        self.follow_shell(agent, id).await;
                    }
                }
            }
            T::Open {
                agent,
                cwd,
                cols,
                rows,
            } => {
                // A launch shown ahead of its receipt: no shell is started
                // under an id the hub may yet replace, in a folder that may
                // not be where the agent runs. The window opens it once the
                // receipt names the session.
                if self.launching(&agent.as_str().into()) {
                    return;
                }
                let shell = self
                    .shells
                    .entry(agent.clone())
                    .or_insert_with(|| Shell::new(cwd.clone(), (cols, rows)));
                shell.wanted = true;
                if shell.cwd.is_empty() {
                    shell.cwd = cwd;
                }
                if shell.size != (cols, rows) {
                    shell.size = (cols, rows);
                    shell.resize_pending = shell.id.is_some();
                }
                if !self.view.shell.connected {
                    self.set_terminal(&agent, |t| {
                        t.status = Status::Failed;
                        t.error = Some("Reconnect to the hub to open a terminal.".into());
                    });
                    return;
                }
                let shell = &self.shells[&agent];
                match (&shell.id, shell.attached) {
                    (Some(_), true) => {}
                    (Some(_), false) => self.attach_shell(&agent).await,
                    // Looking at a command that ended does not run it.
                    (None, _) if crate::sessions::terminal::SavedRun::of(&agent).is_some() => {}
                    (None, _) => self.create_shell(&agent),
                }
                self.flush_resize(&agent);
            }
            T::Run { agent, cols, rows } => {
                let Some(run) = crate::sessions::terminal::SavedRun::of(&agent) else {
                    return;
                };
                let shell = self
                    .shells
                    .entry(agent.clone())
                    .or_insert_with(|| Shell::new(run.cwd.clone(), (cols, rows)));
                shell.wanted = true;
                shell.cwd = run.cwd.clone();
                let (id, generation) = (shell.id.clone(), shell.generation);
                let starting = id.is_none()
                    && self
                        .view
                        .sessions
                        .terminals
                        .get(agent.as_str())
                        .is_some_and(|t| t.status == Status::Starting);
                if !self.view.shell.connected {
                    self.set_terminal(&agent, |t| {
                        t.status = Status::Failed;
                        t.error = Some("Reconnect to the hub to run this command.".into());
                    });
                } else if id.is_none() && !starting {
                    self.create_shell(&agent);
                } else if id.is_some() {
                    if !self.shells[&agent].attached {
                        self.attach_shell(&agent).await;
                    }
                    let (backend, epoch) = (self.backend.clone(), self.epoch);
                    self.push_in_flight(Box::pin(async move {
                        let result = run_saved(backend, &run, (cols, rows), false).await;
                        Completion::Terminal(epoch, agent, generation, ShellStep::Again(result))
                    }));
                }
            }
            T::Hide { agent } => {
                let Some(shell) = self.shells.get_mut(&agent) else {
                    return;
                };
                shell.wanted = false;
                let detach = shell.attached.then(|| shell.id.clone()).flatten();
                shell.attached = false;
                if let Some(id) = detach {
                    let backend = self.backend.clone();
                    let detaching = shell.detaching.clone();
                    detaching.send_modify(|n| *n += 1);
                    // A failed one is let go: the lease also lapses on its own.
                    tokio::spawn(async move {
                        let _ = backend
                            .call(methods::SESSIONS_DETACH_TERMINAL, json!({"sessionId":id}))
                            .await;
                        detaching.send_modify(|n| *n -= 1);
                    });
                    self.set_terminal(&agent, |t| {
                        if t.status == Status::Live || t.status == Status::Attaching {
                            t.status = Status::Detached;
                        }
                    });
                }
                if self.view.sessions.terminals.contains_key(agent.as_str()) {
                    self.set_terminal(&agent, |t| {
                        t.replaced = false;
                        if t.status == Status::Away {
                            // With no shell yet, none runs in the background.
                            t.status = match t.shell {
                                Some(_) => Status::Detached,
                                None => Status::Failed,
                            };
                            t.error = None;
                        }
                    });
                }
                self.subscribe().await;
            }
            T::Input { agent, bytes } => {
                let Some(shell) = self.shells.get_mut(&agent) else {
                    return;
                };
                // Its machine is out of reach and its screen stands still:
                // nothing is typed there unseen (see [`Status::Away`]).
                let away = self
                    .view
                    .sessions
                    .terminals
                    .get(agent.as_str())
                    .is_some_and(|t| t.status == Status::Away);
                if federation::host_of(&agent).is_some()
                    && shell.wanted
                    && !shell.attached
                    && (away || shell.id.is_some())
                {
                    return;
                }
                if shell.input.len() + bytes.len() > MAX_TERMINAL_INPUT {
                    self.set_terminal(&agent, |t| {
                        t.error = Some(
                            "Input is arriving faster than the hub accepts it; some was not sent."
                                .into(),
                        );
                    });
                    return;
                }
                shell.input.extend_from_slice(&bytes);
                self.flush_input(&agent);
            }
            T::Resize { agent, cols, rows } => {
                let Some(shell) = self.shells.get_mut(&agent) else {
                    return;
                };
                if shell.size != (cols, rows) {
                    shell.size = (cols, rows);
                    shell.resize_pending = true;
                    self.flush_resize(&agent);
                }
            }
            T::Close { agent } => {
                if let Some(shell) = self.shells.remove(&agent)
                    && let Some(id) = shell.id
                {
                    self.kill_shell(id);
                }
                if self
                    .view
                    .sessions
                    .terminals
                    .remove(agent.as_str())
                    .is_some()
                {
                    self.dirty = true;
                }
                self.subscribe().await;
            }
            T::Restart {
                agent,
                cwd,
                cols,
                rows,
            } => {
                if self.launching(&agent.as_str().into()) {
                    return;
                }
                if let Some(id) = self.shells.get_mut(&agent).and_then(|s| s.id.take()) {
                    if crate::sessions::terminal::SavedRun::of(&agent).is_some() {
                        // The hub ends it before it runs the command again.
                        self.view.sessions.terminal_feed.forget(&id);
                        self.shell_is_over(id);
                    } else {
                        self.kill_shell(id);
                    }
                }
                if let Some(shell) = self.shells.get_mut(&agent) {
                    shell.cwd = cwd;
                    shell.size = (cols, rows);
                    shell.wanted = true;
                    shell.attached = false;
                    shell.input.clear();
                } else {
                    return Box::pin(self.terminal(T::Open {
                        agent,
                        cwd,
                        cols,
                        rows,
                    }))
                    .await;
                }
                if self.view.shell.connected {
                    self.start_shell(&agent, true);
                }
                self.subscribe().await;
            }
        }
    }

    /// End a shell's process on the hub (it and its foreground job) and stop
    /// listening to it.
    fn kill_shell(&mut self, id: String) {
        self.view.sessions.terminal_feed.forget(&id);
        self.shell_is_over(id.clone());
        let backend = self.backend.clone();
        tokio::spawn(async move {
            let _ = backend
                .call(
                    methods::SESSIONS_SIGNAL,
                    json!({"sessionId":id,"signal":"SIGKILL"}),
                )
                .await;
        });
    }

    pub(crate) fn create_shell(&mut self, agent: &str) {
        self.start_shell(agent, false);
    }

    /// `restart`: a saved command's terminal is ended first.
    fn start_shell(&mut self, agent: &str, restart: bool) {
        use crate::sessions::terminal::Status;
        self.shell_generation += 1;
        let generation = self.shell_generation;
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        shell.generation = generation;
        shell.id = None;
        shell.attached = false;
        shell.seen = false;
        shell.input_busy = false;
        shell.resize_busy = false;
        shell.resize_pending = false;
        let (cwd, (cols, rows)) = (shell.cwd.clone(), shell.size);
        self.set_terminal(agent, |t| {
            t.status = Status::Starting;
            t.error = None;
            t.replaced = false;
            t.shell = None;
        });
        let shown = federation::there(&cwd).to_owned();
        self.set_terminal(agent, |t| t.cwd = shown);
        let backend = self.backend.clone();
        let (epoch, agent) = (self.epoch, agent.to_owned());
        // Its folder names the machine it is on, or it would start here.
        if federation::machine_of(&cwd) != federation::host_of(&agent) {
            self.set_terminal(&agent, |t| {
                t.status = Status::Failed;
                t.error = Some("This session’s folder is not known.".into());
            });
            return;
        }
        if let Some(run) = crate::sessions::terminal::SavedRun::of(&agent) {
            self.push_in_flight(Box::pin(async move {
                let result = run_saved(backend, &run, (cols, rows), restart).await;
                Completion::Terminal(epoch, agent, generation, ShellStep::Created(result))
            }));
            return;
        }
        if let Some((params, _)) = crate::sessions::terminal::one_off_params(&agent, cols, rows) {
            self.push_in_flight(Box::pin(async move {
                let result = backend.call(methods::TERMINALS_CREATE, params).await;
                Completion::Terminal(epoch, agent, generation, ShellStep::Created(result))
            }));
            return;
        }
        self.push_in_flight(Box::pin(async move {
            // The shared default shell, read fresh: a change in Settings (here
            // or on desktop) applies to the next shell; running ones keep theirs.
            // An unreadable setting fails the start rather than guessing a shell.
            // A linked machine's shell is the one set there.
            let config = match federation::host_of(&agent) {
                Some(host) => format!("hub:{host}/{}", methods::CONFIG_GET),
                None => methods::CONFIG_GET.to_owned(),
            };
            let result = match backend.call(&config, json!({})).await {
                Ok(config) => {
                    let shell = crate::sessions::terminal::configured_shell(&config);
                    let params = crate::sessions::terminal::create_params(&cwd, cols, rows, &shell);
                    backend.call(methods::TERMINALS_CREATE, params).await
                }
                Err(error) => Err(error),
            };
            Completion::Terminal(epoch, agent, generation, ShellStep::Created(result))
        }));
    }

    /// A saved command moved to the new shell `id`.
    async fn take_run_shell(&mut self, agent: &str, id: String) {
        self.shell_generation += 1;
        let generation = self.shell_generation;
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        shell.generation = generation;
        shell.attached = false;
        shell.input.clear();
        shell.input_busy = false;
        shell.resize_busy = false;
        shell.resize_pending = true;
        let wanted = shell.wanted;
        if let Some(old) = shell.id.replace(id.clone()) {
            self.view.sessions.terminal_feed.forget(&old);
            self.shell_is_over(old);
        }
        self.forget_shell_row(&id);
        self.set_terminal(agent, |t| {
            t.shell = Some(id);
            t.status = crate::sessions::terminal::Status::Detached;
            t.error = None;
        });
        if wanted {
            self.attach_shell(agent).await;
        }
    }

    pub(crate) async fn attach_shell(&mut self, agent: &str) {
        use crate::sessions::terminal::Status;
        let gone = self.unreachable(agent);
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        let Some(id) = shell.id.clone() else {
            return;
        };
        if gone {
            // Asking would only empty the screen that is still there.
            self.terminal_away(agent);
            return;
        }
        shell.attached = true;
        shell.blank = true;
        shell.last_keepalive = Instant::now();
        let generation = shell.generation;
        let mut detaching = shell.detaching.subscribe();
        // Whatever arrives next is the attach's replay of the whole screen.
        self.view.sessions.terminal_feed.reset(&id);
        self.set_terminal(agent, |t| {
            t.status = Status::Attaching;
            t.error = None;
            t.shell = Some(id.clone());
            t.attach += 1;
        });
        // Subscribe before attaching: the replay is published immediately.
        self.subscribe().await;
        let backend = self.backend.clone();
        let (epoch, agent) = (self.epoch, agent.to_owned());
        self.push_in_flight(Box::pin(async move {
            // Err: the terminal was closed, and its generation is stale.
            let _ = detaching.wait_for(|n| *n == 0).await;
            let result = backend
                .call(methods::SESSIONS_ATTACH_TERMINAL, json!({"sessionId":id}))
                .await;
            Completion::Terminal(epoch, agent, generation, ShellStep::Attached(result))
        }));
    }

    pub(crate) fn flush_input(&mut self, agent: &str) {
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        let Some(id) = shell.id.clone() else {
            return;
        };
        if shell.input_busy || shell.input.is_empty() || !self.view.shell.connected {
            return;
        }
        shell.input_busy = true;
        let bytes = std::mem::take(&mut shell.input);
        let generation = shell.generation;
        let backend = self.backend.clone();
        let (epoch, agent) = (self.epoch, agent.to_owned());
        self.push_in_flight(Box::pin(async move {
            use base64::Engine;
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            let result = backend
                .call(
                    methods::SESSIONS_TERMINAL_INPUT,
                    json!({"sessionId":id,"bytesB64":encoded}),
                )
                .await;
            Completion::Terminal(epoch, agent, generation, ShellStep::Input(result))
        }));
    }

    pub(crate) fn flush_resize(&mut self, agent: &str) {
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        let Some(id) = shell.id.clone() else {
            return;
        };
        if shell.resize_busy || !shell.resize_pending || !self.view.shell.connected {
            return;
        }
        shell.resize_busy = true;
        shell.resize_pending = false;
        let (cols, rows) = shell.size;
        let generation = shell.generation;
        let backend = self.backend.clone();
        let (epoch, agent) = (self.epoch, agent.to_owned());
        self.push_in_flight(Box::pin(async move {
            let result = backend
                .call(
                    methods::SESSIONS_TERMINAL_RESIZE,
                    json!({"sessionId":id,"cols":cols,"rows":rows}),
                )
                .await;
            {
                let _ = result;
                Completion::Terminal(epoch, agent, generation, ShellStep::Resized)
            }
        }));
    }

    pub(crate) fn keep_terminals_alive(&mut self) {
        let due: Vec<_> = self
            .shells
            .iter_mut()
            .filter(|(_, s)| s.attached && s.last_keepalive.elapsed() >= TERMINAL_KEEPALIVE)
            .filter_map(|(agent, s)| {
                s.last_keepalive = Instant::now();
                Some((agent.clone(), s.id.clone()?, s.generation))
            })
            .collect();
        for (agent, id, generation) in due {
            let backend = self.backend.clone();
            let epoch = self.epoch;
            self.push_in_flight(Box::pin(async move {
                let result = backend
                    .call(
                        methods::SESSIONS_TERMINAL_KEEPALIVE,
                        json!({"sessionId":id}),
                    )
                    .await;
                Completion::Terminal(epoch, agent, generation, ShellStep::Keepalive(result))
            }));
        }
    }

    /// Terminals said to be out of reach whose machine is linked: what told
    /// so was missed, or came before the last answer over the old link.
    pub(crate) async fn retry_terminals_away(&mut self) {
        use crate::sessions::terminal::Status;
        if !self.view.shell.connected {
            return;
        }
        let terminals = &self.view.sessions.terminals;
        let due: Vec<_> = self
            .shells
            .iter()
            .filter(|(agent, s)| {
                let shown = terminals.get(agent.as_str());
                s.wanted
                    && s.last_keepalive.elapsed() >= TERMINAL_KEEPALIVE
                    && shown.is_some_and(|t| t.status == Status::Away)
                    && !self.unreachable(agent)
            })
            .map(|(agent, _)| agent.clone())
            .collect();
        for agent in due {
            self.resume_shell(&agent).await;
        }
    }

    /// On a machine whose link is known to be down.
    fn unreachable(&self, agent: &str) -> bool {
        federation::host_of(agent).is_some_and(|host| !self.view.topology.peers.reachable(host))
    }

    /// Whether `error` came of the link to the machine `agent` is on.
    fn unlinked(&self, agent: &str, error: &str) -> bool {
        self.unreachable(agent)
            || federation::host_of(agent).is_some() && error.contains(federation::NOT_LINKED)
    }

    /// Show the shell again, or start the one that could not be started.
    async fn resume_shell(&mut self, agent: &str) {
        use crate::sessions::terminal::Status;
        let terminals = &self.view.sessions.terminals;
        if self.shells.get(agent).is_some_and(|s| s.id.is_some()) {
            self.attach_shell(agent).await;
        } else if let Some(t) = terminals.get(agent).filter(|t| t.status == Status::Away) {
            let replaced = t.replaced;
            self.create_shell(agent);
            self.set_terminal(agent, |t| t.replaced = replaced);
            let shell = self.shells.get_mut(agent).unwrap();
            shell.last_keepalive = Instant::now();
        }
    }

    pub(crate) fn agent_of_shell(&self, id: &str) -> Option<String> {
        self.shells
            .iter()
            .find(|(_, s)| s.id.as_deref() == Some(id))
            .map(|(agent, _)| agent.clone())
    }

    pub(crate) async fn terminal_bytes(&mut self, id: &str, data: &Value) {
        use base64::Engine;
        let Some(agent) = self.agent_of_shell(id) else {
            return;
        };
        if !self.shells[&agent].attached {
            return;
        }
        let Some(bytes) = data
            .as_str()
            .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        else {
            return;
        };
        if self.view.sessions.terminal_feed.push(id, &bytes) {
            // Only a status change republishes; the bytes wake the window
            // through the feed.
            match self
                .view
                .sessions
                .terminals
                .get(agent.as_str())
                .map(|t| t.status)
            {
                Some(crate::sessions::terminal::Status::Attaching) => self
                    .set_terminal(&agent, |t| {
                        t.status = crate::sessions::terminal::Status::Live
                    }),
                None => self.set_terminal(&agent, |_| {}),
                Some(_) => {}
            }
        } else {
            // The window fell behind; a fresh attach replays the screen.
            self.attach_shell(&agent).await;
        }
    }

    /// `pty.exit` (the shell ended) or `pty.desync` (its stream broke).
    pub(crate) async fn terminal_signal(&mut self, id: &str, exited: bool) {
        let Some(agent) = self.agent_of_shell(id) else {
            return;
        };
        if exited {
            self.shell_ended(&agent, id).await;
        } else if self.shells[&agent].attached {
            self.attach_shell(&agent).await;
        }
    }

    pub(crate) async fn shell_ended(&mut self, agent: &str, id: &str) {
        if let Some(shell) = self.shells.get_mut(agent) {
            shell.id = None;
            shell.attached = false;
            shell.input.clear();
        }
        self.shell_is_over(id.to_owned());
        self.set_terminal(agent, |t| {
            t.status = crate::sessions::terminal::Status::Exited;
            t.shell = None;
        });
        self.subscribe().await;
    }

    pub(crate) async fn terminal_done(&mut self, agent: String, generation: u64, step: ShellStep) {
        use crate::sessions::terminal::Status;
        if self
            .shells
            .get(&agent)
            .is_none_or(|s| s.generation != generation)
        {
            // A shell that started for a request since replaced (its window
            // closed, or closed and opened again, or the terminal restarted):
            // nobody will ever attach to it, so end it.
            if let ShellStep::Created(Ok(value)) = &step
                && let Some(id) = crate::wire::dto::session::named_session(value)
                && self.shells.get(&agent).and_then(|s| s.id.as_deref()) != Some(id.as_str())
            {
                self.kill_shell(id.into_string());
            }
            return;
        }
        match step {
            ShellStep::Created(result) => {
                // A hub older than these terminals ignores what it was asked
                // to run and starts a login shell; it is ended, not shown.
                let named = crate::sessions::terminal::one_off_params(&agent, 0, 0);
                let echoed = |v: &serde_json::Value| {
                    named.as_ref().is_none_or(|(_, named)| {
                        named
                            .as_object()
                            .is_some_and(|named| named.iter().all(|(key, value)| v[key] == *value))
                    })
                };
                let result = result.and_then(|v| match echoed(&v) {
                    false => {
                        if let Some(id) = crate::wire::dto::session::named_session(&v) {
                            self.kill_shell(id.into_string());
                        }
                        Err(anyhow!(
                            "this hub cannot open sign-in or install terminals; update Workspacer on the hub's machine."
                        ))
                    }
                    true => Ok(v),
                });
                let id = result.and_then(|v| {
                    crate::wire::dto::session::named_session(&v)
                        .map(SessionId::into_string)
                        .ok_or_else(|| anyhow!("The hub started no shell (no session id)."))
                });
                match id {
                    Ok(id) => {
                        self.forget_shell_row(&id);
                        let shell = self.shells.get_mut(&agent).unwrap();
                        shell.id = Some(id.clone());
                        self.set_terminal(&agent, |t| t.shell = Some(id));
                        if self.shells[&agent].wanted {
                            self.attach_shell(&agent).await;
                        } else {
                            self.set_terminal(&agent, |t| t.status = Status::Detached);
                        }
                        self.flush_input(&agent);
                    }
                    Err(error)
                        if self.shells[&agent].wanted
                            && crate::sessions::terminal::SavedRun::of(&agent).is_none()
                            && self.unlinked(&agent, &error.to_string()) =>
                    {
                        self.terminal_away(&agent)
                    }
                    Err(error) => {
                        let why = terminal_refusal(&agent, error.to_string());
                        self.set_terminal(&agent, |t| {
                            t.status = Status::Failed;
                            t.error = Some(format!("Couldn’t start a terminal: {why}"));
                        })
                    }
                }
            }
            ShellStep::Again(Ok(value)) => {
                let Some(id) = crate::wire::dto::session::named_session(&value)
                    .map(SessionId::into_string)
                    .filter(|id| self.shells[&agent].id.as_ref() != Some(id))
                else {
                    return;
                };
                // The one it ran in had ended; this is a new one.
                self.take_run_shell(&agent, id).await;
            }
            ShellStep::Again(Err(error)) => self.set_terminal(&agent, |t| {
                t.error = Some(format!("Couldn’t run the command: {error}"));
            }),
            ShellStep::Attached(Ok(_)) => {
                let shell = self.shells.get_mut(&agent).unwrap();
                shell.seen = true;
                shell.blank = false;
                self.set_terminal(&agent, |t| {
                    if t.status == Status::Attaching {
                        t.status = Status::Live;
                    }
                });
                self.flush_resize(&agent);
            }
            ShellStep::Attached(Err(error)) => {
                let message = error.to_string();
                let id = self.shells[&agent].id.clone().unwrap_or_default();
                let shell = self.shells.get_mut(&agent).unwrap();
                shell.attached = false;
                let seen = shell.seen;
                if self.unlinked(&agent, &message) {
                    self.terminal_away(&agent);
                } else if message.contains("no PTY") || message.contains("not found") {
                    // A remembered shell that no longer exists: start over.
                    self.shell_is_over(id.clone());
                    self.view.sessions.terminal_feed.forget(&id);
                    if self.shells[&agent].wanted
                        && crate::sessions::terminal::SavedRun::of(&agent).is_none()
                    {
                        if seen {
                            // Typed for the one that is gone, maybe in part.
                            self.shells.get_mut(&agent).unwrap().input.clear();
                        }
                        // What was on screen is gone with it: that is said,
                        // also when this one ends before it was shown.
                        let terminal = self.view.sessions.terminals.get(agent.as_str());
                        let replaced = seen || terminal.is_some_and(|t| t.replaced);
                        self.create_shell(&agent);
                        self.set_terminal(&agent, |t| t.replaced = replaced);
                    } else {
                        self.shell_ended(&agent, &id).await;
                    }
                } else {
                    let why = terminal_refusal(&agent, message);
                    self.set_terminal(&agent, |t| {
                        t.status = Status::Failed;
                        t.error = Some(format!("Couldn’t attach to the terminal: {why}"));
                    });
                }
                self.subscribe().await;
            }
            ShellStep::Input(result) => {
                self.shells.get_mut(&agent).unwrap().input_busy = false;
                if let Err(error) = result {
                    let why = terminal_refusal(&agent, error.to_string());
                    self.set_terminal(&agent, |t| {
                        t.error = Some(format!("Input was not delivered: {why}"))
                    });
                } else if self
                    .view
                    .sessions
                    .terminals
                    .get(agent.as_str())
                    .is_some_and(|t| {
                        t.error
                            .as_deref()
                            .is_some_and(|e| e.starts_with("Input was not delivered"))
                    })
                {
                    self.set_terminal(&agent, |t| t.error = None);
                }
                self.flush_input(&agent);
            }
            ShellStep::Resized => {
                self.shells.get_mut(&agent).unwrap().resize_busy = false;
                self.flush_resize(&agent);
            }
            ShellStep::Keepalive(Err(error)) if error.is::<crate::wire::bus::Refused>() => {
                // Nothing streams it any more (its lease lapsed, or the
                // stream ended): attach again, which replays the screen.
                if self.shells[&agent].attached {
                    self.attach_shell(&agent).await;
                }
            }
            ShellStep::Keepalive(_) => {}
        }
    }

    /// After a reconnect, resume every terminal still on screen.
    pub(crate) async fn reopen_terminals(&mut self) {
        let agents: Vec<_> = self
            .shells
            .iter()
            .filter(|(_, s)| s.wanted)
            .map(|(agent, s)| (agent.clone(), s.id.is_some()))
            .collect();
        for (agent, exists) in agents {
            if exists {
                self.attach_shell(&agent).await;
            } else if crate::sessions::terminal::SavedRun::of(&agent).is_none()
                && self
                    .view
                    .sessions
                    .terminals
                    .get(agent.as_str())
                    .is_none_or(|t| t.status != crate::sessions::terminal::Status::Exited)
            {
                self.create_shell(&agent);
            }
        }
    }

    /// A linked machine is back: what is shown of it is attached again, since
    /// the new link shows nothing yet. A `resync` of the same link still
    /// shows what was attached.
    pub(crate) async fn reattach_terminals_on(&mut self, host: &str, resync: bool) {
        let shown: Vec<_> = self
            .shells
            .iter()
            .filter(|(agent, s)| {
                s.wanted && !(resync && s.attached) && federation::host_of(agent) == Some(host)
            })
            .map(|(agent, _)| agent.clone())
            .collect();
        for agent in shown {
            self.resume_shell(&agent).await;
        }
    }

    /// The link to `host` is gone: what is shown of it stands still.
    pub(crate) fn terminals_away_on(&mut self, host: &str) {
        let shown: Vec<_> = self
            .shells
            .iter()
            .filter(|(agent, s)| {
                // One that was being started then, or whose start has just
                // failed for it, is started when the machine is back.
                let known = federation::machine_of(&s.cwd) == Some(host);
                let saved = crate::sessions::terminal::SavedRun::of(agent).is_some();
                s.wanted
                    && federation::host_of(agent) == Some(host)
                    && (s.id.is_some() || known && !saved)
            })
            .map(|(agent, _)| agent.clone())
            .collect();
        for agent in shown {
            let shown = self.view.sessions.terminals.get(agent.as_str());
            if shown.is_some_and(|t| t.status == crate::sessions::terminal::Status::Exited) {
                continue;
            }
            self.terminal_away(&agent);
        }
    }

    fn terminal_away(&mut self, agent: &str) {
        let (Some(host), Some(shell)) = (federation::host_of(agent), self.shells.get_mut(agent))
        else {
            return;
        };
        const LOST: &str = " What you typed last may not have arrived.";
        let before = self
            .view
            .sessions
            .terminals
            .get(agent)
            .and_then(|t| t.error.as_deref())
            .is_some_and(|e| e.starts_with("Input was not delivered") || e.ends_with(LOST));
        // Calls still under way answer for the link that is gone.
        self.shell_generation += 1;
        shell.generation = self.shell_generation;
        let typing = before || shell.input_busy || !shell.input.is_empty();
        let still = shell.seen && !shell.blank;
        shell.attached = false;
        shell.input.clear();
        shell.input_busy = false;
        shell.resize_pending |= shell.resize_busy;
        shell.resize_busy = false;
        let mut error = match still {
            true => format!(
                "{host} is not connected. This is the screen as it last was, and what you type is not sent. It goes on when {host} is back."
            ),
            false => format!("{host} is not connected. The terminal opens when {host} is back."),
        };
        if typing {
            error += LOST;
        }
        self.set_terminal(agent, |t| {
            t.status = crate::sessions::terminal::Status::Away;
            t.error = Some(error);
        });
    }

    pub(crate) fn terminals_disconnected(&mut self) {
        use crate::sessions::terminal::Status;
        let mut changed = Vec::new();
        let mut unanswered = Vec::new();
        for (agent, shell) in &mut self.shells {
            shell.attached = false;
            shell.input.clear();
            shell.input_busy = false;
            shell.resize_busy = false;
            if shell.id.is_none() && crate::sessions::terminal::SavedRun::of(agent).is_some() {
                unanswered.push(agent.clone());
            } else if shell.wanted {
                changed.push(agent.clone());
            }
        }
        // Nothing runs a command by itself, so one whose answer is lost is
        // left for the user to ask for again, on screen or not.
        for agent in unanswered {
            self.set_terminal(&agent, |t| {
                if t.status == Status::Starting {
                    t.status = Status::Failed;
                    t.error = Some(
                        "The connection was lost while this command started. Run it again.".into(),
                    );
                }
            });
        }
        for agent in changed {
            self.set_terminal(&agent, |t| {
                if t.status != Status::Exited {
                    t.status = Status::Attaching;
                    t.error = Some(
                        "Connection lost. The terminal resumes when the hub reconnects.".into(),
                    );
                }
            });
        }
    }
}

/// `error` in words, when a linked machine's terminal takes more access than
/// there is.
fn terminal_refusal(agent: &str, error: String) -> String {
    federation::host_of(agent)
        .and_then(|host| federation::explain_terminal(host, &error))
        .unwrap_or(error)
}

/// `terminals.run`, in the shell new terminals start with.
async fn run_saved(
    backend: crate::wire::backend::Backend,
    run: &crate::sessions::terminal::SavedRun,
    size: (u16, u16),
    restart: bool,
) -> Result<Value> {
    let config = backend.call(methods::CONFIG_GET, json!({})).await?;
    let shell = crate::sessions::terminal::configured_shell(&config);
    backend
        .call(methods::TERMINALS_RUN, run.params(size, &shell, restart))
        .await
}
