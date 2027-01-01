//! Secondary views keep the conversation uncluttered and preserve its draft/scroll.
use super::*;
use crate::ui::conversation::quotes;
use crate::ui::sessions::history;
use crate::ui::sessions::servers;
use crate::ui::sessions::titles;
use crate::ui::topology::hosts;
use crate::ui::workspace::projects;
use crate::ui::workspace::pull_request;
use crate::ui::workspace::{pr_inbox, tickets};
use gpui::AnyElement;
use wks_native::kernel::{Provider, methods};
use wks_native::requests::ContextRequest;
use wks_native::requests::ConversationRequest;
use wks_native::requests::FleetRequest;
use wks_native::requests::LaunchRequest;
use wks_native::requests::SessionsRequest;
use wks_native::requests::TopologyRequest;
use wks_native::requests::WorkspaceRequest;
use wks_native::sessions::session::{AlertKind, attention_transition, one_line, wanted};

const HANDOFF_DESCRIPTION: &str = "Start a new session with a brief of this one’s work. The handoff message waits in the new session’s composer for you to review and send.";
const MODEL_DESCRIPTION: &str = "Choose the model, reasoning effort and access for this session.";
const MODEL_APPLY_NOTE: &str =
    "Applies to the session’s next work. A busy agent may queue the change.";
const HISTORY_DESCRIPTION: &str =
    "A snapshot of retained conversation history. Live messages continue in chat.";
const NAME_DESCRIPTION: &str = "Shown on every client of this hub.";
const END_CONFIRMATION: &str =
    "End this session? Its current work stops. You can resume its conversation later.";
const HISTORY_TRIMMED: &str =
    "The server has trimmed earlier events; this starts at its oldest retained event.";
const SETUP_INFO: &str = "Checking a connection sends a small test request and may use your provider allowance. Git is required for reviewing changes.";

/// Starts the installer helper; returns once it is waiting for the app.
pub(in crate::ui) trait UpdateStarter:
    Fn(
        &wks_native::shell::updates::InstallerHelper,
    ) -> anyhow::Result<wks_native::shell::updates::ReadyHelper>
    + Send
    + Sync
{
}
impl<
    F: Fn(
            &wks_native::shell::updates::InstallerHelper,
        ) -> anyhow::Result<wks_native::shell::updates::ReadyHelper>
        + Send
        + Sync,
> UpdateStarter for F
{
}

pub(in crate::ui) struct Extras {
    pub name: Entity<InputState>,
    /// Review's commit message; cleared once the commit lands.
    pub commit_message: Entity<InputState>,
    /// The Branch view's field for another base.
    pub review_base: super::super::workspace::review::BaseInput,
    /// Where the New session form's worktree starts.
    pub worktree: super::super::launch::worktree::WorktreeUi,
    pub worktrees: crate::ui::workspace::worktrees::WorktreesUi,
    pub merged: crate::ui::workspace::merged::MergedUi,
    /// Review's Create pull request form: title, description and base.
    pub pr_title: Entity<InputState>,
    pub pr_body: Entity<InputState>,
    pub pr_base: Entity<InputState>,
    /// What a clicked OS alert opens, sent from the alert's thread.
    pub alert_clicks: async_channel::Sender<AlertTarget>,
    pub closing: super::closing::Closing,
    /// Why some saved settings are back to their defaults.
    pub settings_problem: String,
    /// The alerts posted for a session's pending request; dropping one takes
    /// it off the desktop.
    pub open_alerts: HashMap<String, async_channel::Sender<()>>,
    /// A live access switch was sent and its receipt has not come back.
    pub access_switching: bool,
    /// The approval card's "Deny with note" box, open while it is shown.
    pub deny_note: Entity<InputState>,
    /// Each request's own note: what is typed for one is never shown on
    /// another.
    pub deny_notes: crate::ui::workspace::drafts::Drafts,
    pub deny_open: bool,
    /// The earlier parts last asked for: (session, the sessions it
    /// continues), so a roster update does not ask again.
    pub earlier_asked: Option<(
        wks_native::kernel::SessionId,
        Vec<wks_native::kernel::SessionId>,
    )>,
    /// The earlier parts last drawn and the height each of their rows took:
    /// they share one list item, which only draws the rows that show.
    pub earlier_heights: (
        std::sync::Weak<wks_native::conversation::state::EarlierParts>,
        gpui_component::BlockHeights,
    ),
    /// The limit card the user closed: (session, window, reset). A different
    /// window or reset shows it again.
    pub limit_dismissed: Option<(wks_native::kernel::SessionId, &'static str, Option<i64>)>,
    _alert_clicks: Task<()>,
    pub return_launch: bool,
    pub approval_details: bool,
    pub selected_options: Vec<std::collections::BTreeSet<usize>>,
    pub notice: String,
    /// The session this window last asked the hub to rename, until its
    /// answer: a refusal replaces this window's "Name saved".
    pub rename_sent: Option<String>,
    /// Title-island notices the user closed, by slot and text: a slot that
    /// changes, or later repeats the same text, shows again.
    pub dismissed_notices: Vec<(&'static str, String)>,
    pub show_archived: bool,
    /// The Jobs row showing its spec and runs.
    pub job_expanded: Option<String>,
    /// Re-reads the Hosts view every 10s while it is open; ends itself
    /// (and the `hosts.*`/`queue.*` watch) once the view closes.
    pub hosts_poll: Option<Task<()>>,
    pub servers: servers::Watch,
    /// The local limits editor is open.
    pub limits_open: bool,
    /// One input per `hosts::LIMITS` key, in that order.
    pub limit_inputs: Vec<Entity<InputState>>,
    pub limits_error: String,
    /// A `queue.setConfig` is on its way; the editor closes when it lands.
    pub limits_sent: bool,
    /// The `host-action` number when it was sent; only a newer one settles it.
    pub limits_after: u64,
    /// Where the New Agent form launches (`Local` is today's direct spawn).
    pub launch_host: wks_native::topology::hosts::HostChoice,
    /// "Queue if busy" for This machine: submit through the queue instead.
    pub launch_queue: bool,
    /// The project folder chosen on a peer (from its target's `cwds`).
    pub launch_host_cwd: String,
    /// The user picked `launch_host_cwd` themselves: a later targets read
    /// does not replace it with the resolved folder.
    pub launch_host_cwd_picked: bool,
    /// The newest `queue-targets` read already applied to the form.
    pub targets_seen: u64,
    /// The local folder the shown `queue.targets` answer resolved.
    pub targets_cwd: Option<String>,
    /// The last good answer on this connection: a failed re-read must not
    /// hide the picker, which would turn a peer launch into a local one.
    pub targets_last: Option<std::sync::Arc<wks_native::topology::hosts::Targets>>,
    /// Re-reads the hosts while the New Agent form is open.
    pub targets_poll: Option<Task<()>>,
    /// "Link & use" on the form: the `link-action` number before it was
    /// sent, the peer and its folder, selected once the link is saved.
    pub link_use: Option<(u64, String, String)>,
    /// The Hosts → Projects cell whose "Choose…" list is open, by (local
    /// folder, peer).
    pub link_choose: Option<(String, String)>,
    /// A `queue.submit` from the form is on its way.
    pub queue_sent: bool,
    pub queue_receipt: u64,
    /// The item that launch became (its host and id), and when: its chat
    /// opens if it starts while its confirmation is still being read.
    pub queue_follow: Option<(String, String, std::time::Instant)>,
    /// The job whose Remove was clicked once; the second click removes it.
    pub job_confirm_remove: Option<String>,
    /// The access the user picked for a proposal, by its id, until they
    /// approve it.
    pub job_access_picks: HashMap<String, wks_native::launch::Permission>,
    /// Likewise whether it works in a worktree of its own.
    pub job_worktree_picks: HashMap<String, bool>,
    /// Unsent text, kept on disk.
    pub kept: crate::ui::sessions::kept_drafts::KeptDrafts,
    /// The provider setup terminal this window opened, until it ends and
    /// setup is read again.
    pub setup_terminal: Option<String>,
    /// A one-off terminal whose window is about to open.
    pub opening_terminal: Option<String>,
    /// The skill whose Delete was clicked once; the second click deletes it.
    pub skill_confirm_remove: Option<String>,
    /// The project whose notes Settings shows; empty for those about the user.
    pub notes_open: Option<String>,
    /// The note whose Delete was clicked once; the second click deletes it.
    pub note_confirm_forget: Option<String>,
    /// The Jobs page shows every job's runs instead of the jobs.
    pub job_runs_tab: bool,
    /// The run history shows failed runs only.
    pub job_failed_only: bool,
    /// The run open in the history, by (job id, start time).
    pub job_run_open: Option<(String, i64)>,
    /// The project editor's draft (folders live here; the text fields in
    /// the inputs below until Save).
    pub group_draft: Option<wks_native::workspace::project_groups::Draft>,
    pub group_confirm_delete: bool,
    pub group_error: String,
    /// A save or delete is on its way; the editor closes when it lands.
    pub group_save_sent: bool,
    pub group_name: Entity<InputState>,
    pub group_icon: Entity<InputState>,
    pub group_color: Entity<InputState>,
    pub group_folder: Entity<InputState>,
    pub confirm_end: Option<wks_native::kernel::SessionId>,
    pub resume: Option<String>,
    /// The sandboxed Codex level [`Self::resume`] keeps to, if it has one.
    pub resume_access: Option<wks_native::kernel::CodexAccess>,
    pub local_paths: bool,
    /// This install's hub runs as a service, not in this process.
    pub hub_service: bool,
    /// No address was given: what to offer while no hub answers here.
    pub start_local: Option<super::start_local::StartLocal>,
    /// The data folder and whether an import is already recorded there, when
    /// this install owns its data and the Electron app's data is on this
    /// machine. `None` hides Settings → About's import row.
    pub electron_import: Option<(std::path::PathBuf, bool)>,
    /// An import was asked for and runs at the next launch.
    pub electron_import_requested: bool,
    pub electron_import_error: String,
    pub keep_running: std::rc::Rc<std::cell::Cell<bool>>,
    pub upload_receipt: u64,
    /// Attachments not yet at the hub, by session; the first is on its way
    /// once `upload_out`.
    pub uploads:
        std::collections::VecDeque<(String, wks_native::sessions::attachments::AttachmentSource)>,
    pub upload_out: bool,
    /// The composer's `/` menu: the highlighted row, and the draft the user
    /// dismissed it for with Esc (it stays shut until the draft changes),
    /// each keyed by (session, draft).
    pub slash_cursor: Option<(String, String, usize)>,
    pub slash_dismissed: Option<(String, String)>,
    /// The menu's list scroll, the (session, draft) it was last reset for
    /// (a new draft starts at the top), and the menu's measured height,
    /// which the dock's cards do not give up room for (the menu yields).
    pub slash_scroll: gpui::ScrollHandle,
    pub slash_scrolled_for: Option<(String, String)>,
    pub slash_menu_height: gpui::Pixels,
    /// The list's visible height as last drawn, for scrolling a row into
    /// view (the list draws only the rows near it, so it scrolls itself).
    pub slash_list_height: gpui::Pixels,
    /// Sessions whose draft in [`Unsent::sent_drafts`](crate::ui::sessions::unsent::Unsent)
    /// this chat sent.
    pub sent_here: std::collections::HashSet<String>,
    /// Where the composer's caret or selection started when last seen
    /// (UTF-16): where the next change to it begins.
    pub composer_from: usize,
    pub answer_watches: Vec<gpui::Subscription>,
    pub quote_pick: Option<quotes::QuotePick>,
    /// Lines picked in a diff, in Changes or on a turn's card.
    pub diff_pick: Option<crate::ui::workspace::diff_pick::DiffPick>,
    pub history_page: usize,
    /// The History page's messages, and what `history_list` holds: the read
    /// and the page of it.
    pub history_list: ListState,
    pub history_listed: (
        std::sync::Weak<wks_native::conversation::state::HistoryRows>,
        usize,
    ),
    pub question_signature: String,
    pub answers: Vec<Entity<InputState>>,
    /// The hub accepted answers for the current question set; the picker
    /// stays read-only until the set changes or the user chooses to edit.
    pub answers_sent: bool,
    /// Signature and literal answers accepted into the command queue. Keep it
    /// across question changes so a late receipt cannot lock a new question.
    pub answer_submission: Option<(String, Vec<String>)>,
    pub answer_error: Option<String>,
    pub question_scroll: gpui::ScrollHandle,
    /// Keyboard focus for each question's option rows, so moving focus can
    /// scroll the focused row into view inside the question list.
    pub option_focus: Vec<Vec<FocusHandle>>,
    /// The list child that last held focus, scrolled into view once.
    pub question_focused: std::cell::Cell<Option<usize>>,
    /// Background update checks (started by the app, never by tests).
    pub _update_timer: Option<Task<()>>,
    /// Background provider CLI release checks (started with the above).
    pub _cli_release_timer: Option<Task<()>>,
    /// The download request already handed to the installer helper.
    pub update_handoff: u64,
    /// A downloaded, verified installer and its version, until handed off.
    pub update_installer: Option<(String, String)>,
    /// The helper is starting; the app quits once it reports it is waiting.
    pub update_handing_off: bool,
    /// An accepted helper, retained even if it later fails: never start a
    /// competing installer after an ambiguous handoff.
    pub update_helper_ready: Option<wks_native::shell::updates::ReadyHelper>,
    /// Hand-off progress, failures and the last update's outcome.
    pub update_notice: String,
    /// The kept previous version About offers to roll back to (macOS and
    /// Linux), read at launch.
    pub update_rollback: Option<wks_native::shell::updates::RollbackOffer>,
    /// The handoff in progress is a rollback, not an update.
    pub update_rolling_back: bool,
    /// Starts the installer helper (tests substitute a recorder).
    pub update_starter: std::sync::Arc<dyn UpdateStarter>,
    /// The session's model, context window and effort when Change model
    /// opened, so Apply sends only what the user actually changed.
    pub model_base: Option<(String, Option<u64>, String)>,
    /// The hub's `agents.childFullAccess` / `fleetFullAccess` as last read or
    /// saved; `None` until read. Never assumed from a pending toggle.
    pub child_access: Option<(bool, bool)>,
    pub child_access_receipt: u64,
    /// The hub's `agents.jobFullAccess` as last read or saved; `None` until
    /// read. Never assumed from a pending toggle.
    pub job_access: Option<bool>,
    pub job_access_receipt: u64,
    /// The hub's `agents.ignoreExternalMcp` as last read or saved; `None`
    /// until read. Never assumed from a pending toggle.
    pub external_mcp: Option<bool>,
    pub external_mcp_receipt: u64,
    /// The hub's keep-warm, artifact cleanup, Fleet and startup settings as
    /// last read or saved (see `features::hub_settings`); `None` until read.
    pub hub_settings: Option<std::sync::Arc<wks_native::shell::hub_settings::HubSettings>>,
    pub hub_settings_receipt: u64,
    /// The hub's Claude launch profiles and the Settings form over them.
    pub profiles: crate::ui::shell::launch_profiles::ProfilePane,
    /// Jira (`tickets.jira`) Settings fields, and the last hub value copied
    /// into them so unrelated refreshes never overwrite edits in progress.
    pub jira_site: Entity<InputState>,
    pub jira_email: Entity<InputState>,
    pub jira_token_file: Entity<InputState>,
    pub jira_projects: Entity<InputState>,
    pub jira_jql: Entity<InputState>,
    pub jira_api: String,
    pub jira_applied: Option<wks_native::shell::hub_settings::JiraSettings>,
    /// Settings' list of ACP agents and the form open on one of them.
    pub acp: crate::ui::shell::acp_agents::AcpUi,
    /// The GitLab, Gitea and GitHub forms, in the order of `GitServer::ALL`.
    pub git_servers: [crate::ui::shell::git_servers::GitServerForm; 3],
    /// Settings' "Assistant name" field (`agents.lookout.name`), and the
    /// hub's name last copied into it, so a status event never overwrites
    /// an edit in progress unless the name itself changed.
    pub assistant_name: Entity<InputState>,
    pub assistant_name_applied: Option<String>,
    /// Settings' "Assistant folder" field (`agents.lookout.cwd`), and the
    /// hub's value last copied into it.
    pub assistant_folder: Entity<InputState>,
    pub assistant_folder_applied: Option<String>,
    /// Settings' "Saved chats": how long chats are kept, and backups.
    pub saved_chats: crate::ui::shell::saved_chats::SavedChats,
    /// The hub's `agents.autoTitle` as last read or saved (see
    /// `features::title_settings`); `None` until read.
    pub titles: Option<std::sync::Arc<wks_native::sessions::titles::TitleSettings>>,
    pub titles_receipt: u64,
    /// The hub's default terminal shell and installable shells as last read
    /// or saved (see `terminal::shell_settings`); `None` until read.
    pub terminal_shell: Option<std::sync::Arc<wks_native::sessions::terminal::ShellSettings>>,
    pub terminal_shell_receipt: u64,
    /// Each provider CLI's binary, version and update plan as last read (see
    /// `wks_native::launch::provider_cli::report`); `None` until read.
    pub provider_clis: Option<std::sync::Arc<wks_native::launch::state::CliReport>>,
    pub provider_clis_receipt: u64,
    /// One path field per `provider_cli::PROVIDERS` entry, in order, and
    /// the saved value last copied into each.
    pub binary_inputs: Vec<Entity<InputState>>,
    pub binary_applied: Vec<Option<String>>,
    /// A path refused before or by its save: (provider, why).
    pub binary_error: Option<(String, String)>,
    /// The newest finished Update per request key, so each re-reads once.
    pub provider_cli_update_seen: HashMap<&'static str, u64>,
    /// Harness whose title model is edited while titles follow each agent;
    /// seeded from the default agent on the first Settings visit.
    pub title_harness: String,
    pub title_harness_seeded: bool,
    pub title_picker: Entity<SelectState<SearchableVec<super::launch::PickerItem>>>,
    pub _title_picker_subscription: gpui::Subscription,
    /// Focus regained: Review's pull request is looked up again.
    pub _activation: gpui::Subscription,
    /// Provider, choice and rows the picker was last built for.
    pub title_picker_key: String,
    /// The last change sent, until a newer titles receipt arrives.
    pub title_sent: Option<wks_native::sessions::titles::TitleChange>,
    pub title_sent_after: u64,
    /// Archive changes sent to the hub and not yet confirmed: shown at once,
    /// settled by the hub's document or by the request's receipt.
    /// Sessions at work whose archive can still be undone.
    pub archive_leaving: Vec<super::super::sessions::archive::Leaving>,
    pub archive_pending: std::collections::BTreeMap<String, bool>,
    /// A session [`Self::notice`] is about, by that notice's words, for the
    /// button that opens it.
    pub notice_session: Option<(String, wks_native::kernel::SessionId)>,
    /// An ended session opened from History's Resume: its transcript shows
    /// and the composer's next message resumes it, as for a paused one.
    pub resume_open: Option<String>,
    /// Stopped sessions whose conversation was read and found empty: they
    /// have nothing to resume ([`Workspace::nothing_to_resume`]).
    pub no_conversation: std::collections::HashSet<String>,
    /// Sessions whose resume the provider refused as having no conversation
    /// ("No conversation found"): nothing to resume, whatever a read says.
    pub no_resume: std::collections::HashSet<String>,
    /// Of those, the ones whose refused agent has not exited yet, and
    /// whether it was seen at rest since: shown stopped meanwhile
    /// ([`Workspace::end_refused`]).
    pub refused_live: std::collections::BTreeMap<String, bool>,
    /// The session and text this chat last put in the window's store.
    pub put_away: Option<(String, String)>,
    /// The resume this window has out (one launch at a time): its session,
    /// and the draft it took until its receipt.
    pub resume_out: Option<(String, crate::ui::sessions::sent::SentDraft)>,
    /// This window's launches that went on in the background while their
    /// worktree is set up, by number ([`Workspace::settle_late_launches`]).
    pub background: std::collections::BTreeSet<u64>,
    /// The drafts of the resumes the hub took, by the number they went out
    /// as, until the controller says what became of each
    /// ([`Workspace::settle_resumes`]).
    pub resumed: std::collections::BTreeMap<u64, crate::ui::sessions::sent::SentDraft>,
    /// The paused session opened to resume, or whose composer took focus:
    /// it is pre-warmed while it stays open ([`Workspace::sync_prewarm`]).
    pub prewarm_asked: Option<String>,
    /// Claude's suggested next prompts ([`Workspace::sync_suggestion`]).
    pub suggestions: crate::ui::sessions::suggestions::Suggestions,
    /// The session last told to the controller as the one to keep warm.
    pub prewarm_sent: Option<String>,
    /// One write at a time per session; later clicks update the desired value.
    pub archive_inflight: std::collections::BTreeMap<String, bool>,
    /// Where an undone archive's chat goes once the hub has it back.
    pub archive_places:
        std::collections::BTreeMap<String, wks_native::kernel::sidebar::triage::Triage>,
    pub archive_receipt: u64,
    /// Device-only archives already offered to the hub this run.
    pub archive_migrating: std::collections::BTreeSet<String>,
    /// Who writes the brief on Continue with…
    pub handoff_brief: wks_native::launch::handoff::Brief,
    /// The successor is a fresh agent of the source's own provider ("Start
    /// fresh from a summary") rather than the other provider.
    pub handoff_fresh: bool,
    /// The agent picked to take the session over; `None` is the usual one.
    pub handoff_to: Option<crate::ui::launch::model_menu::Harness>,
    /// A summary handoff asked for a session not yet selected; the page opens
    /// when the selection lands (see `start_summary_handoff`).
    pub summary_pending: Option<String>,
    /// This window asked for a handoff and awaits a receipt newer than
    /// `handoff_seen` (the latest one when it asked).
    pub handoff_sent: bool,
    pub handoff_seen: u64,
    /// Session history's search, groups and keyboard cursor.
    pub recent: history::RecentUi,
    /// The error the Diagnose panel is open on (see `super::diagnose`).
    pub diagnosis: Option<wks_native::shell::diagnose::Subject>,
    pub cover: super::covers::Cover,
}
impl Extras {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let title_picker = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(titles::title_model_items("", &[], "")),
                Some(gpui_component::IndexPath::new(0)),
                window,
                cx,
            )
            .searchable(true)
        });
        let _title_picker_subscription =
            cx.subscribe_in(&title_picker, window, Workspace::on_title_pick);
        let _activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh_pr_lookup(cx);
                this.look_at_review(cx);
            }
        });
        // A pressed button that goes away takes the focus with it, and without
        // any the window hears no shortcut. What was given the focus just
        // before it is drawn gets a moment to appear.
        cx.on_focus_lost(window, |_, window, cx| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if !this.focus.contains_focused(window, cx) {
                        window.focus(&this.focus);
                    }
                });
            })
            .detach();
        })
        .detach();
        let (alert_clicks, clicked) = async_channel::unbounded::<AlertTarget>();
        let _alert_clicks = cx.spawn_in(window, async move |this, cx| {
            while let Ok(target) = clicked.recv().await {
                if this
                    .update_in(cx, |this, window, cx| this.open_alert(target, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            alert_clicks,
            closing: Default::default(),
            settings_problem: String::new(),
            open_alerts: HashMap::new(),
            _alert_clicks,
            access_switching: false,
            deny_note: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Tell the agent what to do instead")
            }),
            deny_notes: Default::default(),
            deny_open: false,
            earlier_asked: None,
            earlier_heights: Default::default(),
            limit_dismissed: None,
            name: cx.new(|cx| InputState::new(window, cx).placeholder("Session name")),
            commit_message: cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(1, 4)
                    .placeholder("Commit message (Ctrl+Enter to commit)")
            }),
            review_base: super::super::workspace::review::BaseInput::new(
                window,
                cx,
                Workspace::typed_base,
            ),
            worktree: super::super::launch::worktree::WorktreeUi::new(window, cx),
            worktrees: Default::default(),
            merged: Default::default(),
            pr_title: cx.new(|cx| InputState::new(window, cx).placeholder("Title")),
            pr_body: cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(6, 16)
                    .placeholder("What changed and why")
            }),
            pr_base: cx.new(|cx| InputState::new(window, cx)),
            return_launch: false,
            approval_details: false,
            selected_options: Vec::new(),
            notice: String::new(),
            dismissed_notices: Vec::new(),
            show_archived: false,
            job_expanded: None,
            hosts_poll: None,
            servers: Default::default(),
            limits_open: false,
            limit_inputs: wks_native::topology::hosts::LIMITS
                .iter()
                .map(|_| cx.new(|cx| InputState::new(window, cx)))
                .collect(),
            limits_error: String::new(),
            limits_sent: false,
            limits_after: 0,
            launch_host: Default::default(),
            launch_queue: false,
            launch_host_cwd: String::new(),
            launch_host_cwd_picked: false,
            targets_seen: 0,
            targets_cwd: None,
            targets_last: None,
            targets_poll: None,
            link_use: None,
            link_choose: None,
            queue_sent: false,
            queue_receipt: 0,
            queue_follow: None,
            job_confirm_remove: None,
            job_access_picks: HashMap::new(),
            job_worktree_picks: HashMap::new(),
            kept: Default::default(),
            setup_terminal: None,
            opening_terminal: None,
            skill_confirm_remove: None,
            notes_open: None,
            note_confirm_forget: None,
            job_runs_tab: false,
            job_failed_only: false,
            job_run_open: None,
            group_draft: None,
            group_confirm_delete: false,
            group_error: String::new(),
            group_save_sent: false,
            group_name: cx.new(|cx| InputState::new(window, cx).placeholder("Acme")),
            group_icon: cx.new(|cx| InputState::new(window, cx).placeholder("🚀")),
            group_color: cx.new(|cx| InputState::new(window, cx).placeholder("#5b8def")),
            group_folder: cx
                .new(|cx| InputState::new(window, cx).placeholder("/path/to/another/repository")),
            confirm_end: None,
            resume: None,
            resume_access: None,
            local_paths: false,
            hub_service: false,
            start_local: None,
            electron_import: None,
            electron_import_requested: false,
            electron_import_error: String::new(),
            keep_running: Default::default(),
            upload_receipt: 0,
            uploads: Default::default(),
            upload_out: false,
            slash_cursor: None,
            slash_dismissed: None,
            slash_scroll: gpui::ScrollHandle::new(),
            slash_scrolled_for: None,
            slash_menu_height: gpui::Pixels::ZERO,
            slash_list_height: gpui::Pixels::ZERO,
            sent_here: Default::default(),
            composer_from: 0,
            answer_watches: Vec::new(),
            quote_pick: None,
            diff_pick: None,
            history_page: 0,
            history_list: ListState::new(0, ListAlignment::Top, px(200.)),
            history_listed: Default::default(),
            question_signature: String::new(),
            answers: Vec::new(),
            answers_sent: false,
            answer_submission: None,
            answer_error: None,
            question_scroll: gpui::ScrollHandle::new(),
            option_focus: Vec::new(),
            question_focused: Default::default(),
            _update_timer: None,
            _cli_release_timer: None,
            update_handoff: 0,
            update_installer: None,
            update_handing_off: false,
            update_helper_ready: None,
            update_notice: String::new(),
            update_rollback: None,
            update_rolling_back: false,
            update_starter: std::sync::Arc::new(wks_native::shell::updates::hand_off),
            model_base: None,
            child_access: None,
            child_access_receipt: 0,
            job_access: None,
            job_access_receipt: 0,
            external_mcp: None,
            external_mcp_receipt: 0,
            hub_settings: None,
            hub_settings_receipt: 0,
            profiles: crate::ui::shell::launch_profiles::ProfilePane::new(window, cx),
            jira_site: cx
                .new(|cx| InputState::new(window, cx).placeholder("https://acme.atlassian.net")),
            jira_email: cx
                .new(|cx| InputState::new(window, cx).placeholder("you@acme.com (Jira Cloud)")),
            jira_token_file: cx.new(|cx| {
                InputState::new(window, cx).placeholder("~/.config/workspacer/jira-token")
            }),
            jira_projects: cx
                .new(|cx| InputState::new(window, cx).placeholder("PROJ, OPS (optional)")),
            jira_jql: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Optional JQL (default: open issues assigned to you)")
            }),
            jira_api: String::new(),
            jira_applied: None,
            acp: Default::default(),
            git_servers: crate::ui::shell::git_servers::forms(window, cx),
            assistant_name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(wks_native::sessions::lookout::DEFAULT_ASSISTANT_NAME)
            }),
            assistant_name_applied: None,
            assistant_folder: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(wks_native::shell::hub_settings::DEFAULT_LOOKOUT_FOLDER)
            }),
            assistant_folder_applied: None,
            saved_chats: crate::ui::shell::saved_chats::SavedChats::new(window, cx),
            titles: None,
            titles_receipt: 0,
            terminal_shell: None,
            terminal_shell_receipt: 0,
            provider_clis: None,
            provider_clis_receipt: 0,
            binary_inputs: wks_native::launch::provider_cli::PROVIDERS
                .iter()
                .map(|_| cx.new(|cx| InputState::new(window, cx).placeholder("Auto-detect")))
                .collect(),
            binary_applied: vec![None; wks_native::launch::provider_cli::PROVIDERS.len()],
            binary_error: None,
            provider_cli_update_seen: HashMap::new(),
            title_harness: Provider::Claude.to_string(),
            title_harness_seeded: false,
            title_picker,
            _title_picker_subscription,
            _activation,
            title_picker_key: String::new(),
            title_sent: None,
            title_sent_after: 0,
            archive_leaving: Vec::new(),
            archive_pending: Default::default(),
            notice_session: None,
            resume_open: None,
            no_conversation: Default::default(),
            no_resume: Default::default(),
            refused_live: Default::default(),
            put_away: None,
            resume_out: None,
            background: Default::default(),
            resumed: Default::default(),
            rename_sent: None,
            prewarm_asked: None,
            suggestions: Default::default(),
            prewarm_sent: None,
            archive_inflight: Default::default(),
            archive_places: Default::default(),
            archive_receipt: 0,
            archive_migrating: Default::default(),
            handoff_brief: Default::default(),
            handoff_fresh: false,
            handoff_to: None,
            summary_pending: None,
            handoff_sent: false,
            handoff_seen: 0,
            recent: history::RecentUi::new(window, cx),
            diagnosis: None,
            cover: Default::default(),
        }
    }
}
/// What clicking an OS alert opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum AlertTarget {
    Session(String),
    /// The browser pane on this session, or the user's own.
    Browser(String),
    Jobs,
}

/// An OS alert, for a session or about a job.
#[cfg_attr(all(test, feature = "ui-tests"), allow(dead_code))]
pub(in crate::ui) struct Alert {
    pub title: String,
    pub body: String,
    pub opens: AlertTarget,
    /// Closes the alert when the other end goes: its request was answered.
    pub settled: Option<async_channel::Receiver<()>>,
    pub sound: bool,
}

/// Bodies are markup on Linux and BSD desktops, and a command is not.
#[cfg(all(unix, not(target_os = "macos"), not(all(test, feature = "ui-tests"))))]
fn plain_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// OS notifications for sessions that need attention while the window is in
/// the background. Shown off the UI thread, at most five per update. Where
/// the platform reports clicks (XDG on Linux/BSD, Windows toasts), each alert
/// waits on its own thread until it is clicked or closed, and a click opens
/// its session in this window.
#[cfg(not(all(test, feature = "ui-tests")))]
pub(in crate::ui) fn post_attention_alerts(
    alerts: Vec<Alert>,
    clicks: async_channel::Sender<AlertTarget>,
    _: &mut Context<Workspace>,
) {
    for alert in alerts.into_iter().take(5) {
        let clicks = clicks.clone();
        let spawned = std::thread::Builder::new()
            .name("wks-alert".into())
            .spawn(move || {
                let mut notification = notify_rust::Notification::new();
                notification
                    .summary(&alert.title)
                    .body(&alert.body)
                    .appname("Workspacer Native");
                #[cfg(all(unix, not(target_os = "macos")))]
                notification
                    .body(&plain_markup(&alert.body))
                    .action("default", "Open");
                #[cfg(target_os = "windows")]
                notification.app_id("Workspacer.Native");
                // Windows and macOS are silent unless a sound is named, by
                // each platform's own name for its usual one. A Linux desktop
                // may play one of its own accord.
                #[cfg(target_os = "windows")]
                let usual = "Default";
                #[cfg(target_os = "macos")]
                let usual = "NSUserNotificationDefaultSoundName";
                #[cfg(all(unix, not(target_os = "macos")))]
                let usual = "message-new-instant";
                if alert.sound {
                    notification.sound_name(usual);
                } else {
                    #[cfg(all(unix, not(target_os = "macos")))]
                    notification.hint(notify_rust::Hint::SuppressSound(true));
                }
                let handle = match notification.show() {
                    Ok(handle) => handle,
                    Err(error) => {
                        eprintln!("Native notification unavailable: {error}");
                        return;
                    }
                };
                #[cfg(all(unix, not(target_os = "macos")))]
                wait_on_alert(handle, alert, clicks);
                // Neither toasts nor macOS alerts can be taken back here.
                #[cfg(any(target_os = "macos", windows))]
                drop(alert.settled);
                #[cfg(target_os = "windows")]
                let _ = handle.wait_for_response(|response: &notify_rust::NotificationResponse| {
                    if matches!(
                        response,
                        notify_rust::NotificationResponse::Default
                            | notify_rust::NotificationResponse::Action(_)
                    ) {
                        let _ = clicks.send_blocking(alert.opens);
                    }
                });
                // macOS reports no clicks, so nothing opens the session.
                #[cfg(target_os = "macos")]
                let _ = (handle, clicks, alert.opens);
            });
        if let Err(error) = spawned {
            eprintln!("Native notification unavailable: {error}");
        }
    }
}

/// Until the alert is clicked or closed, or its request is settled, which
/// closes it.
#[cfg(all(unix, not(target_os = "macos"), not(all(test, feature = "ui-tests"))))]
fn wait_on_alert(
    handle: notify_rust::NotificationHandle,
    alert: Alert,
    clicks: async_channel::Sender<AlertTarget>,
) {
    use futures_util::future::{Either, select};
    let clicked = std::cell::Cell::new(false);
    let acted = handle.wait_for_action_async(|response: &notify_rust::NotificationResponse| {
        clicked.set(match response {
            notify_rust::NotificationResponse::Default => true,
            notify_rust::NotificationResponse::Action(action) => action == "default",
            _ => false,
        })
    });
    let settled = async {
        match &alert.settled {
            Some(settled) => {
                let _ = settled.recv().await;
            }
            None => std::future::pending().await,
        }
    };
    // One small runtime per alert thread; the bus connection has its own.
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().build() else {
        return;
    };
    runtime.block_on(async {
        let (acted, settled) = (std::pin::pin!(acted), std::pin::pin!(settled));
        if let Either::Right(_) = select(acted, settled).await {
            handle.close_async().await;
        }
    });
    if clicked.get() {
        let _ = clicks.send_blocking(alert.opens);
    }
}

/// The UI tests record alerts instead of showing them. A real one is
/// platform FFI on the GPUI test thread, which runs "background" tasks: a
/// WinRT toast in the COM apartment each test platform opens and closes (the
/// serial Windows suite died with an access violation starting the second
/// test to raise one, on a fresh thread), D-Bus on the developer's desktop.
#[cfg(all(test, feature = "ui-tests"))]
pub(in crate::ui) fn post_attention_alerts(
    alerts: Vec<Alert>,
    _: async_channel::Sender<AlertTarget>,
    _: &mut Context<Workspace>,
) {
    POSTED_ALERTS.with_borrow_mut(|posted| {
        posted.extend(
            alerts
                .into_iter()
                .take(5)
                .map(|Alert { title, body, .. }| (title, body)),
        )
    });
}

#[cfg(all(test, feature = "ui-tests"))]
thread_local! {
    pub(in crate::ui) static POSTED_ALERTS: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

impl Workspace {
    pub fn configure_local(
        &mut self,
        local_paths: bool,
        keep_running: std::rc::Rc<std::cell::Cell<bool>>,
    ) {
        self.extras.local_paths = local_paths;
        self.settings.keep_running = keep_running.get();
        self.extras.keep_running = keep_running;
    }
    pub fn configure_hub_service(&mut self, service: bool) {
        self.extras.hub_service = service;
    }
    /// Offer Settings → About's "Import from the Electron app" for the data
    /// folder this install owns.
    pub fn configure_electron_import(&mut self, offer: Option<(std::path::PathBuf, bool)>) {
        self.extras.electron_import_requested = offer.as_ref().is_some_and(|(directory, _)| {
            directory
                .join(wks_native::shell::data_dir::IMPORT_REQUEST_FILE)
                .is_file()
        });
        self.extras.electron_import = offer;
    }
    /// Ask the next launch to import (or cancel that). The import replaces
    /// the store's data, so it cannot run under the live backend.
    pub(in crate::ui) fn request_electron_import(&mut self, wanted: bool, cx: &mut Context<Self>) {
        let Some((directory, _)) = &self.extras.electron_import else {
            return;
        };
        let request = directory.join(wks_native::shell::data_dir::IMPORT_REQUEST_FILE);
        let result = if wanted {
            std::fs::write(&request, "")
        } else {
            match std::fs::remove_file(&request) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        };
        match result {
            Ok(()) => {
                self.extras.electron_import_requested = wanted;
                self.extras.electron_import_error.clear();
            }
            Err(error) => {
                self.extras.electron_import_error =
                    format!("Could not record the request: {error}");
            }
        }
        cx.notify();
    }
    pub(in crate::ui) fn selected_session(&self) -> Option<&Session> {
        self.view
            .sessions
            .roster
            .iter()
            .find(|s| Some(&s.id) == self.view.sessions.selected.as_ref())
    }
    pub(in crate::ui) fn session_title(&self, session: &Session) -> String {
        self.settings
            .names
            .get(&self.project_scope)
            .and_then(|m| m.get(session.id.as_str()))
            .cloned()
            .unwrap_or_else(|| session.title().into())
    }
    pub(in crate::ui) fn request(
        &mut self,
        request: impl Into<ContextRequest>,
        cx: &mut Context<Self>,
    ) {
        self.extras.notice.clear();
        self.command(Command::Request(request.into()), cx);
    }
    pub(in crate::ui) fn open_feature(
        &mut self,
        screen: Screen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !screen.of_session()
            && self.ask_window(window, cx, move |this, window, cx| {
                this.open_feature(screen, window, cx)
            })
        {
            return;
        }
        if self.spawn_pending || self.view.launch.creating {
            return;
        }
        if self.new_session && screen == Screen::Setup {
            self.extras.return_launch = true;
        }
        // Handoff and pull requests work on the session's checkout, which for
        // a linked machine's session is on that machine. Review reads it there.
        if screen == Screen::PullRequest && self.refuse_remote(cx) {
            return;
        }
        self.show_screen(screen, window, cx);
        self.extras.notice.clear();
        self.extras.confirm_end = None;
        match screen {
            Screen::Recent => {
                self.request(SessionsRequest::Recent, cx);
                self.enter_recent(window, cx);
            }
            Screen::Jobs => {
                self.extras.job_confirm_remove = None;
                self.request(FleetRequest::Jobs, cx);
                self.request(FleetRequest::JobRuns, cx);
            }
            Screen::Hosts => self.open_hosts(cx),
            Screen::Servers => self.read_servers(cx),
            Screen::Changes => {
                if let Some(s) = self.selected_session() {
                    let cwd = s.folder();
                    self.open_review(&cwd, cx);
                }
                self.refresh_pr_lookup(cx);
            }
            Screen::History => {
                if let Some(s) = self.selected_session().cloned() {
                    self.extras.history_page = 0;
                    self.extras.history_list.reset(0);
                    self.extras.history_listed = Default::default();
                    self.request(
                        ConversationRequest::History {
                            session: s.id.to_string(),
                        },
                        cx,
                    );
                }
            }
            Screen::Session => {
                if let Some(s) = self.selected_session() {
                    let name = self.session_title(s);
                    self.extras.name.update(cx, |input, cx| {
                        input.set_value(name, window, cx);
                        input.focus(window, cx);
                    });
                }
            }
            Screen::Setup => self.request(
                LaunchRequest::Setup {
                    provider: self.provider.clone(),
                    check: false,
                },
                cx,
            ),
            Screen::Model => {
                if !self.supported_session() {
                    self.extras.notice =
                        "Model controls are available for Claude, Codex, and Antigravity sessions."
                            .into();
                    return;
                }
                if let Some(s) = self.selected_session().cloned() {
                    self.choose_provider(wks_native::launch::handoff::same(&s), window, cx);
                    // The catalog is scoped to the session's own folder.
                    self.projects.cwd = s.folder_here().unwrap_or_default();
                    self.model_choice = "__custom".into();
                    self.model_picker.update(cx, |picker, cx| {
                        picker.set_selected_value(&String::from("__custom"), window, cx)
                    });
                    self.model
                        .update(cx, |input, cx| input.set_value(s.model.clone(), window, cx));
                    self.context_window = s.context_window;
                    self.effort = s.effort.clone();
                    self.extras.model_base =
                        Some((s.model.clone(), s.context_window, s.effort.clone()));
                    self.select_exact_model(window, cx);
                    self.reconcile_effort(window, cx);
                    self.load_models(true, cx);
                }
            }
            Screen::Handoff => self.open_handoff(window, cx),
            Screen::PullRequest => self.open_pull_request(cx),
            Screen::PullRequests => self.open_pull_requests(cx),
            Screen::Tickets => self.open_tickets(cx),
            _ => {}
        }
        cx.notify();
    }
    pub(in crate::ui) fn back_from_feature(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.extras.return_launch {
            self.extras.return_launch = false;
            self.screen = Screen::Conversation;
            self.new_session = true;
            if self.projects.picker_open {
                self.project_query
                    .update(cx, |input, cx| input.focus(window, cx));
            } else {
                self.prompt.update(cx, |input, cx| input.focus(window, cx));
            }
            self.load_models(false, cx);
            cx.notify();
        } else {
            self.show_screen(Screen::Conversation, window, cx);
        }
    }
    pub(in crate::ui) fn supported_session(&self) -> bool {
        // Built-in providers only: an ACP agent's catalog is per agent.
        self.selected_session()
            .is_some_and(|s| s.provider.launchable())
    }
    pub(in crate::ui) fn sync_features(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_file_viewer(next, window, cx);
        if self.owns_window() {
            self.sync_archive(next, cx);
        }
        self.sync_project_groups(next);
        self.sync_hosts(next, window, cx);
        self.sync_assistant_name(next, window, cx);
        self.close_settled_alerts(next);
        if self.owns_window()
            && self.settings.notifications
            && self.view.shell.connected
            && next.shell.connected
            && !window.is_window_active()
        {
            self.alert_attention(next, cx);
        }
        self.refresh_review_after_turn(next, cx);
        self.sync_pull_request(next, cx);
        self.sync_submitted_review(next, window, cx);
        self.sync_merge(next, cx);
        // The deny note belongs to one approval; a new or resolved one closes it.
        let approval_of = |view: &View| {
            view.sessions
                .selected
                .as_ref()
                .and_then(|id| view.sessions.roster.iter().find(|s| &s.id == id))
                .map(|s| (s.approval.clone(), s.card()))
                .filter(|(approval, _)| approval.is_some())
        };
        if approval_of(&self.view) != approval_of(next) {
            self.extras.deny_open = false;
        }
        let child = &next.shell.child_access;
        if child.request.is_some()
            && !child.loading
            && child.number > self.extras.child_access_receipt
        {
            self.extras.child_access_receipt = child.number;
            if let Some(access) = child.ready() {
                self.extras.child_access =
                    Some((access.child_full_access, access.fleet_full_access));
            }
        }
        let jobs = &next.shell.job_access;
        if jobs.request.is_some() && !jobs.loading && jobs.number > self.extras.job_access_receipt {
            self.extras.job_access_receipt = jobs.number;
            if let Some(access) = jobs.ready() {
                self.extras.job_access = Some(access.full_access);
            }
        }
        let mcp = &next.shell.external_mcp;
        if mcp.request.is_some() && !mcp.loading && mcp.number > self.extras.external_mcp_receipt {
            self.extras.external_mcp_receipt = mcp.number;
            if let Some(setting) = mcp.ready() {
                self.extras.external_mcp = Some(setting.ignore);
            }
        }
        let hub = &next.shell.hub_settings;
        if let Some(state) = hub.status()
            && !state.loading
            && state.number > self.extras.hub_settings_receipt
        {
            self.extras.hub_settings_receipt = state.number;
            // A failed write leaves the last verified state, never the guess.
            if state.error.is_none() {
                self.extras.hub_settings = hub.value.clone();
                self.adopt_simple_chat(next, cx);
                self.sync_jira_settings(window, cx);
                self.sync_git_servers(next, window, cx);
                self.sync_acp_agents(next);
                self.sync_assistant_folder(window, cx);
                self.sync_browser_path(window, cx);
                if matches!(
                    state.request,
                    wks_native::requests::ShellRequest::HubSettings { set: Some(change) }
                        if change.pointer.starts_with("/tickets/jira")
                ) && next.may_call(methods::TICKETS_PROVIDERS)
                {
                    self.request(WorkspaceRequest::TicketProviders, cx);
                }
            }
        }
        self.sync_saved_chats(next, window, cx);
        let profiles = &next.shell.claude_profiles;
        if let Some(state) = profiles.status()
            && !state.loading
            && state.number > self.extras.profiles.receipt
        {
            self.extras.profiles.receipt = state.number;
            // A failed write leaves the last verified list, never the guess.
            if state.error.is_none() {
                self.adopt_profiles(profiles.value.clone(), window, cx);
            } else {
                self.profiles_change_failed();
            }
        }
        let titles = &next.sessions.titles;
        if let Some(state) = titles.status()
            && !state.loading
            && state.number > self.extras.titles_receipt
        {
            self.extras.titles_receipt = state.number;
            // A failed write leaves the last verified state, never the guess.
            if state.error.is_none() {
                self.extras.titles = titles.value.clone();
            }
        }
        let shell = &next.sessions.terminal_shell;
        if let Some(state) = shell.status()
            && !state.loading
            && state.number > self.extras.terminal_shell_receipt
        {
            self.extras.terminal_shell_receipt = state.number;
            if state.error.is_none() {
                self.extras.terminal_shell = shell.value.clone();
            }
        }
        self.sync_provider_clis(next, window, cx);
        self.sync_attachments(next, window, cx);
        self.sync_questions(next, window, cx);
        // Deleted for good from History: what was typed for it goes too.
        if let Some(status) = next.sessions.forget.status()
            && !status.loading
            && status.error.is_none()
            && let SessionsRequest::ForgetSession { session } = status.request
        {
            self.forget_kept_drafts(session);
            self.forget_in_splits(session);
            self.forget_review_comments(session);
            for (_, chat, _) in self.chats_beside() {
                chat.update(cx, |chat, _| chat.forget_review_comments(session));
            }
            self.end_if_done(session, cx);
        }
        self.sync_queue(next, window, cx);
        self.sync_async_questions(next);
        self.sync_ticket_projects(next);
        self.sync_ticket_writes(next, window, cx);
        self.sync_ticket_proposals(next, window, cx);
        if self.view.sessions.selected != next.sessions.selected {
            self.extras.confirm_end = None;
            // An armed Discard never carries over to another session's
            // Changes screen, where the same path could be a different file.
            self.review.confirm_discard = None;
            self.review.branch.menu = None;
            if matches!(
                self.screen,
                Screen::Changes
                    | Screen::History
                    | Screen::Session
                    | Screen::Model
                    | Screen::Handoff
                    | Screen::PullRequest
            ) {
                self.screen = Screen::Conversation;
            }
        }
    }
    /// Take back the alerts whose request was answered, here, on another
    /// device or by the agent moving on.
    fn close_settled_alerts(&mut self, next: &View) {
        // An offline roster is only the last one seen.
        if self.extras.open_alerts.is_empty() || !next.shell.connected {
            return;
        }
        let find = |view: &View, id: &str| {
            view.sessions
                .roster
                .iter()
                .find(|s| s.id == id)
                .map(|s| (s.approval.clone(), s.questions.clone()))
        };
        self.extras.open_alerts.retain(|id, _| {
            find(next, id).is_some_and(|now| {
                (now.0.is_some() || now.1.is_some()) && Some(now) == find(&self.view, id)
            })
        });
    }

    /// Whether something of `kind` in this session may raise an OS alert.
    pub(in crate::ui) fn alerts(&self, kind: AlertKind, session: &str) -> bool {
        self.settings.notifications
            && !self.settings.alerts_off.contains(&kind)
            && !self.muted(session)
    }

    pub(in crate::ui) fn muted(&self, session: &str) -> bool {
        let muted = self.settings.muted.get(&self.project_scope);
        muted.is_some_and(|ids| ids.contains(session))
    }

    pub(in crate::ui) fn set_muted(&mut self, session: &str, on: bool, cx: &mut Context<Self>) {
        let scope = self.project_scope.clone();
        let muted = self.settings.muted.entry(scope).or_default();
        if on {
            muted.insert(session.to_owned());
        } else {
            muted.remove(session);
        }
        self.save_settings(cx);
        cx.notify();
    }

    /// OS notifications for sessions that newly need the user, while this
    /// window is in the background.
    fn alert_attention(&mut self, next: &View, cx: &mut Context<Self>) {
        use wks_native::sessions::child_agents::{Delegated, delegated};
        let mut opened = Vec::new();
        let watched = self.chat_window_in_front(cx);
        let alerts: Vec<_> = next
            .sessions
            .roster
            .iter()
            .filter_map(|s| {
                let old = self
                    .view
                    .sessions
                    .roster
                    .iter()
                    .find(|old| old.id == s.id)?;
                // Kept since an earlier run, it says nothing of what is new.
                let host = wks_native::topology::federation::host_of(s.id.as_str());
                if host.is_some_and(|host| self.view.sessions.kept_hosts.contains(host)) {
                    return None;
                }
                let wants = |kind| self.alerts(kind, s.id.as_str());
                let (kind, title) = attention_transition(old, s, wants)?;
                // It is in front of the user, in a window of its own.
                if watched.as_deref() == Some(s.id.as_str()) {
                    return None;
                }
                // A child's result goes to its parent, and a turn that only
                // handed work to agents is not done: neither waits on you.
                let unfinished = s
                    .last_turn
                    .as_ref()
                    .filter(|turn| turn.outcome.fell_short() && old.last_turn.is_none())
                    .filter(|_| kind == AlertKind::Problems);
                if (title == wks_native::sessions::session::WORK_COMPLETED || unfinished.is_some())
                    && (!s.parent_session_id.as_str().is_empty()
                        || delegated(s, &next.sessions.roster) == Some(Delegated::Agents))
                {
                    return None;
                }
                let request = kind == AlertKind::Requests
                    && ((s.approval.is_some() && s.approval != old.approval)
                        || (s.questions.is_some() && s.questions != old.questions));
                let name = self.session_title(s);
                let (body, settled) = if request {
                    let (open, settled) = async_channel::bounded(1);
                    opened.push((s.id.to_string(), open));
                    let body = match wanted(s) {
                        Some(wanted) => format!("{name}\n{wanted}"),
                        None => name,
                    };
                    (body, Some(settled))
                } else {
                    let why = unfinished.and_then(|turn| turn.reason.as_deref());
                    let body = match why {
                        Some(why) => format!("{name}\n{}", one_line(why)),
                        None => name,
                    };
                    (body, None)
                };
                Some(Alert {
                    title: title.to_owned(),
                    body,
                    opens: AlertTarget::Session(s.id.to_string()),
                    settled,
                    sound: self.settings.alert_sound,
                })
            })
            .collect();
        self.extras.open_alerts.extend(opened);
        if !alerts.is_empty() {
            post_attention_alerts(alerts, self.extras.alert_clicks.clone(), cx);
        }
    }

    /// A clicked alert: bring this window forward on what it is about.
    pub(in crate::ui) fn open_alert(
        &mut self,
        target: AlertTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            AlertTarget::Session(id) => self.open_alerted_session(id, window, cx),
            AlertTarget::Browser(id) => self.open_alerted_browser(id, window, cx),
            AlertTarget::Jobs => {
                window.activate_window();
                if self.requested_session.is_none() {
                    self.open_feature(Screen::Jobs, window, cx);
                }
            }
        }
    }

    /// Bring this window forward on a session. A window
    /// pinned to another session only comes forward.
    pub(in crate::ui) fn open_alerted_session(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.raise_chat_window(&id, cx) {
            return;
        }
        window.activate_window();
        if self
            .requested_session
            .as_ref()
            .is_some_and(|pinned| pinned != &id)
            || !self.view.sessions.roster.iter().any(|s| s.id == id)
        {
            return;
        }
        self.project_filter = None;
        self.triage.mark = None;
        self.show_screen(Screen::Conversation, window, cx);
        self.go_to_session(id.into(), window, cx);
    }
    /// The request's loading or error line, toned; empty when settled.
    pub(in crate::ui) fn feature_message(&self, key: &str) -> Div {
        let p = self.palette();
        match self.view.status(key) {
            Some(s) if s.loading => chrome::notice_line("Loading…", chrome::Tone::Loading, p),
            Some(s) => match s.error.filter(|e| !e.is_empty()) {
                Some(error) => chrome::notice_line(error.to_owned(), chrome::Tone::Error, p),
                None => div(),
            },
            None => div(),
        }
    }

    pub(in crate::ui) fn render_feature(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let short = window.viewport_size().height < px(620.);
        let session_name = self.selected_session().map(|s| self.session_title(s));
        let handoff_title = self.handoff_title();
        let (title, description): (&str, Option<SharedString>) = match self.screen {
            Screen::Recent => (
                "Session history",
                Some("Every session this connection knows about, including ended ones.".into()),
            ),
            Screen::Jobs => ("Jobs", Some(self.jobs_description().into())),
            Screen::Hosts => ("Hosts", Some(hosts::HOSTS_DESCRIPTION.into())),
            Screen::Servers => ("Running servers", Some(servers::DESCRIPTION.into())),
            Screen::History => ("Conversation history", Some(HISTORY_DESCRIPTION.into())),
            // The session itself is the hero; its facts follow underneath.
            Screen::Session => (session_name.as_deref().unwrap_or("Session details"), None),
            Screen::Setup => (
                "Provider setup",
                Some("Connect your providers on the machine running this workspace.".into()),
            ),
            Screen::Handoff => (handoff_title.as_str(), Some(HANDOFF_DESCRIPTION.into())),
            Screen::PullRequest => ("Pull request", Some(pull_request::DESCRIPTION.into())),
            Screen::PullRequests => ("Pull requests", Some(pr_inbox::DESCRIPTION.into())),
            Screen::Tickets => ("Tickets", Some(tickets::DESCRIPTION.into())),
            Screen::Model => ("Model, effort and access", Some(MODEL_DESCRIPTION.into())),
            _ => ("", None),
        };
        let trailing = match self.screen {
            Screen::Recent => Some(
                self.quiet_button(
                    "history-refresh",
                    "Refresh",
                    IconName::Redo,
                    self.view.shell.connected,
                )
                .when(self.view.shell.connected, |d| {
                    d.on_click(
                        cx.listener(|this, _, _, cx| this.request(SessionsRequest::Recent, cx)),
                    )
                })
                .into_any_element(),
            ),
            Screen::Jobs => Some(
                self.quiet_button(
                    "jobs-refresh",
                    "Refresh",
                    IconName::Redo,
                    self.view.shell.connected,
                )
                .when(self.view.shell.connected, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| {
                        this.request(FleetRequest::Jobs, cx);
                        this.request(FleetRequest::JobRuns, cx);
                    }))
                })
                .into_any_element(),
            ),
            Screen::Hosts => Some(
                self.quiet_button(
                    "hosts-refresh",
                    "Refresh",
                    IconName::Redo,
                    self.view.shell.connected,
                )
                .debug_selector(|| "hosts-refresh".into())
                .when(self.view.shell.connected, |d| {
                    d.on_click(
                        cx.listener(|this, _, _, cx| this.request(TopologyRequest::Hosts, cx)),
                    )
                })
                .into_any_element(),
            ),
            Screen::Setup => {
                let can_check = self.view.shell.connected && !self.view.loading("setup");
                Some(
                    self.quiet_button("setup-refresh", "Recheck", IconName::Redo, can_check)
                        .debug_selector(|| "setup-refresh".into())
                        .when(can_check, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| {
                                let provider = this.provider.clone();
                                this.request(
                                    LaunchRequest::Setup {
                                        provider,
                                        check: false,
                                    },
                                    cx,
                                )
                            }))
                        })
                        .into_any_element(),
                )
            }
            Screen::Session => self
                .selected_session()
                .map(|s| self.session_status_pill(s).into_any_element()),
            Screen::Handoff => self.handoff_continue(cx).map(IntoElement::into_any_element),
            Screen::PullRequests => self.pull_requests_refresh(cx),
            Screen::Tickets => self.tickets_refresh(cx),
            _ => None,
        };
        let body = match self.screen {
            Screen::Jobs => self.render_jobs(cx),
            Screen::Hosts => self.render_hosts(cx),
            Screen::Servers => self.render_servers(cx),
            Screen::History => self.render_history(cx),
            Screen::Session => self.render_session(window.viewport_size().width < px(900.), cx),
            Screen::Setup => self.render_setup(cx),
            Screen::Model => self.render_model(cx),
            Screen::Handoff => self.render_handoff(cx),
            Screen::PullRequest => self.render_pull_request(window, cx),
            Screen::PullRequests => self.render_pull_requests(window, cx),
            Screen::Tickets => self.render_tickets(window, cx),
            _ => div(),
        };
        let back = self
            .quiet_button(
                "feature-back",
                if self.extras.return_launch {
                    "Back to new session"
                } else {
                    "Back to chat"
                },
                IconName::ArrowLeft,
                true,
            )
            .debug_selector(|| "feature-back".into())
            .on_click(cx.listener(|this, _, window, cx| this.back_from_feature(window, cx)));
        let notice = (!self.extras.notice.is_empty()).then(|| {
            let tone = chrome::notice_tone(&self.extras.notice);
            chrome::notice_line(self.extras.notice.clone(), tone, p)
                .debug_selector(|| "feature-notice".into())
        });
        let header = self.page_header(
            Some(back),
            (self.screen == Screen::Session && session_name.is_some()).then_some("SESSION DETAILS"),
            title.to_owned(),
            description,
            trailing,
            short,
        );
        let header = match self.selected_session() {
            Some(s) if self.screen == Screen::Session => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(header)
                .child(self.session_summary_line(s)),
            _ => header,
        };
        if self.screen == Screen::Recent {
            // Its rows are the page's own children, so the keyboard cursor
            // can scroll one into view.
            let mut items = vec![header.pb_2().into_any_element()];
            items.extend(notice.map(|n| n.mb_2().into_any_element()));
            items.extend(self.render_recent(cx));
            return self.page_list(
                "feature-view",
                CHAT_WIDTH,
                short,
                &self.extras.recent.scroll,
                items,
            );
        }
        self.page_view(
            "feature-view",
            CHAT_WIDTH,
            short,
            div()
                .flex()
                .flex_col()
                .gap_5()
                .child(header)
                .children(notice)
                .child(body),
        )
    }
    pub(in crate::ui) fn resume_session(
        &mut self,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asked = session.clone();
        if self.ask_window(window, cx, move |this, window, cx| {
            this.resume_session(&asked, window, cx)
        }) {
            return;
        }
        if self.requested_session.is_some() {
            return;
        }
        if !session.provider.resumable() {
            self.extras.notice = "This provider cannot be resumed by the native client yet.".into();
            cx.notify();
            return;
        }
        self.show_new_session(window, cx);
        self.drop_ticket_start(window, cx);
        self.drop_review_start(window, cx);
        self.extras.resume = Some(session.id.to_string());
        if session.provider == Provider::Acp {
            // The hub relaunches the agent the session recorded.
            self.choose_acp_agent(session.acp_agent.clone(), window, cx);
        } else {
            self.choose_provider(wks_native::launch::handoff::same(session), window, cx);
        }
        self.seed_project(session.cwd.as_str(), cx);
        self.label.update(cx, |input, cx| {
            input.set_value(session.title().to_owned(), window, cx)
        });
        self.model_choice = if session.model.is_empty() {
            String::new()
        } else {
            "__custom".into()
        };
        self.model.update(cx, |input, cx| {
            input.set_value(session.model.clone(), window, cx)
        });
        self.model_picker.update(cx, |picker, cx| {
            picker.set_selected_value(&self.model_choice, window, cx)
        });
        self.context_window = session.context_window;
        // More than asking is picked again; less is kept.
        self.extras.resume_access = wks_native::launch::handoff::sandboxed(session);
        self.permission = self
            .extras
            .resume_access
            .map_or(Permission::Ask, Into::into);
        self.load_models(true, cx);
    }
    /// The hub's answer to this window's rename: a refusal says, in one
    /// message, that the name is saved here only, replacing "Name saved".
    pub(in crate::ui) fn note_rename_receipts(&mut self, cx: &mut Context<Self>) {
        let Some(sent) = self.extras.rename_sent.clone() else {
            return;
        };
        let answer = self
            .receipts
            .fresh
            .iter()
            .rfind(|r| matches!(r.action, Action::Rename(_)) && r.session.as_str() == sent);
        if let Some(receipt) = answer {
            if let Some(error) = &receipt.error {
                self.extras.notice = error.clone();
                cx.notify();
            }
            self.extras.rename_sent = None;
        }
    }

    /// A name this device saved that the hub now holds too is the hub's:
    /// kept here as well, it would hide a rename made on another client.
    pub(in crate::ui) fn drop_shared_names(&mut self, cx: &mut Context<Self>) {
        if !self.view.shell.connected {
            return;
        }
        let Some(names) = self.settings.names.get_mut(&self.project_scope) else {
            return;
        };
        let before = names.len();
        for session in self.view.sessions.roster.iter() {
            if names
                .get(session.id.as_str())
                .is_some_and(|name| *name == session.label)
            {
                names.remove(session.id.as_str());
            }
        }
        if names.len() != before {
            self.save_settings(cx);
        }
    }

    /// Save the Session details name: on the hub, for every client, and here
    /// until it has it. Empty forgets a name only this device has.
    pub(in crate::ui) fn save_session_name(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.view.sessions.selected.clone() else {
            return;
        };
        let name = self.extras.name.read(cx).value().trim().to_owned();
        if name.chars().count() > 200 {
            self.extras.notice = "Use a name of at most 200 characters.".into();
        } else {
            let names = self
                .settings
                .names
                .entry(self.project_scope.clone())
                .or_default();
            if name.is_empty() {
                if names.remove(id.as_str()).is_none() {
                    self.extras.notice = "Type a name to save.".into();
                    cx.notify();
                    return;
                }
            } else {
                names.insert(id.to_string(), name.clone());
            }
            self.save_settings(cx);
            self.extras.notice = "Name saved".into();
            // The hub's own name too (every client, and a Codex thread),
            // where the hub offers it; the device's own goes once it is there.
            if !name.is_empty()
                && self.view.shell.connected
                && self.view.may_call(methods::SESSIONS_RENAME)
                && self.selected_session().is_some_and(|s| s.label != name)
            {
                self.act(Action::Rename(name), cx);
                self.extras.rename_sent = Some(id.to_string());
            }
        }
        cx.notify();
    }

    /// The session's status as a tinted pill, beside its name in the header.
    fn session_status_pill(&self, s: &Session) -> Div {
        let p = self.palette();
        let (status, color) = if self.view.shell.connected {
            self.status_of(s, p)
        } else {
            ("Offline", p.muted)
        };
        div()
            .debug_selector(|| "session-status".into())
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(10.))
            .py_1()
            .rounded_full()
            .bg(gpui::Hsla::from(rgb(color)).opacity(0.12))
            .text_size(px(chrome::scale::META))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(color))
            .child(status_dot(color))
            .child(status.to_owned())
    }

    /// Under the session's name: its agent, effort and project at a glance.
    fn session_summary_line(&self, s: &Session) -> Div {
        let p = self.palette();
        let sep = || div().text_color(rgb(p.disabled)).child("·");
        let effort = (!s.effort.is_empty())
            .then(|| format!("{} effort", wks_native::launch::effort_label(&s.effort)));
        div()
            .debug_selector(|| "session-summary".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .min_w_0()
            .text_size(px(chrome::scale::META))
            .text_color(rgb(p.muted))
            .child(chrome::model_badge(s, p, 12.).font_weight(FontWeight::MEDIUM))
            .when_some(effort, |d, effort| d.child(sep()).child(effort))
            .when_some(s.context_window, |d, tokens| {
                d.child(sep())
                    .child(format!("{} context", super::launch::context_label(tokens)))
            })
            .child(sep())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(Icon::new(IconName::Folder).size(px(icon_size::SM)))
                    .child(div().truncate().child(self.session_project_name(s))),
            )
    }

    /// `narrow`: labels sit above their values instead of in a column.
    fn render_session(&self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let Some(s) = self.selected_session() else {
            return empty_note("Select a session in the sidebar first.", p);
        };
        let id = s.id.clone();
        let archive = id.clone();
        let end = id.clone();
        let resume = s.clone();
        let busy = self.view.shell.busy || !self.view.shell.connected;
        let archived = self.archived(s.id.as_str());
        let muted = self.muted(s.id.as_str());
        let mute = id.clone();
        let confirming = self.extras.confirm_end.as_ref() == Some(&s.id);
        // One rhythm for every fact: a fixed label column, the value, and an
        // optional action at the row's end. Rows share a height and divider.
        let fact = |label: &'static str, value: AnyElement, action: Option<AnyElement>| {
            let value = div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(chrome::scale::BODY))
                        .child(value),
                )
                .children(action.map(|a| div().flex_shrink_0().child(a)));
            div()
                .flex()
                .min_w_0()
                .min_h(px(44.))
                .border_t_1()
                .border_color(rgb(p.border))
                .map(|d| {
                    if narrow {
                        d.flex_col().gap_1().py_2()
                    } else {
                        d.items_center().gap_4().py_1()
                    }
                })
                .child(
                    div()
                        .when(!narrow, |d| d.w(px(112.)).h(px(32.)).flex().items_center())
                        .flex_shrink_0()
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.muted))
                        .child(label),
                )
                .child(value.when(narrow, |d| d.w_full()))
        };
        let name = fact(
            "Name",
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pb_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.extras.name)),
                        )
                        .child(
                            self.button("save-session-name", "Save", true)
                                .debug_selector(|| "save-session-name".into())
                                .flex_shrink_0()
                                .py(px(6.))
                                .on_click(cx.listener(|this, _, _, cx| this.save_session_name(cx))),
                        ),
                )
                .child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(NAME_DESCRIPTION),
                )
                .into_any_element(),
            None,
        )
        // The first row needs no divider under the card's heading, and its
        // label lines up with the field rather than the field and its hint.
        .border_t_0()
        .items_start()
        .when(!narrow, |d| d.pt_2());
        let model_enabled = self.supported_session() && self.view.shell.connected;
        let agent_detail = [
            (!s.effort.is_empty())
                .then(|| format!("{} effort", wks_native::launch::effort_label(&s.effort))),
            s.context_window
                .map(|t| format!("{} context", super::launch::context_label(t))),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let details = chrome::card(p)
            .debug_selector(|| "session-details-card".into())
            .px_4()
            .pt_4()
            .pb_1()
            .flex()
            .flex_col()
            .child(card_heading("Details", None, p).pb_2())
            .child(name)
            .child(fact(
                "Provider",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(chrome::model_badge(s, p, 12.).flex_shrink_0())
                    .when(!agent_detail.is_empty(), |d| {
                        d.child(
                            div()
                                .truncate()
                                .text_size(px(chrome::scale::META))
                                .text_color(rgb(p.muted))
                                .child(agent_detail.clone()),
                        )
                    })
                    .into_any_element(),
                model_enabled.then(|| {
                    self.quiet_button("session-change-model", "Change…", IconName::Settings, true)
                        .debug_selector(|| "session-change-model".into())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_feature(Screen::Model, window, cx)
                        }))
                        .into_any_element()
                }),
            ))
            .child(fact(
                "Folder",
                div()
                    .truncate()
                    .font_family(mono_font())
                    .text_size(px(chrome::scale::META))
                    .child(s.cwd.to_string())
                    .into_any_element(),
                None,
            ))
            .when(
                self.view.may_call(methods::PR_THREADS)
                    || self.view.may_call(methods::PR_FOR_BRANCH),
                |d| {
                    let linked = s.pull_request.is_some();
                    let text = match &s.pull_request {
                        Some(link) => format!(
                            "{} {}{}",
                            link.provider_label(),
                            link.short(),
                            if link.title.is_empty() {
                                String::new()
                            } else {
                                format!(" · {}", link.title)
                            }
                        ),
                        None => "Not linked".to_owned(),
                    };
                    d.child(fact(
                        "Pull request",
                        div()
                            .truncate()
                            .when(!linked, |d| d.text_color(rgb(p.muted)))
                            .child(text)
                            .into_any_element(),
                        Some(
                            self.quiet_button(
                                "session-pull-request",
                                if linked { "Open" } else { "Link…" },
                                pull_request::icon(),
                                true,
                            )
                            .debug_selector(|| "session-pull-request".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_feature(Screen::PullRequest, window, cx)
                            }))
                            .into_any_element(),
                        ),
                    ))
                },
            );

        // Carry the work on: resume a stopped session, or hand it to a new
        // agent. Resuming is the obvious next step for a stopped session, so
        // it alone is the page's primary action.
        let mut carry_on: Vec<AnyElement> = Vec::new();
        if s.stopped() && s.provider.resumable() {
            carry_on.push(
                self.primary_button("resume-session", "Resume session…", !busy)
                    .debug_selector(|| "resume-session".into())
                    .when(!busy, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.resume_session(&resume, window, cx)
                        }))
                    })
                    .into_any_element(),
            );
        }
        if let Some(target) = wks_native::launch::handoff::target(s)
            .ok()
            .filter(|_| self.view.shell.connected)
        {
            let can = !busy && self.no_work_there(s).is_none();
            carry_on.push(
                self.button(
                    "handoff-session",
                    format!("Continue with {}…", target.label()),
                    can,
                )
                .debug_selector(|| "handoff-session".into())
                .when(can, |d| {
                    d.on_click(cx.listener(|this, _, window, cx| {
                        this.open_feature(Screen::Handoff, window, cx)
                    }))
                })
                .into_any_element(),
            );
        }
        // A same-provider successor from a cheap summary: for a session too
        // long or too cold to resume cheaply.
        if wks_native::launch::handoff::own(s).is_some() && self.view.shell.connected {
            let fresh = s.clone();
            let can = !busy && self.no_work_there(s).is_none();
            carry_on.push(
                self.button("fresh-session", "Start fresh from a summary…", can)
                    .debug_selector(|| "fresh-session".into())
                    .when(can, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.start_summary_handoff(&fresh, window, cx)
                        }))
                    })
                    .into_any_element(),
            );
        }
        let carry_note = if s.stopped() {
            "Resume picks this conversation up again; a handoff starts a new session with a brief of it."
        } else {
            "A handoff starts a new session with a brief of this work; this one keeps running."
        };
        // Managing the row itself: archive (reversible) and end (destructive),
        // each explained on its own line rather than in one footnote.
        let manage_row = |title: &'static str, text: &'static str, control: AnyElement| {
            action_row(title, text, Some(control), p)
        };
        let has_carry_on = !carry_on.is_empty();
        let actions = chrome::card(p)
            .debug_selector(|| "session-actions-card".into())
            .px_4()
            .pt_4()
            .pb_1()
            .flex()
            .flex_col()
            .child(card_heading("Actions", None, p).pb_3())
            .when(has_carry_on, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .pb_3()
                        .child(div().flex().flex_wrap().gap_2().children(carry_on))
                        .child(
                            div()
                                .text_size(px(chrome::scale::META))
                                .text_color(rgb(p.muted))
                                .child(carry_note),
                        ),
                )
            })
            .child(
                manage_row(
                    if archived { "Archived" } else { "Archive" },
                    match (archived, s.stopped()) {
                        (true, _) => "Hidden from the list in every client of this hub.",
                        (false, true) => "Hides it from the list in every client of this hub.",
                        (false, false) => {
                            "Ends its agent and hides it from the list in every client of this hub."
                        }
                    },
                    self.button(
                        "archive-session",
                        if archived {
                            "Restore from archive"
                        } else {
                            "Archive"
                        },
                        true,
                    )
                    .debug_selector(|| "archive-session".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.archive_from_ui(archive.as_str(), window, cx)
                    }))
                    .into_any_element(),
                )
                .when(!has_carry_on, |d| d.border_t_0()),
            )
            .child(manage_row(
                if muted { "Muted" } else { "Alerts" },
                if muted {
                    "This device shows no notifications about it."
                } else {
                    "Muting it stops this device's notifications about it."
                },
                self.button("mute-session", if muted { "Unmute" } else { "Mute" }, true)
                    .debug_selector(|| "mute-session".into())
                    .on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.set_muted(mute.as_str(), !muted, cx)
                        }),
                    )
                    .into_any_element(),
            ))
            .when(!s.stopped(), |d| {
                d.child(manage_row(
                    "End session",
                    "Stops the agent and its current work. You can resume the conversation later.",
                    if confirming {
                        div().into_any_element()
                    } else {
                        self.danger_button("end-session", "End session…", !busy)
                            .debug_selector(|| "end-session".into())
                            .when(!busy, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.extras.confirm_end = Some(end.clone());
                                    cx.notify();
                                }))
                            })
                            .into_any_element()
                    },
                ))
            })
            .when(confirming, |d| {
                d.child(
                    div()
                        .debug_selector(|| "confirm-end-panel".into())
                        .mb_3()
                        .p_3()
                        .rounded(px(p.control_radius))
                        .bg(gpui::Hsla::from(rgb(p.error)).opacity(0.08))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(div().flex_1().min_w(px(220.)).child(chrome::notice_line(
                            END_CONFIRMATION,
                            chrome::Tone::Warning,
                            p,
                        )))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    self.button("cancel-end", "Keep running", true)
                                        .debug_selector(|| "cancel-end".into())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.extras.confirm_end = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    self.danger_button("confirm-end", "End session", !busy)
                                        .debug_selector(|| "confirm-end".into())
                                        .when(!busy, |d| {
                                            d.on_click(cx.listener(|this, _, _, cx| {
                                                this.act(Action::Terminate, cx);
                                                this.extras.confirm_end = None;
                                            }))
                                        }),
                                ),
                        ),
                )
            });
        let notice = self.view.shell.notice.clone();
        let context = self.render_context_card(s, cx);
        let mcp = self.render_mcp_card(s, cx);
        let codex = self.render_codex_card(s, cx);
        let references = self.render_references_card(s, cx);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(!notice.is_empty(), |d| {
                d.child(chrome::notice_line(
                    notice.clone(),
                    chrome::notice_tone(&notice),
                    p,
                ))
            })
            .child(details)
            .child(actions)
            .children(references)
            .children(context)
            .children(codex)
            .children(mcp)
    }
    /// Point the History page's list at `rows` of `history`. A new read of
    /// the same page stays where it was scrolled to.
    fn sync_history_list(
        &mut self,
        history: Option<&Arc<wks_native::conversation::state::HistoryRows>>,
        page: usize,
        rows: usize,
    ) {
        let read = history.map(Arc::downgrade).unwrap_or_default();
        let (held, held_page) = &self.extras.history_listed;
        if held.ptr_eq(&read) && *held_page == page {
            return;
        }
        let list = &self.extras.history_list;
        let top = (*held_page == page).then(|| list.logical_scroll_top());
        list.reset(rows);
        if let Some(top) = top {
            list.scroll_to(top);
        }
        self.extras.history_listed = (read, page);
    }

    fn render_history(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let history = self.view.conversation.history.value.clone();
        let state = history.as_deref();
        let count = state.map_or(0, |s| s.rows.len());
        let pages = count.div_ceil(50).max(1);
        let page = self.extras.history_page.min(pages - 1);
        let start = page * 50;
        let shown = start..count.min(start + 50);
        self.sync_history_list(history.as_ref(), page, shown.len());
        let trimmed = state.is_some_and(|s| s.first_seq > 1);
        let entity = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.feature_message("history"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        self.quiet_button(
                            "older-history",
                            "Previous",
                            IconName::ChevronLeft,
                            page > 0,
                        )
                        .when(page > 0, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| {
                                this.extras.history_page =
                                    this.extras.history_page.saturating_sub(1);
                                cx.notify();
                            }))
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(chrome::scale::META))
                            .text_color(rgb(p.muted))
                            .child(format!("Page {} of {}", page + 1, pages)),
                    )
                    .child(
                        self.quiet_button(
                            "newer-history",
                            "Next",
                            IconName::ChevronRight,
                            page + 1 < pages,
                        )
                        .when(page + 1 < pages, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| {
                                this.extras.history_page += 1;
                                cx.notify();
                            }))
                        }),
                    ),
            )
            .when(trimmed, |d| {
                d.child(chrome::notice_line(HISTORY_TRIMMED, chrome::Tone::Info, p))
            })
            .when(
                count == 0
                    && self
                        .view
                        .conversation
                        .history
                        .status()
                        .is_some_and(|s| !s.loading && s.error.is_none()),
                |d| {
                    d.child(empty_note(
                        "No retained messages are available for this session.",
                        p,
                    ))
                },
            )
            .when(!shown.is_empty(), |d| {
                d.child(
                    // It draws only the messages that show, so it needs a
                    // height of its own; this page scrolls around it.
                    list(self.extras.history_list.clone(), move |ix, window, cx| {
                        let (Some(this), Some(history)) = (entity.upgrade(), history.as_deref())
                        else {
                            return div().into_any_element();
                        };
                        let Some(part) = history.rows.get(start + ix) else {
                            return div().into_any_element();
                        };
                        this.update(cx, |this, cx| {
                            div()
                                .debug_selector(|| format!("history-row-{}", start + ix))
                                .w_full()
                                .when_some(part.part, |d, number| {
                                    d.child(overline(
                                        format!("Long message · part {number} · literal text"),
                                        p,
                                    ))
                                })
                                .child(this.render_message(
                                    &part.row,
                                    "history",
                                    part.part.is_some(),
                                    window,
                                    cx,
                                ))
                                .into_any_element()
                        })
                    })
                    .w_full()
                    .h(px(600.)),
                )
            })
    }
    fn render_setup(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        // Recheck lives in the page header, beside the title it refreshes.
        div()
            .flex()
            .flex_col()
            .gap_4()
            .children(
                wks_native::launch::LAUNCH_PROVIDERS
                    .into_iter()
                    .map(|provider| self.render_setup_card(provider, cx)),
            )
            .child(
                div()
                    .px_1()
                    .child(chrome::notice_line(SETUP_INFO, chrome::Tone::Info, p)),
            )
    }

    /// One provider: whether it is installed, and its connection check.
    fn render_setup_card(&self, provider: Provider, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let slot = &self.view.launch.setup;
        let state = slot.status();
        let busy = state.is_some_and(|s| s.loading);
        let can_check = !busy && self.view.shell.connected;
        let setup = slot.value.as_deref();
        let (title, subtitle, sign_in) = match provider {
            Provider::Claude => ("Claude", "Claude Code", "claude"),
            Provider::Antigravity => ("Antigravity", "Antigravity CLI", "agy"),
            _ => ("Codex", "Codex CLI", "codex login"),
        };
        let found = setup.and_then(|setup| setup.found(provider.as_str()));
        let current = state.is_some_and(|s| {
            matches!(s.request, LaunchRequest::Setup { provider: checked, .. } if *checked == provider)
        });
        let checking = busy && current;
        let status = if current && !busy {
            setup
                .and_then(|setup| setup.readiness.as_deref())
                .unwrap_or("unchecked")
        } else {
            "unchecked"
        };
        let color = match status {
            "responding" | "signed-in" => p.success,
            "unchecked" | "unsupported" => p.muted,
            _ => p.warning,
        };
        let description = if checking {
            "Checking this provider…"
        } else {
            match status {
                "responding" => "Ready · the agent responded",
                "signed-in" => "Signed in",
                "unauthenticated" => "Sign-in required",
                "limited" => "Account limit reached",
                "timeout" => "The connection check timed out",
                "network-error" => "Network unavailable",
                "unchecked" => "Connection not verified",
                "unsupported" => "Connection check unavailable on this host",
                _ => "Connection check failed",
            }
        };
        let installed = if found == Some(true) {
            p.success
        } else if found == Some(false) {
            p.warning
        } else {
            p.muted
        };
        let identity = div()
            .flex()
            .items_center()
            .gap_3()
            .child(chrome::provider_mark(&provider, 40., p))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(chrome::scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .debug_selector({
                        let provider = provider.clone();
                        move || format!("setup-installed-{provider}")
                    })
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .py_1()
                    .rounded_full()
                    .bg(gpui::Hsla::from(rgb(installed)).opacity(0.12))
                    .text_size(px(chrome::scale::CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(installed))
                    .child(status_dot(installed))
                    .child(match found {
                        Some(true) => "Installed",
                        Some(false) => "Not found",
                        None => "Not checked",
                    }),
            );
        let instructions = match (found, setup.and_then(|s| s.install(provider.as_str()))) {
            (Some(false), Some(install)) => self.setup_install(&provider, install, cx),
            (Some(false), None) => setup_note(&format!("Install {subtitle}, then check again."), p),
            _ if status == "unauthenticated" => self.setup_sign_in(&provider, sign_in, cx),
            _ => setup_note("", p),
        };
        let check = div()
            .pt_3()
            .border_t_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(chrome::scale::META))
                    .text_color(rgb(color))
                    .child(if checking {
                        brand_spinner(12., p)
                    } else {
                        status_dot(color)
                    })
                    .child(description),
            )
            .child(
                self.button(
                    match provider {
                        Provider::Claude => "setup-claude",
                        Provider::Antigravity => "setup-antigravity",
                        _ => "setup-codex",
                    },
                    if checking {
                        "Checking…"
                    } else {
                        "Check connection"
                    },
                    can_check,
                )
                .when(can_check, |d| {
                    let provider = provider.clone();
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.request(
                            LaunchRequest::Setup {
                                provider: provider.clone(),
                                check: true,
                            },
                            cx,
                        )
                    }))
                }),
            );
        chrome::card(p)
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(identity)
                    .child(instructions),
            )
            .child(check)
            .when(current && !busy, |d| {
                d.when_some(state.and_then(|s| s.error), |d, error| {
                    d.child(chrome::notice_line(
                        error.to_owned(),
                        chrome::Tone::Error,
                        p,
                    ))
                })
                .when_some(
                    setup.and_then(|s| s.readiness_error.as_deref()),
                    |d, error| {
                        d.child(chrome::notice_line(
                            error.to_owned(),
                            chrome::Tone::Warning,
                            p,
                        ))
                    },
                )
            })
    }

    /// The vendor's install command: copy it, read about it, or run it here.
    fn setup_install(
        &self,
        provider: &Provider,
        install: &wks_native::launch::state::Install,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let id = |what: &str| format!("setup-{what}-{provider}");
        let run = self.sign_in_available();
        let step = wks_native::sessions::terminal::SetupStep::Install;
        div()
            .pl(px(52.))
            .flex()
            .flex_col()
            .gap_2()
            .child(setup_command(&install.command, id("command"), p))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        self.button(id("run"), "Run in terminal", run)
                            .debug_selector({
                                let id = id("run");
                                move || id
                            })
                            .when(run, |d| {
                                let provider = provider.clone();
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_setup_terminal(step, &provider, window, cx)
                                }))
                            }),
                    )
                    .child(
                        self.quiet_button(id("copy"), "Copy", IconName::Copy, true)
                            .debug_selector({
                                let id = id("copy");
                                move || id
                            })
                            .on_click({
                                let command = install.command.clone();
                                cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        command.clone(),
                                    ));
                                    this.extras.notice = "Install command copied".into();
                                    cx.notify();
                                })
                            }),
                    )
                    .when(!install.url.is_empty(), |d| {
                        let url = install.url.clone();
                        d.child(
                            self.quiet_button(
                                id("page"),
                                "Install guide",
                                IconName::ExternalLink,
                                true,
                            )
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    }),
            )
    }

    /// The check says the CLI is not signed in: do it here, or say how.
    fn setup_sign_in(&self, provider: &Provider, command: &str, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let run = self.sign_in_available();
        let step = wks_native::sessions::terminal::SetupStep::SignIn;
        let id = format!("setup-sign-in-{provider}");
        div()
            .pl(px(52.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                self.button(id.clone(), "Sign in", run)
                    .debug_selector(move || id)
                    .when(run, |d| {
                        let provider = provider.clone();
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.open_setup_terminal(step, &provider, window, cx)
                        }))
                    }),
            )
            .child(
                div()
                    .text_size(px(chrome::scale::META))
                    .text_color(rgb(p.muted))
                    .child("Runs in a terminal window:"),
            )
            .child(setup_command(
                command,
                format!("setup-command-{provider}"),
                p,
            ))
    }

    fn render_model(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        if !self.supported_session() {
            return empty_note(
                "Model switching is available for Claude, Codex, and Antigravity sessions.",
                p,
            );
        }
        let busy = self.view.shell.busy || !self.view.shell.connected;
        let notice = self.view.shell.notice.clone();
        // Same label treatment as the context window's, so the second row's
        // controls line up.
        let label = |text: &'static str| projects::section_label(text, p);
        let effort = div()
            .w(px(220.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(label("Effort"))
            .child(
                div()
                    .debug_selector(|| "launch-effort-picker".into())
                    .child(Select::new(&self.effort_picker).disabled(busy)),
            );
        // A model with a single context window offers no choice: say which
        // it is rather than draw a one-option switch.
        let only_window = self
            .catalog_models
            .iter()
            .find(|m| m.id == self.model_choice)
            .and_then(|m| match m.windows.as_slice() {
                [only] => Some(*only),
                _ => None,
            })
            .filter(|only| self.context_window == Some(*only));
        let context = match only_window {
            Some(tokens) => div()
                .debug_selector(|| "model-context-fixed".into())
                .flex()
                .flex_col()
                .gap_2()
                .child(label("Context window"))
                .child(
                    div()
                        .h(px(32.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(chrome::scale::BODY))
                        .child(format!("{} tokens", super::launch::context_label(tokens)))
                        .child(
                            div()
                                .text_size(px(chrome::scale::META))
                                .text_color(rgb(p.muted))
                                .child("· the only window this model offers"),
                        ),
                ),
            None => self.render_context_choice(busy, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(!notice.is_empty(), |d| {
                d.child(chrome::notice_line(
                    notice.clone(),
                    chrome::notice_tone(&notice),
                    p,
                ))
            })
            .child(
                chrome::card(p)
                    .debug_selector(|| "model-card".into())
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_4()
                    // The model (its Refresh belongs to its catalog, so it
                    // sits on the model's own label row), then the settings
                    // that ride with it side by side.
                    .child(self.render_model_select(busy, false, cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .gap_x_6()
                            .gap_y_4()
                            .child(effort)
                            .child(div().min_w(px(180.)).child(context)),
                    )
                    .child(
                        div()
                            .pt_3()
                            .border_t_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(chrome::scale::META))
                                    .text_color(rgb(p.muted))
                                    .child(MODEL_APPLY_NOTE),
                            )
                            .child(
                                self.primary_button("apply-model", "Apply", !busy)
                                    .debug_selector(|| "apply-model".into())
                                    .flex_shrink_0()
                                    .when(!busy, |d| {
                                        d.on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.apply_model_change(cx)
                                            }),
                                        )
                                    }),
                            ),
                    ),
            )
            .child(self.render_live_access(busy, cx))
    }

    /// The running session's access mode, switched live on one click: the
    /// daemon drives and verifies it, and refuses (with its reason) what can
    /// only be chosen at launch, such as Claude full access for a session
    /// started with approvals on.
    fn render_live_access(&self, busy: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let Some(session) = self.selected_session() else {
            return div();
        };
        let provider = session.provider.clone();
        let current = Permission::from_wire(&provider, session.access_mode());
        let switching = self.view.shell.busy && self.extras.access_switching;
        // One segmented control, the current mode chosen. The chosen mode is
        // not clickable, so it is never sent again.
        let choices = div()
            .debug_selector(|| "live-access".into())
            .flex()
            .flex_wrap()
            .gap_1()
            .p(px(3.))
            .rounded(px(radius::SEGMENTED_GROUP))
            .bg(rgb(p.base))
            .border_1()
            .border_color(rgb(p.border))
            .children(
                Permission::choices(&provider)
                    .iter()
                    .copied()
                    .map(|permission| {
                        let id = SharedString::from(format!("live-access-{}", permission.label()));
                        let active = current == Some(permission);
                        let enabled = !busy && !active;
                        let provider = provider.clone();
                        chrome::interactive_control(div().id(id.clone()), p, enabled)
                            .debug_selector(move || id.to_string())
                            .h(px(28.))
                            .px_3()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .text_size(px(chrome::scale::META))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(match (active, busy) {
                                (true, _) if permission == Permission::FullAccess => p.warning,
                                (true, _) => p.text,
                                (false, true) => p.disabled,
                                (false, false) => p.muted,
                            }))
                            .when(active, |d| d.bg(rgb(p.selected)))
                            .child(permission.label())
                            .when(enabled, |d| {
                                d.hover(move |s| s.text_color(rgb(p.text)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let Ok(mode) = permission.wire(&provider) else {
                                            return;
                                        };
                                        this.extras.access_switching = true;
                                        this.act(
                                            Action::SetPermission {
                                                mode: mode.to_owned(),
                                                label: permission.label().to_owned(),
                                            },
                                            cx,
                                        );
                                    }))
                            })
                    }),
            );
        let (status, tone) = match (switching, current) {
            (true, _) => ("Switching…".to_owned(), chrome::Tone::Loading),
            (false, Some(current)) => (
                format!(
                    "{} {}",
                    current.description(),
                    if provider == Provider::Codex {
                        "Changes apply from the next turn; nothing restarts."
                    } else {
                        "Changes apply at once; nothing restarts."
                    }
                ),
                if current == Permission::FullAccess {
                    chrome::Tone::Warning
                } else {
                    chrome::Tone::Info
                },
            ),
            (false, None) if session.permission_mode.is_empty() => (
                "The provider has not reported this session’s mode yet. Choosing one sets it."
                    .to_owned(),
                chrome::Tone::Info,
            ),
            (false, None) => (
                format!(
                    "Running in “{}”, which this client does not offer.",
                    session.permission_mode
                ),
                chrome::Tone::Warning,
            ),
        };
        chrome::card(p)
            .debug_selector(|| "access-card".into())
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .child(projects::section_label("Access", p)),
            )
            .child(div().flex().child(choices))
            .child(div().pt_1().child(chrome::notice_line(status, tone, p)))
            // Codex plan mode rides beside approvals (`collaborationMode`),
            // offered only once the session reports it is available.
            .when(session.plan_mode_available(), |d| {
                let plan = session.in_plan_mode();
                // Leaving plan mode names the level to go on at: its own.
                let posture = current
                    .unwrap_or(Permission::Ask)
                    .wire(&session.provider)
                    .unwrap_or("ask")
                    .to_owned();
                let enabled = !busy;
                d.child(
                    action_row(
                        "Plan mode",
                        if plan {
                            "Codex plans before it acts in its next turns; approvals stay as set above."
                        } else {
                            "Codex can plan before it acts in its next turns, keeping the approvals above."
                        },
                        Some(
                            self.button(
                                "live-plan-mode",
                                if plan { "Leave plan mode" } else { "Plan mode" },
                                enabled,
                            )
                            .debug_selector(|| "live-plan-mode".into())
                            .when(plan, |d| d.bg(rgb(p.selected)).text_color(rgb(p.accent)))
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.act(
                                        Action::SetPlanMode {
                                            plan: !plan,
                                            posture: posture.clone(),
                                        },
                                        cx,
                                    )
                                }))
                            })
                            .into_any_element(),
                        ),
                        p,
                    )
                    .mt_2()
                    .pb_0(),
                )
            })
    }
    /// Send exactly what changed on Change model: the model (with its context
    /// window), the effort, or both in that order. An unchanged form sends
    /// nothing, and a model the user did not pick is never substituted.
    pub(in crate::ui) fn apply_model_change(&mut self, cx: &mut Context<Self>) {
        let model = if self.model_choice == "__custom" {
            self.model.read(cx).value().trim().to_owned()
        } else {
            self.model_choice.clone()
        };
        let (base_model, base_window, base_effort) =
            self.extras.model_base.clone().unwrap_or_default();
        let model_changed =
            !model.is_empty() && (model != base_model || self.context_window != base_window);
        let effort_changed = !self.effort.is_empty() && self.effort != base_effort;
        if model.is_empty() && !effort_changed {
            self.extras.notice = "Choose a model or enter its exact ID.".into();
            cx.notify();
            return;
        }
        let action = match (model_changed, effort_changed) {
            (true, effort) => Action::SetModel {
                model,
                context_window: self.context_window,
                effort: effort.then(|| self.effort.clone()),
            },
            (false, true) => Action::SetEffort(self.effort.clone()),
            (false, false) => {
                self.extras.notice = "The session already uses this model and effort.".into();
                cx.notify();
                return;
            }
        };
        self.act(action, cx);
    }
    /// Move the Change model baseline to what the hub accepted, so a repeated
    /// Apply does not resend it; a refused change leaves it as it was.
    pub(in crate::ui) fn note_model_receipt(
        &mut self,
        receipt: &wks_native::controller::ActionReceipt,
    ) {
        if matches!(receipt.action, Action::SetPermission { .. }) {
            self.extras.access_switching = false;
        }
        if self.view.sessions.selected.as_ref() != Some(&receipt.session) {
            return;
        }
        let Some(base) = &mut self.extras.model_base else {
            return;
        };
        let model_applied = receipt.error.is_none()
            || receipt
                .error
                .as_deref()
                .is_some_and(|e| e.contains("model change was accepted"));
        match &receipt.action {
            Action::SetModel {
                model,
                context_window,
                effort,
            } => {
                if model_applied {
                    base.0 = model.clone();
                    base.1 = *context_window;
                }
                if receipt.error.is_none()
                    && let Some(effort) = effort
                {
                    base.2 = effort.clone();
                }
            }
            Action::SetEffort(effort) if receipt.error.is_none() => base.2 = effort.clone(),
            _ => {}
        }
    }
}

/// Muted explanatory line for an empty list or a missing selection.
pub(in crate::ui) fn empty_note(text: &'static str, p: Palette) -> Div {
    div()
        .py_6()
        .text_center()
        .text_size(px(chrome::scale::META))
        .text_color(rgb(p.muted))
        .child(text)
}

/// One divided row of a page card: a title with its explanation, and the
/// control that acts on it at the row's end (Session details' actions and
/// tools). The caller drops the divider on a card's first row.
pub(in crate::ui) fn action_row(
    title: &'static str,
    text: impl Into<SharedString>,
    control: Option<AnyElement>,
    p: Palette,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_4()
        .min_w_0()
        .py_3()
        .border_t_1()
        .border_color(rgb(p.border))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(chrome::scale::BODY))
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.muted))
                        .child(text.into()),
                ),
        )
        .children(control.map(|c| div().flex_shrink_0().child(c)))
}

/// Heading and optional description at the top of a page card.
pub(in crate::ui) fn card_heading(
    title: &'static str,
    description: Option<&'static str>,
    p: Palette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(chrome::scale::HEADING))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(description.map(|text| {
            div()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child(text)
        }))
}

/// A provider card's one line of advice; nothing when there is none.
fn setup_note(text: &str, p: Palette) -> Div {
    div().when(!text.is_empty(), |d| {
        d.pl(px(52.))
            .text_size(px(chrome::scale::META))
            .text_color(rgb(p.muted))
            .child(text.to_owned())
    })
}

/// A terminal command, set apart from the words around it.
fn setup_command(command: &str, selector: String, p: Palette) -> Div {
    div()
        .debug_selector(move || selector)
        .max_w_full()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(radius::TAG))
        .bg(chrome::tonal(p, alpha::REST))
        .font_family(mono_font())
        .text_size(px(chrome::scale::CAPTION))
        .text_color(rgb(p.text))
        .child(command.to_owned())
}
