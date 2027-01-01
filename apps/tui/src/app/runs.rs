//! The runs overlay and the docked side pane — the two things that take
//! over the content column.

use super::*;
use crate::runs::{RunState, WorkflowRun};
use crate::types::Child;

/// The session of the open overlay, its workflow runs, and its subagents.
type RunsView<'a> = (&'a str, Vec<WorkflowRun>, Vec<(RunState, Child)>);

impl App {
    /// Open the runs overlay on the agent in focus, and kick off the first read.
    pub(in crate::app) fn open_runs(&mut self) {
        let Some(sid) = self.target_session() else {
            self.set_toast("no agent selected");
            return;
        };
        // Run artifacts are files beside the transcript on the agent's OWN
        // machine; a remote session's are unreadable from here.
        if self.is_remote_session(&sid) {
            self.set_toast("remote session — runs live on its own machine");
            return;
        }
        self.runs_open = Some(sid);
        self.refresh_runs();
    }

    pub(in crate::app) fn close_runs(&mut self) {
        self.runs_open = None;
    }

    /// Re-read the open session's artifacts. Called on the refresh tick, so the
    /// overlay tracks a live workflow without the renderer ever touching disk.
    pub fn refresh_runs(&self) {
        let Some(sid) = self.runs_open.clone() else {
            return;
        };
        // A session with no transcript yet (cold start, or a provider that
        // doesn't write one) simply has no artifacts to read.
        let Some(path) = self
            .all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .and_then(|a| a.transcript_path.clone())
        else {
            return;
        };
        let tx = self.tx.clone();
        // Blocking file IO off the UI thread: the run dir of a big workflow holds
        // dozens of transcripts, and a frame must never wait on a stat.
        tokio::task::spawn_blocking(move || {
            let runs = crate::runs::read(&path);
            let _ = tx.send(AppMsg::Runs {
                session_id: sid.into(),
                runs,
            });
        });
    }

    /// The session of the open overlay with its workflow runs, once they were
    /// read, and its subagents, those at work first.
    pub fn open_runs_view(&self) -> Option<RunsView<'_>> {
        let sid = self.runs_open.as_deref()?;
        let agent = self.all_agents.iter().find(|a| a.session_id == sid)?;
        let runs = match &agent.transcript_path {
            Some(_) => self.runs.get(sid)?.clone(),
            None => Vec::new(),
        };
        let state = |child: &Child| match child.status.as_str() {
            "running" => RunState::Running,
            _ => RunState::Done,
        };
        // A run's own agents stand under it.
        let of_a_run =
            |child: &&Child| (runs.iter()).any(|run| run.agents.iter().any(|a| a.id == child.id));
        let subagents = agent.subagents.iter().flatten();
        let subagents = subagents.filter(|child| !of_a_run(child));
        let mut subagents: Vec<_> = subagents.map(|sub| (state(sub), sub.clone())).collect();
        subagents.sort_by_key(|(state, _)| *state);
        Some((sid, runs, subagents))
    }

    /// Dock (or un-dock) a side pane for the agent in focus. Opening one takes
    /// focus, so its keys work immediately — the same feel the modal had, without
    /// hiding the conversation behind it.
    pub(in crate::app) fn toggle_side(&mut self, kind: SideKind) {
        if self.side.as_ref().is_some_and(|p| p.kind == kind) {
            self.side = None;
            return;
        }
        let Some(sid) = self.target_session() else {
            self.set_toast("no agent selected");
            return;
        };
        self.side = Some(SidePane {
            kind,
            session_id: sid,
            focused: true,
            scroll: 0,
        });
    }

    /// Move focus between the agent tiles and the docked pane.
    pub(in crate::app) fn focus_side(&mut self, to_side: bool) -> bool {
        match self.side.as_mut() {
            Some(pane) if pane.focused != to_side => {
                pane.focused = to_side;
                true
            }
            _ => false,
        }
    }

    /// True when keys belong to the docked pane rather than the chat.
    pub fn side_focused(&self) -> bool {
        self.side.as_ref().is_some_and(|p| p.focused)
    }

    /// The docked pane, when it is showing `kind`.
    pub fn side_of(&self, kind: SideKind) -> Option<&SidePane> {
        self.side.as_ref().filter(|p| p.kind == kind)
    }
}
