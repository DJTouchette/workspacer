//! The live app-server process: ownership, lifecycle evidence and cleanup.

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use crate::session::unsent::OnTheWay;

use futures_util::SinkExt;
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

// ── Live client ─────────────────────────────────────────────────────────────

/// Fixed vocabulary only: lifecycle records never include protocol payloads,
/// command arguments, error strings, prompts, or facade credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DriverExit {
    ReservePortFailed,
    SpawnFailed,
    ReadinessFailed,
    ConnectFailed,
    WebsocketClose,
    WebsocketEof,
    WebsocketReadFailed,
    WebsocketWriteFailed,
    WriterTaskFailed,
    OutboundClosed,
    InputClosed,
    DecisionClosed,
    InterruptClosed,
    ModelClosed,
    ChildExited,
    ChildWaitFailed,
    DiscoveryExpired,
    TuiExited,
    FallbackSpawnFailed,
    Superseded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CleanupOutcome {
    NotSpawned,
    Pending,
    GroupGone,
    GroupStillPresent,
    SignalFailed,
    ReapFailed,
    ReapTimedOut,
    // The job could not be terminated, so only the direct child was killed.
    // Never describe a direct-child reap as tree success.
    #[cfg(not(unix))]
    DirectChildOnly,
}

impl CleanupOutcome {
    pub(super) fn failed(self) -> bool {
        matches!(
            self,
            Self::GroupStillPresent | Self::SignalFailed | Self::ReapFailed | Self::ReapTimedOut
        )
    }
}

/// Owns precisely one app-server attempt. No lookup by session id, cwd, or
/// provider name. A superseded driver still cleans THIS handle, never its heir.
pub(super) struct OwnedAppServer {
    pub(super) child: tokio::process::Child,
    pub(super) pid: u32,
    pub(super) session: String,
    pub(super) generation: u64,
    // Once signaling is finished, Drop must never signal the numeric group
    // again: wait() may have released its PID for reuse.
    pub(super) signal_pending: bool,
    pub(super) cleanup: Option<CleanupOutcome>,
    pub(super) exit_status: Option<std::process::ExitStatus>,
    /// Kills the server with the app if the app dies without cleaning up; on
    /// Windows, also how cleanup reaches the server's own children.
    #[cfg_attr(unix, allow(dead_code))]
    pub(super) tie: crate::tied_child::Tie,
    #[cfg(not(unix))]
    pub(super) tree_signaled: bool,
}

impl OwnedAppServer {
    pub(super) fn spawn(cmd: &mut Command, evidence: &DriverEvidence) -> std::io::Result<Self> {
        #[cfg(unix)]
        cmd.process_group(0);
        let (child, tie) = crate::tied_child::spawn(
            cmd.kill_on_drop(true)
                .scrub_host_authority()
                .no_console_window(),
        )?;
        let pid = child.id().expect("newly spawned app-server has a PID");
        crate::session_load::note_agent(&evidence.session, pid);
        Ok(Self {
            child,
            pid,
            session: evidence.session.clone(),
            generation: evidence.generation,
            signal_pending: true,
            cleanup: None,
            exit_status: None,
            tie,
            #[cfg(not(unix))]
            tree_signaled: false,
        })
    }

    /// Observe exit WITHOUT reaping on Unix. The unreaped direct child pins
    /// the group identity even when the server exits before its descendants.
    pub(super) fn has_exited(&mut self) -> std::io::Result<bool> {
        #[cfg(unix)]
        {
            use nix::libc;
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.pid as libc::id_t,
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(unsafe { info.assume_init().si_pid() } != 0)
        }
        #[cfg(not(unix))]
        {
            self.child.try_wait().map(|status| status.is_some())
        }
    }

    pub(super) async fn exited(&mut self) -> std::io::Result<()> {
        loop {
            if self.has_exited()? {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    pub(super) fn signal_owned(&mut self) -> std::io::Result<()> {
        if !self.signal_pending {
            return Ok(());
        }
        self.signal_pending = false;
        #[cfg(unix)]
        {
            // Refuse a numeric group signal if something outside this owner
            // reaped the anchor. WNOWAIT above is essential to this contract.
            self.has_exited()?;
            use nix::{
                errno::Errno,
                sys::signal::{killpg, Signal},
                unistd::Pid,
            };
            match killpg(Pid::from_raw(self.pid as i32), Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => Ok(()),
                Err(err) => Err(std::io::Error::from_raw_os_error(err as i32)),
            }
        }
        #[cfg(not(unix))]
        {
            match self.tie.terminate() {
                Ok(()) => {
                    self.tree_signaled = true;
                    Ok(())
                }
                Err(_) => self.child.start_kill(),
            }
        }
    }

    pub(super) async fn cleanup(&mut self) -> CleanupOutcome {
        if let Some(outcome) = self.cleanup {
            return outcome;
        }
        let signaled = self.signal_owned().is_ok();
        let reaped =
            tokio::time::timeout(std::time::Duration::from_secs(2), self.child.wait()).await;
        if let Ok(Ok(status)) = &reaped {
            self.exit_status = Some(*status);
        }
        let outcome = match reaped {
            Err(_) => CleanupOutcome::ReapTimedOut,
            Ok(Err(_)) => CleanupOutcome::ReapFailed,
            Ok(Ok(_)) if !signaled => CleanupOutcome::SignalFailed,
            Ok(Ok(_)) => {
                #[cfg(unix)]
                {
                    use nix::{errno::Errno, sys::signal::killpg, unistd::Pid};
                    // Probe only after reap. Never send another signal to a
                    // numeric PGID whose anchor has been released.
                    let gone = async {
                        loop {
                            match killpg(Pid::from_raw(self.pid as i32), None) {
                                Err(Errno::ESRCH) => return true,
                                Err(_) => return false,
                                Ok(()) => {
                                    tokio::time::sleep(std::time::Duration::from_millis(20)).await
                                }
                            }
                        }
                    };
                    if tokio::time::timeout(std::time::Duration::from_secs(2), gone).await
                        == Ok(true)
                    {
                        CleanupOutcome::GroupGone
                    } else {
                        CleanupOutcome::GroupStillPresent
                    }
                }
                #[cfg(not(unix))]
                {
                    if self.tree_signaled {
                        CleanupOutcome::GroupGone
                    } else {
                        CleanupOutcome::DirectChildOnly
                    }
                }
            }
        };
        self.cleanup = Some(outcome);
        outcome
    }
}

impl Drop for OwnedAppServer {
    fn drop(&mut self) {
        if self.cleanup.is_none() {
            let signaled = self.signal_owned().is_ok();
            // Cancellation/panic is only best effort: no async wait is possible
            // in Drop. Do not call it verified cleanup.
            tracing::warn!(session = %self.session, generation = self.generation, appserver_pid = self.pid, signaled,
                "codex app-server owner dropped without verified cleanup");
        }
    }
}

/// The app-server a driver talks to: started by this engine, or running
/// under an agent shim (started by this engine or an earlier one).
pub(super) enum AppServer {
    Owned(OwnedAppServer),
    Shim(ShimServer),
}

/// An app-server under an agent shim. It serves a websocket, so its pipes
/// carry nothing the driver needs: stdin is held open and the output drained.
pub(super) struct ShimServer {
    process: crate::agent_shim::shim::ShimProcess,
    _stdin: Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    cleanup: Option<CleanupOutcome>,
    exit_status: Option<std::process::ExitStatus>,
}

impl ShimServer {
    pub(super) fn new(mut process: crate::agent_shim::shim::ShimProcess) -> anyhow::Result<Self> {
        let io = process
            .take_io()
            .ok_or_else(|| anyhow::anyhow!("the shim connection has no streams"))?;
        let mut stdout = io.stdout;
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
        });
        if let Some(mut stderr) = io.stderr {
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
            });
        }
        Ok(Self {
            process,
            _stdin: io.stdin,
            cleanup: None,
            exit_status: None,
        })
    }
}

impl From<OwnedAppServer> for AppServer {
    fn from(server: OwnedAppServer) -> Self {
        AppServer::Owned(server)
    }
}

impl AppServer {
    pub(super) fn is_shim(&self) -> bool {
        !matches!(self, AppServer::Owned(_))
    }

    /// Names this process, for as long as it lives.
    pub(super) fn life(&self) -> String {
        match self {
            AppServer::Owned(_) => uuid::Uuid::new_v4().to_string(),
            AppServer::Shim(server) => server.process.life(),
        }
    }

    /// See [`crate::agent_shim::AgentProcess::stint`].
    pub(super) fn stint(&self) -> String {
        match self {
            AppServer::Owned(_) => self.life(),
            AppServer::Shim(server) => server.process.stint(),
        }
    }

    /// See [`crate::agent_shim::AgentProcess::stint_before`].
    pub(super) fn stint_before(&self) -> Option<String> {
        match self {
            AppServer::Owned(_) => None,
            AppServer::Shim(server) => server.process.stint_before(),
        }
    }

    pub(super) fn pid(&self) -> u32 {
        match self {
            AppServer::Owned(server) => server.pid,
            AppServer::Shim(server) => server.process.id(),
        }
    }

    pub(super) fn exit_status(&self) -> Option<std::process::ExitStatus> {
        match self {
            AppServer::Owned(server) => server.exit_status,
            AppServer::Shim(server) => server.exit_status,
        }
    }

    pub(super) async fn exited(&mut self) -> std::io::Result<()> {
        match self {
            AppServer::Owned(server) => server.exited().await,
            AppServer::Shim(server) => {
                server.process.exited().await;
                Ok(())
            }
        }
    }

    pub(super) async fn cleanup(&mut self) -> CleanupOutcome {
        match self {
            AppServer::Owned(server) => server.cleanup().await,
            AppServer::Shim(server) => {
                if let Some(outcome) = server.cleanup {
                    return outcome;
                }
                // The shim stops the server's whole group itself.
                let teardown = server
                    .process
                    .shutdown(std::time::Duration::from_secs(2))
                    .await;
                if let Some(exit) = server.process.exit_status() {
                    server.exit_status = exit_status(exit);
                }
                let outcome = match teardown {
                    crate::provider_group::Teardown::Failed => CleanupOutcome::ReapTimedOut,
                    _ => CleanupOutcome::GroupGone,
                };
                server.cleanup = Some(outcome);
                outcome
            }
        }
    }
}

pub(in crate::providers) struct DriverEvidence {
    pub(super) session: String,
    pub(super) generation: u64,
    pub(super) pid: Option<u32>,
    pub(super) reason: DriverExit,
    pub(super) cleanup: CleanupOutcome,
    pub(super) exit_status: Option<std::process::ExitStatus>,
    #[cfg(test)]
    pub(super) records: Vec<&'static str>,
    #[cfg(test)]
    pub(super) registration_hook: Option<Box<dyn FnOnce() + Send>>,
}

impl DriverEvidence {
    pub(in crate::providers) fn new(session: &str, generation: u64) -> Self {
        Self {
            session: session.to_owned(),
            generation,
            pid: None,
            reason: DriverExit::ReservePortFailed,
            cleanup: CleanupOutcome::NotSpawned,
            exit_status: None,
            #[cfg(test)]
            records: Vec::new(),
            #[cfg(test)]
            registration_hook: None,
        }
    }

    #[cfg(test)]
    pub(super) fn before_registration(&mut self) {
        if let Some(hook) = self.registration_hook.take() {
            hook();
        }
    }

    // One record per attempt/terminal boundary, independent of turn count.
    pub(super) fn record(&mut self, event: &'static str) {
        #[cfg(test)]
        self.records.push(event);
        if !matches!(
            self.cleanup,
            CleanupOutcome::NotSpawned | CleanupOutcome::Pending | CleanupOutcome::GroupGone
        ) {
            tracing::warn!(session = %self.session, generation = self.generation,
                appserver_pid = ?self.pid, cleanup = ?self.cleanup, event,
                "codex process-tree cleanup not verified");
        }
        let terminal_reason = (event != "appserver_started").then_some(self.reason);
        tracing::info!(session = %self.session, generation = self.generation,
            appserver_pid = ?self.pid, reason = ?terminal_reason, exit_status = ?self.exit_status,
            cleanup = ?self.cleanup, process_group = ?self.pid.filter(|_| cfg!(unix)), event, "codex lifecycle");
    }
}

/// Also notes in `way` which messages of the user's go out, as close to that as
/// can be: an engine that is killed in between leaves them in doubt.
pub(super) async fn write_rpc<S>(
    mut sink: S,
    mut rx: mpsc::UnboundedReceiver<Value>,
    way: OnTheWay,
) -> DriverExit
where
    S: futures_util::Sink<Message> + Unpin,
{
    while let Some(value) = rx.recv().await {
        let request = Message::Text(value.to_string());
        if let Some(id) = value["params"]["clientUserMessageId"].as_str() {
            way.hand_over(id);
        }
        if sink.send(request).await.is_err() {
            return DriverExit::WebsocketWriteFailed;
        }
    }
    DriverExit::OutboundClosed
}

/// A shim's exit report as the platform's [`std::process::ExitStatus`].
#[cfg(unix)]
fn exit_status(exit: crate::agent_shim::ShimExit) -> Option<std::process::ExitStatus> {
    use std::os::unix::process::ExitStatusExt;
    match (exit.code, exit.signal) {
        (Some(code), _) => Some(std::process::ExitStatus::from_raw(code << 8)),
        (None, Some(signal)) => Some(std::process::ExitStatus::from_raw(signal)),
        _ => None,
    }
}

#[cfg(windows)]
fn exit_status(exit: crate::agent_shim::ShimExit) -> Option<std::process::ExitStatus> {
    use std::os::windows::process::ExitStatusExt;
    exit.code
        .map(|code| std::process::ExitStatus::from_raw(code as u32))
}
