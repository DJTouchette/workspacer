//! The Session read model: the sidebar and control fields projected from a
//! hub session row. The selected session's timeline lives in
//! [`crate::conversation::transcript`].
use std::sync::Arc;

use crate::kernel::{
    JobId, PendingRequestId, ProjectPath, Provider, SessionId, SessionMode, SessionStatus,
    Transport,
};
use crate::launch::model_catalog::{
    context_window_label, model_display_name, model_family, model_is_pinned,
};
use crate::sessions::display_state::{DisplayState, ModeReading, Overlays};
use crate::sessions::slash_commands::SlashCommand;
use crate::usage::{
    context_usage::ContextUsage, prompt_cache::PromptCache, usage_window::UsageWindows,
};

/// Deliberately project only sidebar/control fields: rich snapshots may carry
/// megabytes of conversation, which belongs to the selected transcript alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub id: SessionId,
    pub label: String,
    /// The project path the session runs in (`cwd`).
    pub cwd: ProjectPath,
    /// What the engine says the session is doing (`mode`, or the hub's
    /// `ambientState` overlay where a row has no mode); `None` until a row
    /// reports it. Hub overlay values the engine's [`SessionMode`] does not
    /// name (`idle`, `working`, `background`, `starting`, `ended`...) arrive
    /// as [`SessionMode::Other`]; [`Session::display_state`] reads them as
    /// the mode they overlay.
    pub mode: Option<SessionMode>,
    /// The hub's lifecycle stamp (`status`) from the latest row that carried
    /// one; `None` from an engine row (claudemon never sends it). Kept beside
    /// the mode, never folded into it: [`Self::stopped`] reads either, and
    /// [`Self::display_state`] composes them.
    pub session_status: Option<SessionStatus>,
    /// The hub lists this row as launching or resuming (`starting: true`):
    /// no runtime event yet. See [`Session::starting`].
    pub starting_flag: bool,
    /// How the engine drives the CLI; an unreported transport reads as PTY.
    pub transport: Transport,
    /// The provider family; an unreported provider reads as Claude (the
    /// only harness older daemons ran).
    pub provider: Provider,
    /// For an ACP session ([`Provider::Acp`]): the configured agent's id and
    /// name the launch recorded (`settings.acpAgent`, `acpAgentName`); empty
    /// for other providers and for hubs that did not record them.
    pub acp_agent: String,
    pub acp_agent_name: String,
    /// The session this one was launched under; empty for a top-level
    /// session. An empty id rather than `Option`, so lineage checks stay
    /// `is_empty()` / `==` against another session's id.
    pub parent_session_id: SessionId,
    /// The session this one carries on in another provider (`continuesFrom`,
    /// a provider switch): the two read as one conversation, this one last.
    /// Empty when it continues none.
    pub continues_from: SessionId,
    /// The project the session is about, where it runs in a worktree made
    /// from it (`projectCwd`); empty otherwise.
    pub project_cwd: String,
    /// The hub launch profile (account) it runs on; empty when the hub
    /// recorded none.
    pub profile_id: String,
    /// The hub job that launched this session (`jobId`).
    pub job_id: Option<JobId>,
    /// Shared, not copied: the session list is rebuilt whenever any session
    /// changes, and these inventories are a session's largest fields.
    pub skills: Arc<Vec<crate::sessions::inventory::Skill>>,
    /// Provider-native subagents, unfinished ones first (at most
    /// [`crate::sessions::child_agents::MAX_PROVIDER_CHILDREN`]).
    pub subagents: Arc<Vec<crate::sessions::child_agents::Subagent>>,
    /// The workflow runs it started.
    pub workflows: Arc<Vec<crate::sessions::inventory::WorkflowRun>>,
    pub model: String,
    /// Resolved model the runtime reports (`claude-opus-5-5`); never cleared
    /// by snapshots that omit it, unlike the selection alias in `model`.
    pub runtime_model: String,
    /// The report `runtime_model` held when the selection last changed. A
    /// snapshot that repeats it still describes the old selection (the status
    /// line has not caught up), so it is neither shown nor learned from.
    pub stale_runtime_model: String,
    pub context_window: Option<u64>,
    /// Reasoning effort the hub recorded for this session (launch or live
    /// switch); empty when it never named one (the provider default).
    pub effort: String,
    pub context: ContextUsage,
    pub telemetry: crate::sessions::child_agents::Telemetry,
    /// The pending Approval, decoded from the hub's document.
    pub approval: Option<crate::sessions::approval::Approval>,
    pub questions: Option<crate::sessions::question_card::QuestionSet>,
    /// The hub marks a Fleet Manager with `isWakeTarget`. Its role (journal,
    /// tasks, workers) moves only through manager replacement, never through
    /// an ordinary handoff.
    pub wake_target: bool,
    /// The hub marks the Lookout's own Session (`lookout: true`). The Triage
    /// view shows it as its Lookout row instead of a session row.
    pub lookout: bool,
    /// Live permission mode when reported, else the launch setting, in the
    /// provider's own vocabulary (`default`, `bypassPermissions`, `ask`, `yolo`…).
    pub permission_mode: String,
    /// Background tasks the daemon counts as live (any transport).
    pub background_tasks: u32,
    /// What those tasks are, newest work first; Claude stream sessions only
    /// (PTY sessions report the count alone). See [`crate::sessions::background_tasks`].
    pub tasks: Vec<crate::sessions::background_tasks::Task>,
    /// When the session's prompt cache expires, as the daemon derives it
    /// (`session::prompt_cache` in claudemon). `None` until it has seen a
    /// request, or for a provider whose caching it cannot describe.
    pub prompt_cache: Option<PromptCache>,
    /// The account's usage windows as the session's status line reports them.
    pub limits: UsageWindows,
    /// Messages the hub holds for this session until its turn ends; see
    /// [`crate::sessions::message_queue`].
    pub queue: crate::sessions::message_queue::Queue,
    /// The task list the row reports (absent from older daemons); the
    /// transcript's `Plan` rows carry the same plan as it streams.
    pub plan: Option<crate::conversation::plan::Plan>,
    /// The id of the card on screen (`pendingRequestId`, or the approval's
    /// `requestId`): echoed on a decision or answer so it can never land on
    /// a newer card. `None` for hook approvals and older daemons.
    pub pending_request_id: Option<PendingRequestId>,
    /// The MCP server asking, when the pending question card is an MCP
    /// elicitation as the hub marks it (`pendingQuestionSource:
    /// "elicitation"` + `elicitationServer`). Never inferred from the card's
    /// shape: an agent can word its own question like anything.
    pub elicitation_server: Option<String>,
    /// The mode the CLI itself reports (`observedPermissionMode`), e.g. after
    /// an "Allow all edits this session" grant. Empty when not reported.
    pub observed_permission_mode: String,
    /// The provider is summarising the conversation out of its context.
    pub compacting: bool,
    pub compaction_count: u64,
    /// Epoch milliseconds of the last compaction (claudemon sends seconds).
    pub last_compact_at: Option<i64>,
    /// Epoch milliseconds a Codex Persistent-mode turn is resting until
    /// (its `sleep` tool: waiting between checks, spending no tokens). Still
    /// mid-turn; a past value means it is due to wake.
    pub resting_until: Option<i64>,
    /// When the turn before the current one ended (epoch ms). It changes
    /// while the session works when a queued message began a new turn.
    pub previous_turn_ended_at: Option<i64>,
    /// Codex: the thread's goal, its own name, Windows sandbox readiness and
    /// collaboration mode (`plan` / `default`; absent while plan mode is
    /// unavailable). See [`crate::sessions::codex_extras`].
    pub goal: Option<crate::sessions::codex_extras::Goal>,
    pub thread_name: String,
    pub windows_sandbox: Option<crate::sessions::codex_extras::Sandbox>,
    pub collaboration_mode: Option<String>,
    /// Receipts, MCP servers, hooks and fast mode as the provider reports
    /// them; see [`crate::sessions::provider_status`].
    pub status: crate::sessions::provider_status::Status,
    /// What the composer offers on `/` (the hub's `slashCommands`): Claude's
    /// commands and skills, Codex's skills. Kept when a row omits it.
    pub slash_commands: Vec<SlashCommand>,
    /// The pull request this session is linked to (the hub's `pullRequest`).
    pub pull_request: Option<crate::workspace::pull_requests::Link>,
    /// The tickets, pull requests and links attached to it (the hub's
    /// `references`); see [`crate::sessions::session_references`].
    pub references: Vec<crate::sessions::session_references::SessionReference>,
}

/// What a session has spent so far, as its row reports it: tokens, tool
/// calls, cost (in micro-dollars) and its last model request. Each grows
/// only with a turn; a session's mode, label or activity stamp can move
/// without one (its own start moves them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnMark([Option<u64>; 5]);

impl TurnMark {
    /// Whether `now` shows a turn run since `self` was taken. A figure
    /// unreported then counts only for a session that started fresh: a
    /// resumed one reports what it had spent before (`fresh` false), and
    /// that figure is learned into `self` instead.
    pub fn turned(&mut self, now: TurnMark, fresh: bool) -> bool {
        let mut turned = false;
        for (then, now) in self.0.iter_mut().zip(now.0) {
            match (*then, now) {
                (Some(then), Some(now)) => turned |= now > then,
                (None, Some(now)) if fresh => turned |= now > 0,
                (None, Some(_)) => *then = now,
                _ => {}
            }
        }
        turned
    }
}

impl Session {
    /// See [`TurnMark`].
    pub fn turn_mark(&self) -> TurnMark {
        let t = &self.telemetry;
        TurnMark([
            t.tokens,
            t.output_tokens,
            t.tool_calls,
            t.cost_usd.map(|usd| (usd * 1e6) as u64),
            self.prompt_cache
                .as_ref()
                .and_then(|cache| u64::try_from(cache.last_request_at).ok()),
        ])
    }

    /// The provider's wire id (`claude`, `codex`, ...).
    pub fn provider_id(&self) -> &str {
        self.provider.as_str()
    }

    /// What a row calls the agent: a configured ACP agent by the name its
    /// launch recorded, else the provider's label ("" when unknown).
    pub fn provider_name(&self) -> &str {
        match self.provider {
            Provider::Acp if !self.acp_agent_name.is_empty() => &self.acp_agent_name,
            _ => self.provider.label(),
        }
    }

    /// The mode as wire text, `""` while unreported: what a Workspacer child
    /// session reports in the subagent vocabulary. Views read
    /// [`Self::display_state`] or the predicates below instead.
    pub fn mode_str(&self) -> &str {
        self.mode.as_ref().map_or("", SessionMode::as_str)
    }

    /// Whether the hub hands this session's attached images to the provider
    /// as real image input (Claude stream, Codex) rather than as a path the
    /// agent must read.
    pub fn takes_images(&self) -> bool {
        match self.provider {
            Provider::Claude => self.transport.is_stream(),
            Provider::Codex | Provider::Antigravity => true,
            _ => false,
        }
    }

    /// The access mode to show: what the CLI reports it is in, else the
    /// live or requested mode.
    pub fn access_mode(&self) -> &str {
        if self.observed_permission_mode.is_empty() {
            &self.permission_mode
        } else {
            &self.observed_permission_mode
        }
    }

    /// Codex plan (collaboration) mode is offered: the row says which
    /// collaboration mode is current.
    pub fn plan_mode_available(&self) -> bool {
        self.provider == Provider::Codex && self.collaboration_mode.is_some()
    }

    pub fn in_plan_mode(&self) -> bool {
        self.plan_mode_available() && self.collaboration_mode.as_deref() == Some("plan")
    }

    /// The card a decision or answer is for, as this view shows it.
    pub fn card(&self) -> Option<PendingRequestId> {
        self.pending_request_id.clone()
    }

    /// The model the runtime reports running, when it has said.
    fn observed_model(&self) -> &str {
        if self.runtime_model.is_empty() {
            self.telemetry.observed_model.trim()
        } else {
            self.runtime_model.trim()
        }
    }

    /// Human model name for display (see [`model_display_name`]): a pinned
    /// selection as chosen; otherwise the running model when it is the same
    /// line as the selection (so `opus` reads "Opus 5.5"), else the fresher
    /// selection. A 1M window, chosen or reported, reads "Opus 5.5 · 1M".
    pub fn display_model(&self) -> String {
        let selected = self.model.trim();
        let observed = self.observed_model();
        let id = if model_is_pinned(selected) {
            selected
        } else if !observed.is_empty()
            && (selected.is_empty() || model_family(observed) == model_family(selected))
        {
            observed
        } else {
            selected
        };
        let name = model_display_name(id);
        let windowed = |id: &str| model_display_name(id).contains(" · ");
        let wide = self
            .context_window
            .filter(|w| *w >= 1_000_000)
            .map(context_window_label)
            .or_else(|| {
                // A window the id itself does not carry, but the selection or
                // the report does.
                [selected, observed]
                    .into_iter()
                    .filter(|other| model_family(other) == model_family(id))
                    .find(|other| windowed(other))
                    .and_then(|other| {
                        model_display_name(other)
                            .rsplit_once(" · ")
                            .map(|(_, w)| w.to_owned())
                    })
            });
        match wide {
            Some(window) if !name.is_empty() && !name.contains(" · ") => {
                format!("{name} · {window}")
            }
            _ => name,
        }
    }

    pub fn title(&self) -> &str {
        if !self.label.is_empty() {
            &self.label
        } else if !self.cwd.is_empty() {
            self.cwd
                .as_str()
                .rsplit(['/', '\\'])
                .find(|s| !s.is_empty())
                .unwrap_or(self.cwd.as_str())
        } else {
            self.id.as_str()
        }
    }

    /// What a client shows for this session: its mode, status, `starting`
    /// mark and pending cards, with the shared sets' `overlays` (see
    /// [`DisplayState`] for the order they win in).
    pub fn display_state(&self, overlays: Overlays) -> DisplayState<'_> {
        if self.stopped() {
            return if overlays.paused {
                DisplayState::Paused
            } else if overlays.archived {
                DisplayState::Archived
            } else {
                DisplayState::Ended
            };
        }
        if self.approval.is_some() {
            return DisplayState::Approval;
        }
        if self.questions.is_some() {
            return DisplayState::Question;
        }
        if self.starting() {
            return DisplayState::Starting;
        }
        match self.reading() {
            ModeReading::Unreported => DisplayState::Unreported,
            ModeReading::Starting => DisplayState::Starting,
            ModeReading::Input => DisplayState::Input,
            ModeReading::Background => DisplayState::Background,
            ModeReading::Responding => DisplayState::Responding,
            ModeReading::Approval => DisplayState::Approval,
            ModeReading::Question => DisplayState::Question,
            ModeReading::Stopped => DisplayState::Ended,
            ModeReading::Other(mode) => DisplayState::Other(mode),
        }
    }

    fn reading(&self) -> ModeReading<'_> {
        ModeReading::of(self.mode.as_ref())
    }

    /// Codex Persistent mode is in force (the `persistent` effort).
    pub fn persistent(&self) -> bool {
        self.effort == crate::launch::PERSISTENT_EFFORT
    }

    /// "Resting · next check in 2m 00s" while a working turn waits between
    /// checks; `None` otherwise, or once the wake time has passed.
    pub fn resting_label(&self, now_ms: i64) -> Option<String> {
        let until = self.resting_until.filter(|until| *until > now_ms)?;
        self.working().then(|| {
            format!(
                "Resting · next check in {}",
                crate::conversation::timing::duration_label(until - now_ms)
            )
        })
    }

    /// A linked machine's Lookout: its hub refuses every control sent over
    /// the link, so this app only reads it.
    pub fn read_only_here(&self) -> bool {
        crate::topology::federation::read_only_lookout(self.id.as_str(), self.lookout)
    }

    /// Why this session is read-only here ([`Self::read_only_here`]).
    pub fn read_only_notice(&self) -> Option<String> {
        let host = crate::topology::federation::host_of(self.id.as_str())?;
        self.read_only_here()
            .then(|| crate::topology::federation::lookout_read_only(&self.label, host))
    }

    /// Mid-turn with nothing pending: the mode says it is producing a turn
    /// and no card waits on a person.
    pub fn working(&self) -> bool {
        self.mid_turn() && self.approval.is_none() && self.questions.is_none()
    }

    /// Over: the engine's mode is `stopped` (or the hub's `ended` overlay),
    /// or the hub stamped the row `ended`.
    pub fn stopped(&self) -> bool {
        self.reading() == ModeReading::Stopped
            || self
                .session_status
                .as_ref()
                .is_some_and(SessionStatus::is_ended)
    }

    /// Launching or resuming, before its first runtime event: the hub's
    /// `starting` mark, or a row still in `unknown` (the hub lists those only
    /// while they start; shells are filtered out before this). Never stopped.
    pub fn starting(&self) -> bool {
        !self.stopped() && (self.starting_flag || self.reading() == ModeReading::Starting)
    }

    /// A row reports it running, in a mode the engine gives only a live
    /// session. Starting is not one: this client shows that itself once a
    /// resume is taken ([`crate::wire::dto::session::SessionPatch::resume_taken`]).
    pub fn reported_up(&self) -> bool {
        !self.stopped()
            && !matches!(
                self.reading(),
                ModeReading::Unreported | ModeReading::Starting
            )
    }

    /// Mid-turn, or waiting on the user's decision: a message sent now is
    /// read inside the running turn (steered) rather than starting one, and
    /// the hub's queue holds anything that should wait for the turn to end.
    pub fn busy(&self) -> bool {
        !self.stopped()
            && (self.approval.is_some()
                || self.questions.is_some()
                || !matches!(
                    self.reading(),
                    ModeReading::Unreported | ModeReading::Input | ModeReading::Background
                ))
    }

    /// The mode says a turn is under way (a pending card may be holding it).
    pub fn mid_turn(&self) -> bool {
        !self.stopped() && self.reading() == ModeReading::Responding
    }

    /// Waiting on a person's decision or answer: a pending card, or the mode
    /// says so. Never stopped.
    pub fn blocked(&self) -> bool {
        !self.stopped()
            && (self.approval.is_some()
                || self.questions.is_some()
                || matches!(
                    self.reading(),
                    ModeReading::Approval | ModeReading::Question
                ))
    }

    /// Back at its prompt, ready for the next message (`input`, `idle`).
    pub fn at_prompt(&self) -> bool {
        !self.stopped() && self.reading() == ModeReading::Input
    }

    /// The turn is over and the session is not stopped: at its prompt, or
    /// at its prompt with background work running (`background`).
    pub fn at_rest(&self) -> bool {
        !self.stopped() && matches!(self.reading(), ModeReading::Input | ModeReading::Background)
    }
}

/// A turn that ended, as an alert names it.
pub const WORK_COMPLETED: &str = "Work completed";

/// Notification transitions, never historical state inferred on initial connection.
pub fn attention_transition(old: &Session, new: &Session) -> Option<&'static str> {
    if new.approval.is_some() && new.approval != old.approval {
        Some("Approval needed")
    } else if new.questions.is_some() && new.questions != old.questions {
        Some("Your answer is needed")
    } else if old.mid_turn() && new.at_prompt() {
        Some(WORK_COMPLETED)
    } else {
        crate::workspace::pull_requests::attention_transition(
            old.pull_request.as_ref()?,
            new.pull_request.as_ref()?,
        )
    }
}

/// What a session is waiting to be told, in one line: the tool and what it
/// would do, the question, or that a plan is ready.
pub fn wanted(session: &Session) -> Option<String> {
    /// Notification centers cut long text; so does this, at a sane length.
    const LONGEST: usize = 180;
    let text = if let Some(approval) = &session.approval {
        if approval.plan.is_some() {
            "A plan is ready to review".to_owned()
        } else if approval.summary.is_empty() {
            approval.label.clone()
        } else {
            format!("{}: {}", approval.label, approval.summary)
        }
    } else {
        let questions = &session.questions.as_ref()?.questions;
        let first = questions.first()?;
        let asked = first.question.as_ref().or(first.header.as_ref())?;
        match questions.len() - 1 {
            0 => asked.clone(),
            more => format!("{asked} (+{more} more)"),
        }
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(match text.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_alert_says_what_is_wanted_in_one_short_line() {
        let asking = |document: serde_json::Value| Session {
            approval: Some(crate::wire::dto::session::approval(&document)),
            ..Default::default()
        };
        assert_eq!(wanted(&Session::default()), None);
        let bash = asking(json!({"toolName":"Bash","toolInput":{"command":"npm  test"}}));
        assert_eq!(wanted(&bash).unwrap(), "Bash: npm test");
        let plan = asking(json!({"toolName":"ExitPlanMode","toolInput":{"plan":"# Do it"}}));
        assert_eq!(wanted(&plan).unwrap(), "A plan is ready to review");
        let long = asking(json!({"toolName":"Bash","toolInput":{"command":"é".repeat(400)}}));
        assert_eq!(wanted(&long).unwrap().chars().count(), 181);
    }

    #[test]
    fn attention_only_notifies_new_decisions_and_completed_work() {
        let old = Session {
            mode: Some("working".into()),
            ..Default::default()
        };
        let new = Session {
            mode: Some("idle".into()),
            ..Default::default()
        };
        assert_eq!(attention_transition(&old, &new), Some("Work completed"));
        assert_eq!(attention_transition(&new, &new), None);
        let approval = Session {
            approval: Some(crate::wire::dto::session::approval(&json!({"tool":"Read"}))),
            ..new
        };
        assert_eq!(
            attention_transition(&old, &approval),
            Some("Approval needed")
        );
        assert_eq!(attention_transition(&approval, &approval), None);
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn image_sends_carry_upload_paths_and_only_stream_and_codex_take_them() {
        use crate::controller::Action;
        let send = |now| Action::SendImages {
            text: "look".into(),
            images: vec!["/u/m-1-abcdef01.png".into()],
            now,
        };
        let (method, params) = send(false).wire("a");
        assert_eq!(method, "sessions.sendMessage");
        assert_eq!(
            params,
            serde_json::json!({"sessionId":"a","text":"look","resumePaused":true,"images":[{"path":"/u/m-1-abcdef01.png"}]})
        );
        assert_eq!(send(true).wire("a").1["delivery"], "now");
        // Every message the user sends may resume a session the app paused.
        for typed in [Action::Send("go".into()), Action::SendNow("go".into())] {
            assert_eq!(typed.wire("a").1["resumePaused"], true);
        }
        assert_eq!(send(true).draft_text(), Some("look"));
        let session = |provider: &str, transport: &str| Session {
            provider: provider.into(),
            transport: transport.into(),
            ..Default::default()
        };
        assert!(session("claude", "stream").takes_images());
        // A row without a provider reads as Claude.
        let mut unreported = Session::default();
        unreported.merge(&json!({"sessionId":"u","provider":"","transport":"stream"}));
        assert!(unreported.takes_images());
        assert!(session("codex", "").takes_images());
        assert!(!session("claude", "pty").takes_images());
        assert!(!session("opencode", "stream").takes_images());
    }

    /// The task list rides the daemon row: a PTY row has only the count, a
    /// row that drops the list (all tasks aged out) has none, and an update
    /// without either field leaves both alone.
    #[test]
    fn background_tasks_follow_the_daemon_row() {
        let mut session = Session::default();
        session.merge(
            &json!({"session_id":"s","background_tasks":2,"background_task_list":[
                {"id":"a","taskType":"local_bash","status":"running","startedAt":1},
                {"id":"b","taskType":"local_agent","status":"completed","startedAt":1,"endedAt":2}
            ]}),
        );
        assert_eq!(session.background_tasks, 2);
        assert_eq!(session.tasks.len(), 2);
        session.merge(&json!({"label":"renamed"}));
        assert_eq!(session.tasks.len(), 2, "an unrelated update keeps the list");
        session.merge(&json!({"session_id":"s","background_tasks":0}));
        assert_eq!(session.background_tasks, 0);
        assert!(
            session.tasks.is_empty(),
            "a row without the list has no tasks"
        );
        // A PTY row: the hub's camelCase count only.
        let mut pty = Session::default();
        pty.merge(&json!({"sessionId":"p","backgroundTasks":3}));
        assert_eq!(pty.background_tasks, 3);
        assert!(pty.tasks.is_empty());
    }

    #[test]
    fn sparse_aliases_do_not_clear_missing_fields_but_null_clears_approval() {
        let mut s = Session::default();
        s.merge(&json!({"session_id":"s", "sessionId":"s", "label":"Build", "mode":"approval", "pendingApproval":{"toolName":"Bash"}}));
        s.merge(&json!({"sessionId":"s", "cwd":"/tmp/repo"}));
        assert!(s.approval.is_some());
        assert_eq!(s.title(), "Build");
        s.merge(&json!({"sessionId":"s", "pendingApproval":null, "mode":"input"}));
        assert!(s.approval.is_none());
    }

    #[test]
    fn display_model_is_stable_however_the_runtime_reports_it() {
        // PTY sessions report Claude Code's display name, stream sessions
        // the resolved id; both read the same.
        for observed in ["claude-opus-5-5", "Opus 5.5", "Opus 5.5 (1M context)"] {
            let mut session = Session::default();
            session.merge(
                &json!({"requestedSelection":{"model":"opus","contextWindow":1_000_000},
                "statusLine":{"modelDisplay":observed}}),
            );
            assert_eq!(session.display_model(), "Opus 5.5 · 1M", "{observed}");
        }
        let mut session = Session::default();
        session.merge(&json!({"model":"opus[1m]"}));
        session.merge(&json!({"statusLine":{"modelDisplay":"claude-opus-5-5"}}));
        assert_eq!(session.display_model(), "Opus 5.5 · 1M");
        // Codex: the provider default reports its model; a pick is shown as is.
        let mut codex = Session {
            provider: "codex".into(),
            ..Default::default()
        };
        codex.merge(&json!({"statusLine":{"modelDisplay":"gpt-5.5-codex"}}));
        assert_eq!(codex.display_model(), "GPT-5.5 Codex");
        codex.merge(&json!({"requestedSelection":{"model":"gpt-5.4"}}));
        assert_eq!(codex.display_model(), "GPT-5.4");
    }

    #[test]
    fn display_model_prefers_running_model_only_when_it_matches_the_selection() {
        let mut session = Session::default();
        session.merge(&json!({"requestedSelection":{"model":"opus"}, "statusLine":{"modelDisplay":"claude-opus-5-5"}}));
        assert_eq!(session.display_model(), "Opus 5.5");
        // Later snapshots with a bare alias or a null usage model keep it.
        session.merge(&json!({"model":"opus[1m]", "usage":{"model":null}}));
        assert_eq!(session.display_model(), "Opus 5.5 · 1M");
        // A fresh switch shows the new selection until the runtime reports it.
        session.merge(&json!({"requestedSelection":{"model":"sonnet"}}));
        assert_eq!(session.display_model(), "Sonnet");
        session.merge(&json!({"requestedSelection":{"model":"claude-sonnet-4-6"}}));
        assert_eq!(session.display_model(), "Sonnet 4.6");
    }

    #[test]
    fn session_model_uses_reported_usage_when_selection_is_absent() {
        let mut session = Session::default();
        session.merge(&json!({"usage":{"model":"reported-model"}}));
        assert_eq!(session.model, "reported-model");
        session.merge(&json!({"label":"Updated label"}));
        assert_eq!(session.model, "reported-model");
        session.merge(&json!({"requestedSelection":{"model":"selected-model"}, "usage":{"model":"old-model"}}));
        assert_eq!(session.model, "selected-model");
    }

    #[test]
    fn sessions_carry_card_ids_observed_modes_compaction_and_codex_extras() {
        let mut s = Session::default();
        s.merge(&json!({
            "sessionId":"a","provider":"claude","compacting":true,"compaction_count":2,
            "last_compact_at":1_700_000_000_i64,"livePermissionMode":"default",
            "observedPermissionMode":"acceptEdits","pendingRequestId":"req-7",
            "pendingApproval":{"toolName":"Bash","requestId":"req-7",
                "alwaysOptions":[{"id":"req-7:0","label":"Always allow Bash(ls:*) this session","scope":"session","kind":"addRules"}]}
        }));
        assert_eq!(s.card().unwrap(), "req-7");
        assert_eq!(s.access_mode(), "acceptEdits");
        assert!(s.compacting);
        assert_eq!(s.compaction_count, 2);
        assert_eq!(
            s.last_compact_at,
            Some(1_700_000_000_000),
            "seconds become ms"
        );
        // A state-only row keeps the card and the observed mode.
        s.merge(&json!({"sessionId":"a","mode":"approval"}));
        assert_eq!(s.card().unwrap(), "req-7");
        assert_eq!(s.access_mode(), "acceptEdits");
        // The card resolves: a full row without one clears both.
        s.merge(&json!({"sessionId":"a","compacting":false,"pendingApproval":null}));
        assert_eq!(s.card(), None);
        assert_eq!(s.access_mode(), "default");
        assert!(!s.compacting);
        let mut codex = Session::default();
        codex.merge(
            &json!({"sessionId":"c","provider":"codex","compacting":false,
            "goal":{"objective":"Ship it","status":"active"},"threadName":"Parser work",
            "windowsSandbox":{"ready":false,"status":"notConfigured"},"collaborationMode":"plan"}),
        );
        assert_eq!(codex.goal.as_ref().unwrap().objective, "Ship it");
        assert_eq!(codex.thread_name, "Parser work");
        assert!(codex.in_plan_mode());
        assert!(!codex.windows_sandbox.as_ref().unwrap().ready);
        codex.merge(&json!({"sessionId":"c","compacting":false}));
        assert!(codex.goal.is_none() && codex.windows_sandbox.is_none());
        assert!(!codex.plan_mode_available());
    }
}
