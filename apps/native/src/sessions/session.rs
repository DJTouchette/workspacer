//! The Session read model: the sidebar and control fields projected from a
//! hub session row. The selected session's timeline lives in
//! [`crate::conversation::transcript`].
use std::sync::Arc;

use crate::kernel::sidebar;
use crate::kernel::turn::{TurnEnd, TurnOutcome};
use crate::kernel::{
    JobId, PendingRequestId, ProjectPath, Provider, SessionId, SessionMode, SessionStatus,
    Transport,
};
use crate::sessions::display_state::{DisplayState, Life, Overlays};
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
    /// It reads what strangers wrote, so the hub's tools ask first
    /// (`settings.toolsAsk`), or are left out where an agent cannot ask.
    pub tools_ask: bool,
    /// The session this one was launched under; empty for a top-level
    /// session. An empty id rather than `Option`, so lineage checks stay
    /// `is_empty()` / `==` against another session's id.
    pub parent_session_id: SessionId,
    /// The session this one carries on in another provider (`continuesFrom`,
    /// a provider switch): the two read as one conversation, this one last.
    /// Empty when it continues none.
    pub continues_from: SessionId,
    /// The session on another machine that goes on with this one's work, and
    /// the one there whose work this one goes on with.
    pub continued_on: Option<crate::topology::session_move::Mark>,
    pub moved_from: Option<crate::topology::session_move::Mark>,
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
    /// The agents of its Claude workflow runs, none of its own subagents.
    pub workflow_agents: Arc<Vec<crate::sessions::child_agents::Subagent>>,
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
    pub cost: crate::usage::session_cost::SessionCost,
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
    /// The reading of the account the session last left: a row sent while it
    /// changes accounts still carries that one, and it says nothing of the
    /// new account.
    pub left_limits: Option<UsageWindows>,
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
    /// When it was last written to, asked, or its turn began or ended (epoch
    /// ms, `surfacedAt`): what the sidebar's one list is ordered by.
    pub surfaced_at: Option<i64>,
    /// How its last turn ended (`lastTurn`). Absent while a turn runs, and
    /// from engines that do not say.
    pub last_turn: Option<TurnEnd>,
    /// Since when its running turn has shown no sign of life, with no command
    /// running (epoch ms, `quietSince`).
    pub quiet_since: Option<i64>,
    /// When the interrupt was sent that it has not answered (epoch ms,
    /// `interruptUnanswered`).
    pub interrupt_unanswered: Option<i64>,
    /// The site its browser holds a page for (`browserAsk`).
    pub site_ask: Option<HeldSite>,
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

/// A page an agent's browser holds until the user allows its site.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeldSite {
    /// The question's id, as `browser.decideSite` takes it.
    pub id: String,
    pub site: String,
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
    /// The provider's own agent `id`: a subagent, or one of a workflow run.
    pub fn provider_agent(&self, id: &str) -> Option<&crate::sessions::child_agents::Subagent> {
        let mut agents = self.subagents.iter().chain(self.workflow_agents.iter());
        agents.find(|agent| agent.is(id))
    }

    /// What it has cost so far, briefly; see [`SessionCost::short`].
    ///
    /// [`SessionCost::short`]: crate::usage::session_cost::SessionCost::short
    pub fn cost_short(&self) -> Option<String> {
        self.cost.short(self.is_claude())
    }

    /// The same in a sentence, for a tooltip.
    pub fn cost_sentence(&self, count: impl Fn(u64) -> String) -> Option<String> {
        self.cost.sentence(self.is_claude(), count)
    }

    /// A row that never named its provider is Claude's.
    fn is_claude(&self) -> bool {
        matches!(self.provider_id(), "" | "claude")
    }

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

    /// Human model name for display, as the shared sidebar names it
    /// ([`crate::kernel::model_name::session_model_name`]).
    pub fn display_model(&self) -> String {
        crate::launch::model_catalog::session_model_name(
            &self.model,
            self.observed_model(),
            self.context_window,
        )
    }

    pub fn title(&self) -> &str {
        sidebar::title(&self.label, self.cwd.as_str(), self.id.as_str())
    }

    /// The facts the shared rules read of what this session is doing.
    pub fn life(&self) -> Life<'_> {
        Life {
            mode: self.mode.as_ref(),
            ended: self
                .session_status
                .as_ref()
                .is_some_and(SessionStatus::is_ended),
            starting: self.starting_flag,
            approval: self.approval.is_some(),
            question: self.questions.is_some(),
            site: self.site_ask.is_some(),
        }
    }

    /// What a client shows for this session: its mode, status, `starting`
    /// mark and pending cards, with the shared sets' `overlays` (see
    /// [`DisplayState`] for the order they win in).
    pub fn display_state(&self, overlays: Overlays) -> DisplayState<'_> {
        self.life().display_state(overlays)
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

    /// The folder it runs in, keyed to its machine: what requests about its
    /// files name ([`crate::topology::federation::place`]). `cwd` is the path
    /// as that machine writes it, for showing. Empty when the session's
    /// machine names a folder that is not its own.
    pub fn folder(&self) -> String {
        use crate::topology::federation::{place, same_machine};
        let folder = place(self.id.as_str(), self.cwd.as_str());
        match same_machine(self.id.as_str(), &folder) {
            true => folder,
            false => String::new(),
        }
    }

    /// The folder it runs in, when that is a folder of this machine: for what
    /// runs here and cannot be asked of a linked one.
    pub fn folder_here(&self) -> Option<String> {
        let here = crate::topology::federation::host_of(self.id.as_str()).is_none();
        (here && !self.cwd.as_str().is_empty()).then(|| self.cwd.to_string())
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
        self.life().working()
    }

    /// Over: the engine's mode is `stopped` (or the hub's `ended` overlay),
    /// or the hub stamped the row `ended`.
    pub fn stopped(&self) -> bool {
        self.life().stopped()
    }

    /// Launching or resuming, before its first runtime event: the hub's
    /// `starting` mark, or a row still in `unknown` (the hub lists those only
    /// while they start; shells are filtered out before this). Never stopped.
    pub fn starting(&self) -> bool {
        self.life().starting()
    }

    /// A row reports it running, in a mode the engine gives only a live
    /// session. Starting is not one: this client shows that itself once a
    /// resume is taken ([`crate::wire::dto::session::SessionPatch::resume_taken`]).
    pub fn reported_up(&self) -> bool {
        self.life().reported_up()
    }

    /// Mid-turn, or waiting on the user's decision: a message sent now is
    /// read inside the running turn (steered) rather than starting one, and
    /// the hub's queue holds anything that should wait for the turn to end.
    pub fn busy(&self) -> bool {
        self.life().busy()
    }

    /// The mode says a turn is under way (a pending card may be holding it).
    pub fn mid_turn(&self) -> bool {
        self.life().mid_turn()
    }

    /// Waiting on a person's decision or answer: a pending card, or the mode
    /// says so. Never stopped.
    pub fn blocked(&self) -> bool {
        self.life().blocked()
    }

    /// Back at its prompt, ready for the next message (`input`, `idle`).
    pub fn at_prompt(&self) -> bool {
        self.life().at_prompt()
    }

    /// The turn is over and the session is not stopped: at its prompt, or
    /// at its prompt with background work running (`background`).
    pub fn at_rest(&self) -> bool {
        self.life().at_rest()
    }
}

/// What the sidebar's shared rules read of a session.
impl sidebar::Row for Session {
    fn id(&self) -> &str {
        self.id.as_str()
    }
    fn parent(&self) -> &str {
        self.parent_session_id.as_str()
    }
    fn continues_from(&self) -> &str {
        self.continues_from.as_str()
    }
    fn life(&self) -> Life<'_> {
        Session::life(self)
    }
    fn work(&self) -> sidebar::Work {
        use crate::sessions::background_tasks::{Kind, running};
        let agent_task = |task: &crate::sessions::background_tasks::Task| {
            task.running()
                && matches!(
                    task.kind,
                    Kind::Agent | Kind::Teammate | Kind::Remote | Kind::Workflow
                )
        };
        sidebar::Work {
            agents: self
                .subagents
                .iter()
                .any(|child| sidebar::provider_running(child.status()))
                || self.tasks.iter().any(agent_task),
            tasks: self.background_tasks > 0,
            listed_tasks: running(&self.tasks) > 0,
            subagents_ended: self
                .subagents
                .iter()
                .all(|child| sidebar::provider_terminal(child.status())),
        }
    }
    fn tool_calls(&self) -> Option<u64> {
        self.telemetry.tool_calls
    }
    fn created(&self) -> Option<i64> {
        self.telemetry.started_at_ms
    }
    fn last_activity(&self) -> Option<i64> {
        self.telemetry.last_activity_ms
    }
    fn completed(&self) -> Option<i64> {
        self.telemetry.completed_at_ms
    }
    fn surfaced(&self) -> Option<i64> {
        self.surfaced_at
    }
    fn last_turn(&self) -> Option<&TurnEnd> {
        self.last_turn.as_ref()
    }
}

/// A turn that ended, as an alert names it.
pub const WORK_COMPLETED: &str = "Work completed";

/// The hub carried a session on when its usage limit reset.
pub const LIMIT_RESET: &str = "Usage limit reset: work goes on";

/// What a desktop alert is about; each can be switched off in Settings.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    /// An approval, a question or a site waits for the user.
    Requests,
    Finished,
    /// Work failed, or stopped at a limit or a sign-in; and going on again.
    Problems,
    PullRequests,
    /// What a job, a plugin or an agent posts for the user.
    Messages,
}
impl AlertKind {
    pub const ALL: [Self; 5] = [
        Self::Requests,
        Self::Finished,
        Self::Problems,
        Self::PullRequests,
        Self::Messages,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Requests => "Approvals and questions",
            Self::Finished => "Finished work",
            Self::Problems => "Failures and usage limits",
            Self::PullRequests => "Pull requests",
            Self::Messages => "Messages from jobs and plugins",
        }
    }
}

/// Notification transitions, never historical state inferred on initial
/// connection: the first of a kind the user `wants` to hear of.
pub fn attention_transition(
    old: &Session,
    new: &Session,
    wants: impl Fn(AlertKind) -> bool,
) -> Option<(AlertKind, &'static str)> {
    let request = || {
        if new.approval.is_some() && new.approval != old.approval {
            Some("Approval needed")
        } else if new.questions.is_some() && new.questions != old.questions {
            Some("Your answer is needed")
        } else if new.site_ask.is_some() && new.site_ask != old.site_ask {
            Some("A site needs your OK")
        } else {
            None
        }
    };
    let went_on = || {
        let at = new.queue.continued_at;
        (at.is_some() && at != old.queue.continued_at).then_some(LIMIT_RESET)
    };
    let ended = old.mid_turn() && (new.at_prompt() || new.life().stopped());
    let outcome = new.last_turn.as_ref().map(|turn| turn.outcome);
    let problem = || match outcome {
        Some(TurnOutcome::Failed) => Some("Work failed"),
        Some(TurnOutcome::Limit) => Some("Usage limit reached"),
        Some(TurnOutcome::SignIn) => Some("Sign-in needed"),
        Some(TurnOutcome::Blocked) => Some("An action was blocked"),
        // Whoever stopped or interrupted it, or closed the app, knows.
        Some(TurnOutcome::Stopped | TurnOutcome::Interrupted) => None,
        None | Some(TurnOutcome::Finished) => None,
    };
    let finished = || {
        let done = matches!(outcome, None | Some(TurnOutcome::Finished));
        (done && new.at_prompt()).then_some(WORK_COMPLETED)
    };
    let pull_request = || {
        crate::workspace::pull_requests::attention_transition(
            old.pull_request.as_ref(),
            new.pull_request.as_ref()?,
        )
    };
    let alert = |kind, title: &dyn Fn() -> Option<&'static str>| {
        wants(kind).then(title).flatten().map(|title| (kind, title))
    };
    alert(AlertKind::Requests, &request)
        .or_else(|| alert(AlertKind::Problems, &went_on))
        .or_else(|| alert(AlertKind::Problems, &|| ended.then(problem).flatten()))
        .or_else(|| alert(AlertKind::Finished, &|| ended.then(finished).flatten()))
        .or_else(|| alert(AlertKind::PullRequests, &pull_request))
}

/// What a session is waiting to be told, in one line: the tool and what it
/// would do, the question, that a plan is ready, or the site to allow.
pub fn wanted(session: &Session) -> Option<String> {
    use sidebar::status::{ASKS_PLAN, asks_answer, asks_site, asks_tool};
    if let Some(approval) = &session.approval {
        return Some(if approval.plan.is_some() {
            ASKS_PLAN.to_owned()
        } else {
            asks_tool(&approval.label, &approval.summary)
        });
    }
    if let Some(questions) = &session.questions {
        let questions = &questions.questions;
        let first = questions.first()?;
        let asked = first.question.as_ref().or(first.header.as_ref())?;
        return Some(asks_answer(asked, questions.len() - 1));
    }
    session.site_ask.as_ref().map(|ask| asks_site(&ask.site))
}

pub use sidebar::status::one_line;

/// The approvals that ask what `session`'s does, of sessions of the same
/// project, its own first: what "Allow for all" allows, each by its own
/// request. Just its own, or none, when there is nothing to put together.
pub fn same_asks(sessions: &[Session], session: &Session) -> Vec<(SessionId, PendingRequestId)> {
    fn project(session: &Session) -> &str {
        let cwd = match session.project_cwd.as_str() {
            "" => session.cwd.as_str(),
            project => project,
        };
        cwd.trim_end_matches(['/', '\\'])
    }
    let ask = |other: &Session| {
        let approval = other.approval.as_ref()?;
        (!approval.same.is_empty()
            && !other.stopped()
            && crate::topology::federation::host_of(other.id.as_str()).is_none())
        .then(|| (approval.same.clone(), project(other).to_owned()))
    };
    let named = |other: &Session| {
        let request = other.approval.as_ref()?.request_id.as_ref()?;
        Some((other.id.clone(), PendingRequestId::from(request.as_str())))
    };
    let Some(own) = ask(session).filter(|(_, project)| !project.is_empty()) else {
        return Vec::new();
    };
    let others = sessions
        .iter()
        .filter(|other| other.id != session.id && ask(other).as_ref() == Some(&own));
    std::iter::once(session)
        .chain(others)
        .filter_map(named)
        .take(MOST_AT_ONCE)
        .collect()
}

/// What the hub takes in one `sessions.approveSame`.
const MOST_AT_ONCE: usize = 32;

#[cfg(test)]
mod tests {
    #[test]
    fn a_session_has_no_folder_on_a_machine_that_is_not_its_own() {
        let folder = |id: &str, cwd: &str| {
            let session = Session {
                id: id.into(),
                cwd: cwd.into(),
                ..Default::default()
            };
            session.folder()
        };
        assert_eq!(folder("s1", "/w"), "/w");
        assert_eq!(folder("hub:studio/s1", "/w"), "hub:studio//w");
        for cwd in ["hub:pc//w", "", "w"] {
            assert_eq!(folder("hub:studio/s1", cwd), "", "{cwd}");
        }
        assert_eq!(folder("s1", "hub:pc//w"), "");
    }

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

    fn ended_at_limit() -> Session {
        Session {
            mode: Some("input".into()),
            last_turn: Some(TurnEnd {
                outcome: TurnOutcome::Limit,
                reason: None,
                reply: None,
                at: 1,
            }),
            ..Default::default()
        }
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
        assert_eq!(
            attention_transition(&old, &new, |_| true),
            Some((AlertKind::Finished, "Work completed"))
        );
        assert_eq!(attention_transition(&new, &new, |_| true), None);
        // Its end is not wanted: a pull request merged with it still is.
        let merged = |state: &str| {
            Some(crate::workspace::pull_requests::Link {
                url: "https://github.com/o/r/pull/1".into(),
                state: state.into(),
                ..Default::default()
            })
        };
        let (mut before, mut after) = (old.clone(), new.clone());
        (before.pull_request, after.pull_request) = (merged("open"), merged("merged"));
        assert_eq!(
            attention_transition(&before, &after, |kind| kind != AlertKind::Finished),
            Some((AlertKind::PullRequests, "Pull request merged"))
        );
        for (outcome, idle, over) in [
            (
                TurnOutcome::Finished,
                Some((AlertKind::Finished, "Work completed")),
                None,
            ),
            (
                TurnOutcome::Failed,
                Some((AlertKind::Problems, "Work failed")),
                Some((AlertKind::Problems, "Work failed")),
            ),
            (
                TurnOutcome::Limit,
                Some((AlertKind::Problems, "Usage limit reached")),
                Some((AlertKind::Problems, "Usage limit reached")),
            ),
            (
                TurnOutcome::SignIn,
                Some((AlertKind::Problems, "Sign-in needed")),
                Some((AlertKind::Problems, "Sign-in needed")),
            ),
            (
                TurnOutcome::Blocked,
                Some((AlertKind::Problems, "An action was blocked")),
                Some((AlertKind::Problems, "An action was blocked")),
            ),
            (TurnOutcome::Stopped, None, None),
            (TurnOutcome::Interrupted, None, None),
        ] {
            let ended = |mode: &str| Session {
                mode: Some(mode.into()),
                last_turn: Some(TurnEnd {
                    outcome,
                    reason: None,
                    reply: None,
                    at: 1,
                }),
                ..Default::default()
            };
            assert_eq!(
                attention_transition(&old, &ended("input"), |_| true),
                idle,
                "{outcome:?}"
            );
            assert_eq!(
                attention_transition(&old, &ended("stopped"), |_| true),
                over,
                "{outcome:?}"
            );
        }
        let mut held = ended_at_limit();
        held.queue.continues_at = Some(9);
        let mut on = held.clone();
        (on.queue.continues_at, on.queue.continued_at) = (None, Some(10));
        assert_eq!(
            attention_transition(&held, &on, |_| true),
            Some((AlertKind::Problems, LIMIT_RESET))
        );
        assert_eq!(attention_transition(&on, &on, |_| true), None, "once");
        let approval = Session {
            approval: Some(crate::wire::dto::session::approval(&json!({"tool":"Read"}))),
            ..new
        };
        assert_eq!(
            attention_transition(&old, &approval, |_| true),
            Some((AlertKind::Requests, "Approval needed"))
        );
        assert_eq!(attention_transition(&approval, &approval, |_| true), None);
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
