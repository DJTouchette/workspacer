use super::*;
use crate::ui::workspace::projects;
use wks_native::kernel::{SessionId, sidebar::mark::Mark};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Screen {
    Conversation,
    Projects,
    Settings,
    /// The live design-system gallery (tokens and components).
    DesignSystem,
    Recent,
    /// The hub's scheduled jobs: read and approve, never author.
    Jobs,
    /// Every host's resources and work queue (this hub and its peers).
    Hosts,
    /// The ports programs of the sessions and terminals listen on.
    Servers,
    Changes,
    History,
    Session,
    Setup,
    Model,
    /// Continue the open session with the other provider.
    Handoff,
    /// The session's linked pull request and its review threads.
    PullRequest,
    /// The pull requests to review and the user's own, and one of them.
    PullRequests,
    /// The issue tracker's tickets assigned to the user, and one ticket.
    Tickets,
}

/// What a dialog leaves of the window's keys: Escape and its own Tab.
fn dialog_keys(shell: Div, cx: &mut Context<Workspace>) -> Div {
    shell
        .on_action(cx.listener(|this, _: &NormalMode, window, cx| this.normal_mode(window, cx)))
        .on_action(cx.listener(|this, _: &DialogTab, window, cx| this.dialog_tab(true, window, cx)))
        .on_action(
            cx.listener(|this, _: &DialogTabBack, window, cx| this.dialog_tab(false, window, cx)),
        )
}

/// From one chat of a split to the next.
fn step_keys(shell: Div, cx: &mut Context<Workspace>) -> Div {
    shell
        .on_action(cx.listener(|this, _: &PreviousChat, window, cx| this.step_chat(-1, window, cx)))
        .on_action(cx.listener(|this, _: &NextChat, window, cx| this.step_chat(1, window, cx)))
}

/// A chat in a window of its own has no window's workspace around it: the
/// keys for that are handed over.
fn own_window_keys(shell: Div, cx: &mut Context<Workspace>) -> Div {
    use wks_native::shell::navigation::step_interface_scale;
    fn scale(this: &mut Workspace, step: i32, window: &mut Window, cx: &mut Context<Workspace>) {
        this.tell_window(window, cx, move |this, window, cx| {
            let next = match step {
                0 => 100,
                step => step_interface_scale(this.settings.interface_scale, step),
            };
            this.set_interface_scale(next, window, cx)
        });
    }
    shell
        .on_action(
            cx.listener(|this, _: &ToggleBrowser, window, cx| this.toggle_browser(window, cx)),
        )
        .on_action(cx.listener(|this, _: &ZoomIn, window, cx| scale(this, 1, window, cx)))
        .on_action(cx.listener(|this, _: &ZoomOut, window, cx| scale(this, -1, window, cx)))
        .on_action(cx.listener(|this, _: &ZoomReset, window, cx| scale(this, 0, window, cx)))
        .on_action(cx.listener(|this, _: &ShowSettings, window, cx| {
            this.ask_window(window, cx, |this, window, cx| {
                this.show_screen(Screen::Settings, window, cx)
            });
        }))
        .on_action(
            cx.listener(|this, _: &CreateSession, window, cx| this.show_new_session(window, cx)),
        )
        .on_action(cx.listener(|this, _: &SwitchSession, window, cx| {
            this.ask_window(window, cx, |this, window, cx| this.toggle_omni(window, cx));
        }))
        .on_action(cx.listener(|this, _: &NextWaiting, window, cx| {
            this.ask_window(window, cx, |this, window, cx| this.next_waiting(window, cx));
        }))
}

/// A listener for an action both kinds of workspace have. The window's shell
/// is around its side chats', so an action a side chat passed on comes by here
/// too: that is not one for the first chat.
fn chat_action<A: gpui::Action>(
    cx: &mut Context<Workspace>,
    act: impl Fn(&mut Workspace, &A, &mut Window, &mut Context<Workspace>) + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    action_unless(cx, Workspace::chat_hidden, act)
}

/// A [`chat_action`] that leads away from the conversation: a browser in its
/// place does not stop it.
fn page_action<A: gpui::Action>(
    cx: &mut Context<Workspace>,
    act: impl Fn(&mut Workspace, &A, &mut Window, &mut Context<Workspace>) + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    action_unless(cx, Workspace::covered, act)
}

fn action_unless<A: gpui::Action>(
    cx: &mut Context<Workspace>,
    stopped: fn(&Workspace, &Window) -> bool,
    act: impl Fn(&mut Workspace, &A, &mut Window, &mut Context<Workspace>) + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    cx.listener(move |this, action: &A, window, cx| {
        if let Some(chat) = this.side_panel_focused(window, cx) {
            // Its panel is drawn in the window, not in the chat.
            chat.update(cx, |chat, cx| act(chat, action, window, cx));
        } else if this.side_chat_focused(window, cx)
            // What lies over that note has its Escape.
            || this.render_elsewhere() && !this.covered(window)
        {
            cx.propagate();
        } else if !stopped(this, window) {
            act(this, action, window, cx);
        }
    })
}

impl Workspace {
    /// Whether `provider`'s CLI is installed on the hub's host, as last read;
    /// `None` when unknown.
    pub(in crate::ui) fn provider_installed(&self, provider: &Provider) -> Option<bool> {
        let launch = &self.view.launch;
        let checked = launch.setup.value.as_deref();
        let checked = checked.and_then(|setup| setup.found(provider.as_str()));
        let listed = launch.installed.get(provider.as_str()).copied();
        // Either may be the older answer; a CLI rarely goes away again.
        match (checked, listed) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (checked, listed) => checked.or(listed),
        }
    }

    /// The provider a new session starts with.
    pub(in crate::ui) fn default_provider(&self) -> Provider {
        self.settings
            .provider_for_new(|provider| self.provider_installed(provider))
    }

    pub(crate) fn configure_settings(
        &mut self,
        settings: Settings,
        path: Option<std::path::PathBuf>,
        scope: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings = settings;
        self.provider = self.default_provider();
        self.acp_agent.clear();
        self.permission = self.settings.default_access(&self.provider);
        self.settings_path = path;
        if self.project_scope != scope {
            self.triage.reset_listing();
        }
        self.project_scope = scope;
        set_zoom(self.settings.interface_scale as f32 / 100.);
        self.fonts.sync(&self.settings, window, cx);
        self.apply_typography(cx);
        self.load_kept_drafts(window, cx);
        self.load_splits();
        self.load_review_comments();
        if self.owns_window()
            && !self.demo
            && let Some(path) = &self.settings_path
        {
            let path = wks_native::sessions::linked_rows::path(path, &self.project_scope);
            self.command(Command::KeepLinked(path), cx);
        }
    }

    /// Say in the window what happened to a settings file that did not load.
    pub(crate) fn report_settings_problem(
        &mut self,
        problem: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(problem) = problem {
            self.extras.settings_problem = problem;
            cx.notify();
        }
    }

    /// Resize the whole interface; layout caches are rebuilt at the new size.
    pub(in crate::ui) fn set_interface_scale(
        &mut self,
        percent: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let percent = percent.clamp(
            wks_native::shell::navigation::INTERFACE_SCALES[0],
            *wks_native::shell::navigation::INTERFACE_SCALES
                .last()
                .unwrap(),
        );
        if percent == self.settings.interface_scale {
            return;
        }
        self.settings.interface_scale = percent;
        set_zoom(percent as f32 / 100.);
        self.apply_typography(cx);
        self.save_settings(cx);
        window.refresh();
    }

    pub(in crate::ui) fn save_settings(&mut self, cx: &mut Context<Self>) {
        if self.hand_over_settings(cx) {
            cx.notify();
            return;
        }
        self.settings_error = match &self.settings_path {
            Some(path) => self
                .settings
                .save(path)
                .err()
                .map(|e| format!("Applied for this run, but could not save: {e}"))
                .unwrap_or_default(),
            None => "Applied for this run; no settings location is available.".into(),
        };
        cx.notify();
    }

    pub(in crate::ui) fn project_rows(&self, cx: &App) -> Vec<KnownProject> {
        let query = self.search.read(cx).value().to_owned();
        self.known_projects()
            .into_iter()
            .filter(|p| p.listed(&query))
            .collect()
    }

    pub(in crate::ui) fn visible_sessions(&self, cx: &App) -> Vec<usize> {
        self.session_sections(cx)
            .into_iter()
            .flat_map(|(_, rows)| rows.into_iter().map(|(ix, _)| ix))
            .collect()
    }

    /// The sidebar's sessions, ordered as it draws them; see
    /// [`wks_native::shell::navigation::triage_sections`]. Rows of a collapsed section (or past the Done page) are not listed.
    pub(in crate::ui) fn session_sections(
        &self,
        cx: &App,
    ) -> Vec<(
        wks_native::shell::navigation::SessionSection,
        Vec<(usize, usize)>,
    )> {
        self.listed_sections(cx)
            .into_iter()
            .map(|listed| {
                let rows = listed.rows.iter().map(|r| (r.index, r.depth)).collect();
                (listed.section, rows)
            })
            .collect()
    }

    /// The sessions the sidebar may list, whatever it is filtered to: not
    /// archived, not cleared, not carried on by another provider.
    fn listable_sessions(&self) -> Vec<usize> {
        let sessions = &self.view.sessions.roster;
        // Finished children the user cleared leave this device's list, except
        // the one open now; a live descendant keeps its cleared parent.
        let open = self
            .navigation_selected
            .as_ref()
            .or(self.view.sessions.selected.as_ref());
        wks_native::shell::navigation::listable(
            sessions,
            |ix| self.archived(sessions[ix].id.as_str()),
            |ix| Some(&sessions[ix].id) != open && self.session_cleared(&sessions[ix]),
        )
    }

    /// Which of the listed sessions the project, host and search filters keep.
    /// Each matches a lineage, so workers in their own worktrees stay nested
    /// under a manager the filter matched. A filter only hides rows: it never
    /// moves a lineage to another section.
    fn filtered_sessions(&self, listed: &[usize], cx: &App) -> Vec<usize> {
        let query = self.search.read(cx).value().to_lowercase();
        if query.is_empty() && self.project_filter.is_none() && !self.host_filtered() {
            return listed.to_vec();
        }
        let sessions = &self.view.sessions.roster;
        let groups = self.project_groups();
        let in_project = wks_native::shell::navigation::lineage_filter(
            sessions,
            |ix| listed.binary_search(&ix).is_ok(),
            |ix| self.filter_holds(&groups, ix) && self.host_holds(ix),
        );
        wks_native::shell::navigation::lineage_filter(
            sessions,
            |ix| in_project.binary_search(&ix).is_ok(),
            |ix| {
                let s = &sessions[ix];
                self.session_title(s).to_lowercase().contains(&query)
                    || s.cwd.as_str().to_lowercase().contains(&query)
            },
        )
    }

    /// Since when a session that is not busy needs you (ms): a finished turn
    /// nobody opened, or one that failed or was cut off.
    pub(in crate::ui) fn unseen_since(
        &self,
        session: &wks_native::sessions::session::Session,
    ) -> Option<i64> {
        wks_native::kernel::sidebar::list::unseen_since(
            session,
            self.finished_unseen(session),
            self.delegated(session),
        )
    }

    pub(in crate::ui) fn sidebar_unseen(&self, ix: usize) -> bool {
        self.unseen_since(&self.view.sessions.roster[ix]).is_some()
    }

    /// What a row's mark says; nothing while its machine cannot be reached.
    pub(in crate::ui) fn row_mark(
        &self,
        session: &wks_native::sessions::session::Session,
    ) -> Option<Mark> {
        if !self.view.shell.connected || self.unreachable(session) {
            return None;
        }
        let unseen = self.unseen_since(session).is_some();
        Mark::of(session, unseen, self.shows_working(session))
    }

    /// How many listed sessions show each mark, whichever one the list is
    /// narrowed to. What is set aside does not count.
    pub(in crate::ui) fn mark_counts(&self, cx: &App) -> Vec<(Mark, usize)> {
        let marks: Vec<Mark> = self
            .sections_marked(None, cx)
            .iter()
            .filter(|listed| listed.collapsed.is_none())
            .flat_map(|listed| &listed.rows)
            .filter_map(|row| self.row_mark(&self.view.sessions.roster[row.index]))
            .collect();
        Mark::ALL
            .into_iter()
            .map(|mark| (mark, marks.iter().filter(|m| **m == mark).count()))
            .collect()
    }

    /// Every section with its lineages, whatever the list is filtered to, in
    /// the order it is drawn.
    pub(in crate::ui) fn all_sections(
        &self,
    ) -> Vec<(
        wks_native::shell::navigation::SessionSection,
        Vec<wks_native::shell::navigation::TriageLineage>,
    )> {
        let sessions = &self.view.sessions.roster;
        // The Lookout row stands for the Lookout's own Session: it is not
        // listed again below it. Only the one the status names (see
        // `hidden_by_lookout`): old Lookouts and a linked machine's list.
        let visible: Vec<usize> = self
            .listable_sessions()
            .into_iter()
            .filter(|&ix| !self.view.sessions.hidden_by_lookout(&sessions[ix]))
            .collect();
        let empty = wks_native::sessions::sets::TriageSet::default();
        let triage = self.view.sessions.triage_set().unwrap_or(&empty);
        let now = wks_native::conversation::timing::now_ms();
        let mut sections = wks_native::shell::navigation::triage_sections(
            sessions,
            &visible,
            |ix| self.sidebar_unseen(ix),
            triage,
            now,
        );
        if let Some(hold) = &self.triage.hold {
            hold.keep(sessions, &mut sections);
        }
        sections
    }

    /// The sidebar's sections as drawn: each with its full count and the
    /// rows shown.
    pub(in crate::ui) fn listed_sections(
        &self,
        cx: &App,
    ) -> Vec<crate::ui::sessions::sidebar::ListedSection> {
        self.sections_marked(self.mark_filter(), cx)
    }

    /// The mark the list is narrowed to. Not while the hub is away: no row
    /// shows a mark then, and the last list seen is what there is to read.
    pub(in crate::ui) fn mark_filter(&self) -> Option<Mark> {
        self.triage.mark.filter(|_| self.view.shell.connected)
    }

    /// Whether [`Self::mark_filter`] leaves `session` out by its own mark.
    pub(in crate::ui) fn unmarked(&self, session: &wks_native::sessions::session::Session) -> bool {
        self.mark_filter()
            .is_some_and(|mark| self.row_mark(session) != Some(mark))
    }

    pub(in crate::ui) fn sections_marked(
        &self,
        only: Option<Mark>,
        cx: &App,
    ) -> Vec<crate::ui::sessions::sidebar::ListedSection> {
        use crate::ui::sessions::sidebar::{ListedRow, ListedSection, RowTime};
        use wks_native::shell::navigation::SessionSection;
        if self.archive_loading() {
            return Vec::new();
        }
        let mut kept = self.filtered_sessions(&self.listable_sessions(), cx);
        if only.is_some() {
            kept = wks_native::shell::navigation::lineage_filter(
                &self.view.sessions.roster,
                |ix| kept.binary_search(&ix).is_ok(),
                |ix| {
                    let session = &self.view.sessions.roster[ix];
                    self.row_mark(session) == only || self.opened_since_pick(&session.id)
                },
            );
        }
        // A match in Later or Done is shown, not only counted.
        let searching = !self.search.read(cx).value().trim().is_empty();
        let kept = |ix: &usize| kept.binary_search(ix).is_ok();
        let sessions = &self.view.sessions.roster;
        let sections = self.all_sections();
        // The open session's lineage is always listed, even in a collapsed
        // Later/Done section or past Done's page, so its highlight, ↑/↓ and
        // reveal never lose it.
        let open_id = self
            .navigation_selected
            .as_ref()
            .or(self.view.sessions.selected.as_ref());
        let holds_open = |lineage: &wks_native::shell::navigation::TriageLineage| {
            open_id.is_some_and(|id| lineage.rows.iter().any(|&(ix, _)| sessions[ix].id == *id))
        };
        sections
            .into_iter()
            // The counts are of what is not set aside, and so is this list.
            .filter(|(section, _)| only.is_none() || !section.collapsible())
            .filter_map(|(section, mut lineages)| {
                lineages.retain_mut(|lineage| {
                    lineage.rows.retain(|(index, _)| kept(index));
                    !lineage.rows.is_empty()
                });
                (!lineages.is_empty()).then_some((section, lineages))
            })
            .map(|(section, lineages)| {
                let count = lineages.iter().map(|l| l.rows.len()).sum();
                let count_lineages = lineages.len();
                let collapsible = section.collapsible();
                let open = !collapsible || searching || self.triage.open.contains(&section);
                let page = if section == SessionSection::Done && !searching {
                    self.triage.done_shown
                } else {
                    usize::MAX
                };
                let shown = if open { lineages.len().min(page) } else { 0 };
                let listed: Vec<_> = lineages
                    .into_iter()
                    .enumerate()
                    .filter(|(at, lineage)| *at < shown || holds_open(lineage))
                    .map(|(_, lineage)| lineage)
                    .collect();
                let more = if open {
                    count_lineages - listed.len()
                } else {
                    0
                };
                let rows = listed
                    .into_iter()
                    .flat_map(|lineage| {
                        let root = lineage.rows[0].0;
                        let time = match lineage.later {
                            Some(until) => RowTime::Until(until),
                            None => lineage.resurfaced.map_or(RowTime::None, RowTime::Age),
                        };
                        lineage
                            .rows
                            .into_iter()
                            .map(move |(index, depth)| ListedRow {
                                index,
                                depth,
                                root,
                                time: (depth == 0).then_some(time),
                            })
                    })
                    .collect();
                ListedSection {
                    section,
                    count,
                    rows,
                    more,
                    collapsed: collapsible.then_some(!open),
                }
            })
            .collect()
    }

    /// Drop a project filter that keeps `session` out of the list.
    pub(in crate::ui) fn unhide_session(&mut self, session: Option<&SessionId>) {
        if self.project_filter.is_none() {
            return;
        }
        // A worker belongs to its manager's project for this check.
        let sessions = &self.view.sessions.roster;
        let groups = self.project_groups();
        let listed = { sessions.iter().position(|s| Some(&s.id) == session) }.is_some_and(|ix| {
            std::iter::once(ix)
                .chain(wks_native::shell::navigation::ancestors(sessions, ix))
                .any(|ix| self.filter_holds(&groups, ix))
        });
        if !listed {
            self.project_filter = None;
            self.triage.mark = None;
        }
    }

    /// A chat just started here is listed, whatever the list was filtered to.
    pub(in crate::ui) fn list_started(
        &mut self,
        session: &SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut roster = self.view.sessions.roster.iter();
        let ix = roster.position(|s| s.id == *session);
        let kept = self.filtered_sessions(&self.listable_sessions(), cx);
        if ix.is_some_and(|ix| kept.contains(&ix)) {
            return;
        }
        self.project_filter = None;
        self.linked.host_filter = Default::default();
        self.clear_search(window, cx);
    }

    pub(in crate::ui) fn show_screen(
        &mut self,
        screen: Screen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !screen.of_session()
            && self.ask_window(window, cx, move |this, window, cx| {
                this.show_screen(screen, window, cx)
            })
        {
            return;
        }
        if self.spawn_pending || self.view.launch.creating {
            return;
        }
        if screen == Screen::Conversation {
            let selected = self.view.sessions.selected.clone();
            self.unhide_session(selected.as_ref());
        }
        self.screen = screen;
        self.new_session = false;
        if screen == Screen::Projects {
            self.load_projects(cx);
        }
        if screen == Screen::Conversation {
            self.recheck_folder(cx);
        }
        // The hub's child-agent access setting is shown fresh each visit.
        if screen == Screen::Settings
            && !self.demo
            && self.view.shell.connected
            && !self.view.shell.child_access.is_loading()
        {
            self.request(
                wks_native::requests::ShellRequest::ChildAccess { set: None },
                cx,
            );
        }
        if screen == Screen::Settings
            && !self.demo
            && self.view.shell.connected
            && !self.view.shell.job_access.is_loading()
        {
            self.request(
                wks_native::requests::ShellRequest::JobAccess { set: None },
                cx,
            );
        }
        // Settings and the Session page's MCP card both show this switch.
        if matches!(screen, Screen::Settings | Screen::Session)
            && !self.demo
            && self.view.shell.connected
            && !self.view.shell.external_mcp.is_loading()
        {
            self.request(
                wks_native::requests::ShellRequest::ExternalMcp { set: None },
                cx,
            );
        }
        if screen == Screen::Settings
            && !self.demo
            && self.view.shell.connected
            && !self.view.loading("hub-settings")
        {
            self.request(
                wks_native::requests::ShellRequest::HubSettings { set: None },
                cx,
            );
        }
        if screen == Screen::Settings
            && !self.demo
            && self.view.shell.connected
            && !self.view.loading("claude-profiles")
            && self
                .view
                .may_call(wks_native::kernel::methods::PROFILES_LIST)
        {
            self.request(
                wks_native::requests::ShellRequest::ClaudeProfiles { change: None },
                cx,
            );
        }
        if screen == Screen::Settings
            && !self.demo
            && self.view.shell.connected
            && self
                .view
                .may_call(wks_native::kernel::methods::TICKETS_PROVIDERS)
            && !self.view.workspace.ticket_providers.is_loading()
        {
            self.request(wks_native::requests::WorkspaceRequest::TicketProviders, cx);
        }
        if screen == Screen::Settings {
            self.watch_saved_chats(cx);
            self.read_board_design(cx);
        }
        // The user's skills are read fresh each visit; a pending delete
        // confirmation does not outlive it.
        if screen == Screen::Settings {
            self.extras.skill_confirm_remove = None;
            if !self.demo && self.skills_readable() && !self.view.fleet.skills.is_loading() {
                self.request(wks_native::requests::FleetRequest::Skills, cx);
            }
            self.extras.note_confirm_forget = None;
            if !self.demo
                && self.notes_readable()
                && !self.view.workspace.project_memory.is_loading()
            {
                self.request(wks_native::requests::WorkspaceRequest::ProjectMemory, cx);
            }
        }
        if screen == Screen::Settings {
            self.load_terminal_shell(cx);
            self.load_provider_clis(cx);
            self.fonts.fill(&self.settings, window, cx);
        }
        if screen == Screen::Settings {
            if !self.extras.title_harness_seeded {
                self.extras.title_harness_seeded = true;
                self.extras.title_harness = self.default_provider().to_string();
            }
            self.load_titles(cx);
        }
        // An outcome belongs to the screen it happened on; a pending
        // keep-on-device offer stays until it is answered.
        if self.projects.fallback.is_none() {
            self.projects.notice.clear();
        }
        window.focus(&self.focus);
        // Another screen lets a pre-warm go.
        self.sync_prewarm();
        cx.notify();
    }

    /// A menu of the sidebar's, else its flyout. `true` when one was open.
    fn close_sidebar_layers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let menu = self.session_menu.take().is_some()
            || self.lookout.menu.take().is_some()
            || self.terminal.menu.take().is_some()
            || self.close_split_menu();
        if menu {
            cx.notify();
        }
        menu || self.close_peek(window, cx)
    }

    fn normal_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.keep_open(cx) || self.close_omni(window, cx) || self.close_moving(cx) {
            return;
        }
        if self.links.menu.take().is_some() || self.tickets.writes.menu.take().is_some() {
            cx.notify();
            return;
        }
        if self.nav_menu.take().is_some() || self.review.branch.menu.take().is_some() {
            cx.notify();
            return;
        }
        if self.close_sidebar_layers(window, cx) {
            return;
        }
        if self.viewer_modal(window) {
            self.close_file_viewer(window, cx);
            return;
        }
        if self.extras.diagnosis.is_some() {
            self.close_diagnosis(cx);
            return;
        }
        if self.usage_open {
            self.usage_open = false;
            cx.notify();
            return;
        }
        if self.extras.cover.holds(window, cx) {
            self.close_tasks(cx);
            return;
        }
        if self.can_find() && self.close_find(window, cx) {
            return;
        }
        if self.extras.diff_pick.take().is_some() {
            cx.notify();
            return;
        }
        // Esc leaves an open project list for the project already chosen.
        if self.new_session && self.close_project_picker(window, cx) {
            return;
        }
        // Esc in Session history clears its search, then leaves the page.
        if self.clear_recent_search(window, cx) {
            return;
        }
        if self.searching_recent(window, cx) {
            self.back_from_feature(window, cx);
            return;
        }
        if self.focus.is_focused(window) {
            if self.view.sessions.child.is_some()
                && self.screen == Screen::Conversation
                && !self.new_session
            {
                self.command(Command::ViewChild(None), cx);
                return;
            }
            self.back_from_feature(window, cx);
        } else {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    pub(in crate::ui) fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.new_session {
            if self.projects.picker_open {
                self.project_query
                    .update(cx, |input, cx| input.focus(window, cx));
            } else {
                self.prompt.update(cx, |input, cx| input.focus(window, cx));
            }
        } else if self.screen == Screen::Projects {
            self.project_path
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.screen == Screen::Conversation && self.view.sessions.selected.is_some() {
            self.composer
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// The chat to show for the project just filtered to: the one in use when
    /// it is the project's, else the first of its list, where something last
    /// happened. One in Later or Done only when there is no other. `None`: it
    /// has none, or the archive is still to say which were put away.
    pub(in crate::ui) fn filtered_chat(&self) -> Option<wks_native::kernel::SessionId> {
        let groups = self.project_groups();
        // Of the whole list: Later and Done may be closed, or show a page.
        let sections = self.all_sections();
        let rows = sections.iter().flat_map(|(_, lineages)| lineages);
        let chats: Vec<_> = rows
            .flat_map(|lineage| &lineage.rows)
            .filter(|(ix, _)| self.filter_holds(&groups, *ix))
            .map(|(ix, _)| &self.view.sessions.roster[*ix].id)
            .collect();
        let in_use = self.session_in_use();
        let in_use = chats.iter().find(|id| in_use == Some(id.as_str()));
        let first = chats.first().filter(|_| !self.archive_loading());
        in_use.or(first).map(|id| (*id).clone())
    }

    pub(in crate::ui) fn open_project_path(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.requested_session.is_some() {
            self.settings_error =
                "This window is pinned to a session. Open another window to browse projects."
                    .into();
            cx.notify();
            return;
        }
        self.project_filter = Some(path.clone());
        self.triage.mark = None;
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.linked.host_filter = Default::default();
        if let Some(id) = self.filtered_chat() {
            self.show_screen(Screen::Conversation, window, cx);
            self.project_filter = Some(path);
            self.go_to_session(id, window, cx);
        } else if self.archive_loading() {
            self.show_screen(Screen::Conversation, window, cx);
            self.project_filter = Some(path);
        } else if !self.demo {
            self.show_new_session(window, cx);
        }
        cx.notify();
    }

    /// Start another session in a project, whatever is already running there:
    /// the project filter keeps its sessions one click away in the sidebar,
    /// and the New Agent form opens on that folder. Nothing launches until
    /// the user confirms the form.
    pub(in crate::ui) fn new_agent_in_project(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asked = path.clone();
        if self.ask_window(window, cx, move |this, window, cx| {
            this.new_agent_in_project(asked, window, cx)
        }) {
            return;
        }
        if self.demo || self.spawn_pending || self.view.launch.creating {
            return;
        }
        self.project_filter = Some(path.clone());
        self.triage.mark = None;
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.show_new_session(window, cx);
        self.seed_project(&path, cx);
        cx.notify();
    }

    fn open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen == Screen::Recent && !self.new_session {
            self.open_recent_cursor(window, cx);
            return;
        }
        if self.screen != Screen::Projects || self.new_session {
            return;
        }
        let rows = self.project_rows(cx);
        if let Some(project) = rows.get(self.project_cursor.min(rows.len().saturating_sub(1))) {
            self.open_project_path(project.path.to_string(), window, cx);
        }
    }

    /// Save a typed path as a pinned project in the hub's shared registry.
    /// Nothing is created on disk and no agent starts.
    pub(in crate::ui) fn add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.project_path.read(cx).value().trim().to_owned();
        if !wks_native::launch::absolute_directory(&path) {
            self.settings_error = "Enter an absolute project directory on the hub's machine".into();
            cx.notify();
            return;
        }
        self.settings_error.clear();
        self.set_project_pin(
            wks_native::workspace::projects::project_key(&path),
            true,
            cx,
        );
        self.project_path
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.project_cursor = 0;
        self.projects_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        window.focus(&self.focus);
        cx.notify();
    }

    pub(in crate::ui) fn edge(&mut self, last: bool, cx: &mut Context<Self>) {
        if self.screen == Screen::Recent && !self.new_session {
            self.recent_cursor_edge(last, cx);
            return;
        }
        if self.new_session || !matches!(self.screen, Screen::Conversation | Screen::Projects) {
            return;
        }
        if self.screen == Screen::Projects {
            self.project_cursor = if last {
                self.project_rows(cx).len().saturating_sub(1)
            } else {
                0
            };
            self.projects_scroll
                .scroll_to_item(self.project_cursor, gpui::ScrollStrategy::Center);
        } else {
            let rows = self.visible_sessions(cx);
            // The Lookout row is the Triage list's first stop.
            if self.lookout_key_stop(cx) && (!last || rows.is_empty()) {
                self.click_lookout(cx);
                cx.notify();
                return;
            }
            let index = if last {
                rows.len().saturating_sub(1)
            } else {
                0
            };
            if let Some(&ix) = rows.get(index) {
                self.reveal_sidebar_session(index, cx);
                self.command(
                    Command::Select(self.view.sessions.roster[ix].id.clone()),
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn page(&mut self, direction: f32, _window: &Window, cx: &mut Context<Self>) {
        if self.screen == Screen::Conversation && !self.new_session {
            self.pause_follow();
            self.list
                .scroll_by(self.list.viewport_bounds().size.height * (direction * 0.5));
            cx.notify();
        }
    }

    pub(in crate::ui) fn shell(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let owns = self.owns_window();
        // Their keys are their own: no letter reaches the chat they cover. What
        // asks before the window closes is above the other one.
        let dialog = if owns && self.extras.closing.asking.is_some() {
            Some("ClosingQuestion")
        } else {
            self.moving_open().then_some("MoveDialog")
        };
        let viewer = dialog.is_none()
            && (self.viewer_owns_keys(window, cx) || self.side_viewer_owns_keys(window, cx));
        div()
            .relative()
            // Deferred, so they paint over the sidebar and content added later.
            // Drawn in this order: a later one covers an earlier one.
            .when(owns, |d| {
                d.children(self.render_caption(window))
                    .children(self.render_usage_modal(cx))
                    .children(self.render_closing(cx))
            })
            .children(self.render_file_viewer(window, cx))
            .children(self.render_tasks_sheet(window, cx))
            .children(self.render_link_menu(cx))
            .when(owns, |d| {
                d.children(self.render_status_menu(window, cx))
                    .children(self.render_nav_menu(cx))
            })
            .children(self.render_base_menu(window, cx))
            .when(owns, |d| {
                d.children(self.render_start_menu(window, cx))
                    .children(self.render_session_menu(window, cx))
                    .children(self.render_split_menu(window, cx))
                    .children(self.render_lookout_menu(window, cx))
            })
            .children(self.render_model_menu(window, cx))
            .children(self.render_quote_pick(cx))
            .children(self.render_diff_pick(cx))
            .children(self.render_comment_editor(cx))
            .key_context(if let Some(dialog) = dialog {
                dialog
            } else if viewer {
                "FileViewer"
            } else {
                let normal = self.settings.vim_navigation && self.focus.is_focused(window);
                // Plain-letter answers exist only while the card they
                // answer is up and nothing is being typed.
                let deciding = self.decision_keys_live(window);
                // Ctrl+W starts a chord only where there can be chats to go to.
                match (normal, deciding, self.splits_on() || !owns) {
                    (true, true, true) => "Workspace VimNormal Deciding Chats",
                    (true, false, true) => "Workspace VimNormal Chats",
                    (true, true, false) => "Workspace VimNormal Deciding",
                    (true, false, false) => "Workspace VimNormal",
                    (false, true, _) => "Workspace Deciding",
                    (false, false, _) => "Workspace",
                }
            })
            .track_focus(&self.focus)
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Paste, window, cx| {
                    if this.screen == Screen::Conversation
                        && if this.new_session {
                            &this.prompt
                        } else {
                            &this.composer
                        }
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                        && this.view.shell.connected
                        && !this.view.shell.busy
                        && this.paste_image(cx)
                    {
                        cx.stop_propagation();
                    }
                }),
            )
            .size_full()
            .flex()
            .bg(rgb(p.chat))
            .text_color(rgb(p.text))
            .font_family(gpui_component::Theme::global(cx).font_family.clone())
            .text_size(px(self.settings.text_size.clamp(12, 20) as f32))
            // While the file viewer is modal or has focus none of the
            // workspace's actions exist: no binding matches the composer,
            // sidebar or conversation, and only the viewer's own keys work.
            .map(|shell| {
                if dialog.is_some() {
                    dialog_keys(shell, cx)
                } else if viewer {
                    // But the way out of a file over one of several chats.
                    shell.when(owns, |shell| step_keys(shell, cx))
                } else {
                    let shell = self.chat_keys(shell, cx);
                    if owns {
                        self.window_keys(shell, cx)
                    } else if self.in_own_window() {
                        own_window_keys(shell, cx)
                    } else {
                        shell
                    }
                }
            })
    }

    /// What a chat does with the keyboard inside it, side chat or not. Any
    /// other action goes on to the window's workspace, whose shell is around
    /// a side chat's: see `every_action_belongs_to_a_chat_or_to_the_window`.
    pub(in crate::ui) fn chat_keys(&self, shell: Div, cx: &mut Context<Self>) -> Div {
        shell
            .on_action(chat_action(cx, Self::send))
            .on_action(chat_action(cx, Self::send_now))
            .on_action(chat_action(cx, Self::queue_message))
            .on_action(chat_action(cx, Self::slash_up))
            .on_action(chat_action(cx, Self::slash_down))
            .on_action(chat_action(cx, Self::slash_accept))
            .on_action(chat_action(cx, Self::slash_enter))
            .on_action(chat_action(cx, Self::slash_close))
            .on_action(chat_action(cx, Self::ref_up))
            .on_action(chat_action(cx, Self::ref_down))
            .on_action(chat_action(cx, Self::ref_accept))
            .on_action(chat_action(cx, Self::ref_enter))
            .on_action(chat_action(cx, Self::ref_close))
            .on_action(chat_action(cx, Self::mention_up))
            .on_action(chat_action(cx, Self::mention_down))
            .on_action(chat_action(cx, Self::mention_accept))
            .on_action(chat_action(cx, Self::mention_enter))
            .on_action(chat_action(cx, Self::mention_close))
            .on_action(chat_action(cx, Self::composer_enter))
            .on_action(action_unless(
                cx,
                |_, _| false,
                |this, _: &NormalMode, window, cx| this.normal_mode(window, cx),
            ))
            .on_action(page_action(cx, |this, _: &ShowChanges, window, cx| {
                this.open_feature(Screen::Changes, window, cx)
            }))
            .on_action(page_action(
                cx,
                |this, _: &ShowSessionDetails, window, cx| {
                    this.open_feature(Screen::Session, window, cx)
                },
            ))
            .on_action(page_action(cx, |this, _: &ShowModel, window, cx| {
                this.open_feature(Screen::Model, window, cx)
            }))
            .on_action(page_action(cx, |this, _: &ShowConversation, window, cx| {
                this.show_screen(Screen::Conversation, window, cx)
            }))
            .on_action(chat_action(cx, |this, _: &AllowPending, window, cx| {
                this.answer_by_key(true, window, cx)
            }))
            .on_action(chat_action(cx, |this, _: &DenyPending, window, cx| {
                this.answer_by_key(false, window, cx)
            }))
            .on_action(chat_action(cx, |this, _: &FocusComposer, window, cx| {
                this.focus_editor(window, cx)
            }))
            .on_action(chat_action(cx, Self::quote_selected))
            .on_action(chat_action(cx, |this, _: &PageUp, window, cx| {
                this.page(-1., window, cx)
            }))
            .on_action(chat_action(cx, |this, _: &PageDown, window, cx| {
                this.page(1., window, cx)
            }))
            .on_action(page_action(cx, |this, _: &OpenEditor, window, cx| {
                this.open_selected_editor(window, cx)
            }))
            .on_action(page_action(cx, |this, _: &SearchProject, window, cx| {
                this.open_project_search(window, cx)
            }))
            .on_action(chat_action(cx, |this, _: &ToggleTerminal, window, cx| {
                this.toggle_terminal(window, cx)
            }))
            .on_action(chat_action(cx, |this, _: &FindInChat, window, cx| {
                if this.can_find() {
                    this.open_find(window, cx)
                } else {
                    cx.propagate()
                }
            }))
            .on_action(chat_action(cx, |this, _: &FindOlder, _, cx| {
                this.find_step(-1, cx)
            }))
            .on_action(chat_action(cx, |this, _: &FindNewer, _, cx| {
                this.find_step(1, cx)
            }))
    }

    /// What only the window's own workspace does.
    fn window_keys(&self, shell: Div, cx: &mut Context<Self>) -> Div {
        step_keys(shell, cx)
            // Escape in a side chat is that chat's, but not under these.
            .capture_action(cx.listener(|this, _: &NormalMode, window, cx| {
                if this.side_chat_focused(window, cx) && this.close_sidebar_layers(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, window, cx| {
                let next = wks_native::shell::navigation::step_interface_scale(
                    this.settings.interface_scale,
                    1,
                );
                this.set_interface_scale(next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, window, cx| {
                let next = wks_native::shell::navigation::step_interface_scale(
                    this.settings.interface_scale,
                    -1,
                );
                this.set_interface_scale(next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, window, cx| {
                this.set_interface_scale(100, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CycleTheme, window, cx| {
                if this.screen == Screen::Settings {
                    let index = Appearance::ALL
                        .iter()
                        .position(|a| *a == this.appearance)
                        .unwrap_or(0);
                    this.choose_theme(
                        Appearance::ALL[(index + 1) % Appearance::ALL.len()],
                        window,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleVim, window, cx| {
                if this.screen == Screen::Settings {
                    this.settings.vim_navigation = !this.settings.vim_navigation;
                    window.focus(&this.focus);
                    this.save_settings(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CycleProvider, _, cx| {
                if this.screen == Screen::Settings {
                    let next = this.default_provider().next_launchable();
                    this.settings.choose_default_provider(next);
                    this.save_settings(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowProjects, window, cx| {
                this.show_screen(Screen::Projects, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowSettings, window, cx| {
                this.show_screen(Screen::Settings, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowHistory, window, cx| {
                this.open_feature(Screen::Recent, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowDesignSystem, window, cx| {
                this.show_screen(Screen::DesignSystem, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowSetup, window, cx| {
                this.open_feature(Screen::Setup, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowJobs, window, cx| {
                this.open_feature(Screen::Jobs, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowHosts, window, cx| {
                this.open_feature(Screen::Hosts, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowServers, window, cx| {
                this.open_feature(Screen::Servers, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowPullRequests, window, cx| {
                this.open_feature(Screen::PullRequests, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowTickets, window, cx| {
                this.open_feature(Screen::Tickets, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CreateSession, window, cx| {
                // On Projects, `n` starts a session in the highlighted
                // project rather than wherever the chat last was.
                if this.screen == Screen::Projects && !this.new_session {
                    let rows = this.project_rows(cx);
                    if let Some(project) =
                        rows.get(this.project_cursor.min(rows.len().saturating_sub(1)))
                    {
                        this.new_agent_in_project(project.path.to_string(), window, cx);
                        return;
                    }
                }
                this.show_new_session(window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextSession, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousSession, _, cx| this.move_selection(-1, cx)))
            .on_action(
                cx.listener(|this, _: &NextWaiting, window, cx| this.next_waiting(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                if this.screen == Screen::Settings && !this.new_session {
                    this.settings_search
                        .update(cx, |input, cx| input.focus(window, cx));
                } else if this.screen == Screen::Recent && !this.new_session {
                    this.extras
                        .recent
                        .query
                        .update(cx, |input, cx| input.focus(window, cx));
                } else {
                    this.search.update(cx, |input, cx| input.focus(window, cx));
                }
                cx.notify();
            }))
            .on_action(
                cx.listener(|this, _: &OpenProject, window, cx| this.open_project(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SwitchSession, window, cx| this.toggle_omni(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &OpenBeside, window, cx| this.choose_beside(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &CloseChat, window, cx| this.close_chat_in_use(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SearchEnter, window, cx| this.open_search_match(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FirstItem, _, cx| this.edge(false, cx)))
            .on_action(cx.listener(|this, _: &LastItem, _, cx| this.edge(true, cx)))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.command(Command::Refresh, cx)))
            .on_action(cx.listener(|this, _: &ToggleBrowser, window, cx| {
                this.with_chat_in_use(window, cx, |chat, window, cx| {
                    chat.toggle_browser(window, cx)
                })
            }))
    }

    /// The editor on the selected session's folder.
    pub(in crate::ui) fn open_selected_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.selected_session().cloned() else {
            self.extras.notice = "Select a session to browse its files.".into();
            cx.notify();
            return;
        };
        self.open_editor(session.id.as_str(), &session.folder(), window, cx);
    }

    pub(in crate::ui) fn render_projects(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        // Short windows give the list, not the explanations, the height.
        let short = window.viewport_size().height < px(620.);
        // Narrow windows keep each folder's actions to icons.
        let compact = window.viewport_size().width < px(960.);
        let gutter = if short { 16. } else { 24. };
        let p = self.palette();
        let rows = self.project_rows(cx);
        let count = rows.len();
        let can_write = self.can_write_projects();
        // An open editor takes the room it needs above the folders.
        let editing = self.projects.editor.is_some() || self.extras.group_draft.is_some();
        let header = self.page_header(
            None,
            Some("WORKSPACE"),
            "Projects",
            (!short).then(|| {
                "Group the folders that belong together. Every folder the hub knows, pinned or where a session ran, is listed under Folders."
                    .into()
            }),
            None,
            short,
        );
        let top = if chrome::custom_caption() {
            chrome::PAGE_CAPTION_INSET
        } else if short {
            12.
        } else {
            24.
        };
        let empty = if self.view.loading("projects") && self.projects.registry.is_none() {
            "Loading folders…"
        } else if self.search.read(cx).value().trim().is_empty() {
            "No folders yet. Add one, or start a session in a folder and it shows here."
        } else {
            "No folders match the sidebar search."
        };
        let hint = if self.settings.vim_navigation {
            "j / k navigate · Enter open · n new session · / filter · i add folder · Ctrl Enter pin"
        } else {
            "Click a folder to see its sessions · New session starts another there"
        };
        let list = uniform_list(
            "project-list",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|ix| this.render_project_row(ix, &rows[ix], gutter, compact, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.projects_scroll.clone())
        .flex_1()
        // The folders keep some of the page, unless an editor above needs
        // it: then the editor is the task, and it scrolls only when even
        // the whole page is too short.
        .min_h(px(if editing {
            0.
        } else if short {
            96.
        } else {
            180.
        }));
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(p.chat))
            .children(chrome::page_drag_strip())
            .child(
                div()
                    .w_full()
                    .max_w(px(CHAT_WIDTH + 48.))
                    .mx_auto()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("projects-top")
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(px(gutter))
                            .pt(px(top))
                            .flex()
                            .flex_col()
                            .gap(px(if short { 8. } else { 16. }))
                            .child(header)
                            .children(self.render_project_notices(cx))
                            .children(self.render_identity_editor(cx))
                            .children(self.render_worktrees(cx))
                            .when_some(self.projects.registry_error.clone(), |d, error| {
                                d.child(chrome::notice_line(
                                    projects::registry_error_notice(&error),
                                    chrome::Tone::Warning,
                                    p,
                                ))
                            })
                            .child(self.render_project_groups(compact, cx)),
                    )
                    .child(
                        self.render_folders_heading(count, gutter, short, can_write, window, cx)
                            // The editor above may scroll; a rule keeps the
                            // cut from reading as broken.
                            .when(editing, |d| d.border_t_1().border_color(rgb(p.border))),
                    )
                    .when(count == 0, |d| {
                        d.child(
                            div()
                                .px(px(gutter))
                                .py_6()
                                .text_center()
                                .text_size(px(chrome::scale::META))
                                .text_color(rgb(p.muted))
                                .child(empty),
                        )
                    })
                    .child(list)
                    .child(
                        div()
                            .mx(px(gutter))
                            .py(px(if short { 8. } else { 10. }))
                            .border_t_1()
                            .border_color(rgb(p.border))
                            .truncate()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(hint),
                    ),
            )
    }

    /// The hub registry takes writes now: connected, not a demo, and no save
    /// already in flight.
    fn can_write_projects(&self) -> bool {
        let saving = self.view.loading("project-save");
        self.view.shell.connected && !self.demo && !saving
    }

    /// FOLDERS and its Add folder action. Pinning a path is rare, so the
    /// field stays folded away until Add folder (or `i`) focuses it, and
    /// stays open while it holds a path.
    fn render_folders_heading(
        &self,
        count: usize,
        gutter: f32,
        short: bool,
        can_write: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let field = self.project_path.read(cx);
        let adding = field.focus_handle(cx).is_focused(window) || !field.value().trim().is_empty();
        div()
            .mx(px(gutter))
            .pt(px(if short { 8. } else { 16. }))
            .pb_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(projects::section_label("FOLDERS", p))
                    .when(count > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.disabled))
                                .child(count.to_string()),
                        )
                    })
                    .child(div().flex_1())
                    .when(!adding, |d| {
                        d.child(
                            self.quiet_button(
                                "add-folder",
                                "Add folder",
                                IconName::Plus,
                                can_write,
                            )
                            .debug_selector(|| "add-folder".into())
                            .when(can_write, |d| {
                                d.on_click(cx.listener(|this, _, window, cx| {
                                    this.project_path
                                        .update(cx, |input, cx| input.focus(window, cx));
                                    cx.notify();
                                }))
                            }),
                        )
                    }),
            )
            .when(adding, |d| {
                d.child(self.render_project_form(short, can_write, cx))
            })
    }

    /// The path field that pins a folder on the hub.
    fn render_project_form(&self, short: bool, can_write: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        div()
            .debug_selector(|| "pin-folder-form".into())
            .p(px(if short { 8. } else { 12. }))
            .rounded(px(p.panel_radius))
            .bg(rgb(p.surface))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .child(Input::new(&self.project_path)),
                    )
                    .when(self.extras.local_paths, |d| {
                        d.child(self.button("browse-bookmark", "Browse…", true).on_click(
                            cx.listener(|this, _, window, cx| this.pick_folder(true, window, cx)),
                        ))
                    })
                    .child(
                        self.button("cancel-pin-folder", "Cancel", true)
                            .debug_selector(|| "cancel-pin-folder".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.project_path
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                this.settings_error.clear();
                                window.focus(&this.focus);
                                cx.notify();
                            })),
                    )
                    .child(
                        self.primary_button("save-project", "Pin folder", can_write)
                            .flex_shrink_0()
                            .when(can_write, |d| {
                                d.on_click(
                                    cx.listener(|this, _, window, cx| this.add_project(window, cx)),
                                )
                            }),
                    ),
            )
            .when(!short, |d| {
                d.child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(
                            "An absolute path on the hub's machine. Pinning lists the folder here; it does not create it or start a session.",
                        ),
                )
            })
    }
    /// Settings and project notices, with the offer to keep projects on
    /// this device when the hub could not take them.
    fn render_project_notices(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let p = self.palette();
        let mut notices = Vec::new();
        if !self.settings_error.is_empty() {
            notices.push(chrome::notice_line(
                self.settings_error.clone(),
                chrome::Tone::Error,
                p,
            ));
        }
        if !self.projects.notice.is_empty() {
            let tone = if self.projects.fallback.is_some() {
                chrome::Tone::Warning
            } else {
                chrome::notice_tone(&self.projects.notice)
            };
            notices.push(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w(px(200.)).child(chrome::notice_line(
                        self.projects.notice.clone(),
                        tone,
                        p,
                    )))
                    .when(self.projects.fallback.is_some(), |d| {
                        d.child(
                            self.quiet_button(
                                "keep-on-device-projects",
                                "Keep on this device",
                                IconName::Check,
                                true,
                            )
                            .debug_selector(|| "keep-on-device-projects".into())
                            .on_click(
                                cx.listener(|this, _, _, cx| this.keep_project_on_device(cx)),
                            ),
                        )
                    }),
            );
        }
        notices
    }

    fn render_project_row(
        &self,
        ix: usize,
        project: &KnownProject,
        gutter: f32,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let can_write = self.can_write_projects();
        let can_spawn = self.view.shell.connected && !self.demo;
        let pinned = project.favourite;
        let on_device = project.source == wks_native::workspace::projects::Source::Device;
        let live = project.live_sessions;
        // Paused, archived or ended: the list says which.
        let stopped = project.sessions.saturating_sub(live);
        // What runs there, plainly; the whole card is the way in.
        let activity = match (live, stopped) {
            (0, 0) => "No sessions yet".to_owned(),
            (0, 1) => "1 stopped session".to_owned(),
            (0, n) => format!("{n} stopped sessions"),
            (live, 0) => format!("{live} running"),
            (live, n) => format!("{live} running · {n} stopped"),
        };
        let path = project.path.to_string();
        let new_path = path.clone();
        let edit_path = path.clone();
        let worktrees_path = path.clone();
        let pin_path = path.clone();
        let forget = project.clone();
        let groups = self.project_groups();
        let group = groups
            .groups
            .iter()
            .find(|g| {
                g.folders
                    .iter()
                    .any(|f| wks_native::workspace::projects::same_dir(f, project.path.as_str()))
            })
            .map(|g| g.name.clone());
        let pill = |color: u32, alpha: f32| {
            div()
                .flex_shrink_0()
                .px(px(6.))
                .rounded_full()
                .bg(gpui::Hsla::from(rgb(color)).opacity(alpha))
                .text_size(px(chrome::scale::CAPTION))
        };
        let details = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(chrome::scale::BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(project.title().to_owned()),
                    )
                    .when_some(group.clone(), |d, name| {
                        d.child(
                            pill(p.text, 0.08)
                                .min_w_0()
                                .max_w(px(160.))
                                .truncate()
                                .text_color(rgb(p.muted))
                                .debug_selector(move || format!("project-in-group-{ix}"))
                                .child(format!("in {name}")),
                        )
                    })
                    .when(on_device, |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child("this device"),
                        )
                    }),
            )
            .child(
                div()
                    .truncate()
                    .font_family(mono_font())
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(project.path.to_string()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .when(live > 0, |d| {
                        d.text_color(rgb(p.busy)).child(
                            div()
                                .flex_shrink_0()
                                .size(px(6.))
                                .rounded_full()
                                .bg(rgb(p.busy)),
                        )
                    })
                    .child(div().min_w_0().truncate().child(activity)),
            );
        let new_agent = if compact {
            self.icon_button(
                SharedString::from(format!("new-agent-in-project-{ix}")),
                "New session in this folder",
                IconName::Plus,
                can_spawn,
            )
        } else {
            self.quiet_button(
                SharedString::from(format!("new-agent-in-project-{ix}")),
                "New session",
                IconName::Plus,
                can_spawn,
            )
        };
        let actions = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .child(
                new_agent
                    .debug_selector(move || format!("new-agent-in-project-{ix}"))
                    .when(can_spawn, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.new_agent_in_project(new_path.clone(), window, cx);
                        }))
                    }),
            )
            .when(self.can_list_worktrees(), |d| {
                let shown = self.worktrees_open(&worktrees_path);
                d.child(
                    self.icon_button(
                        SharedString::from(format!("project-worktrees-{ix}")),
                        "Worktrees of this folder and what they hold",
                        Icon::empty().path("lucide/git-branch.svg"),
                        true,
                    )
                    .debug_selector(move || format!("project-worktrees-{ix}"))
                    .when(shown, |d| d.text_color(rgb(p.accent)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_worktrees(worktrees_path.clone(), cx);
                    })),
                )
            })
            .child(
                self.icon_button(
                    SharedString::from(format!("edit-project-{ix}")),
                    "Folder settings: name, icon, pull requests and new worktrees",
                    IconName::Settings,
                    can_write,
                )
                .debug_selector(move || format!("edit-project-{ix}"))
                .when(can_write, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_identity_editor(edit_path.clone(), window, cx);
                    }))
                }),
            )
            .when(project.removable(), |d| {
                d.child(
                    self.danger_button(
                        SharedString::from(format!("forget-project-{ix}")),
                        "Forget",
                        on_device || can_write,
                    )
                    .debug_selector(move || format!("forget-project-{ix}"))
                    // A disabled Forget does nothing: it used to remove the
                    // bookmark anyway while a save was in flight.
                    .when(on_device || can_write, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.forget_project(&forget, cx);
                        }))
                    }),
                )
            })
            .child(
                self.icon_button(
                    SharedString::from(format!("pin-project-{ix}")),
                    if pinned { "Unpin folder" } else { "Pin folder" },
                    IconName::Star,
                    can_write,
                )
                .when(pinned, |d| d.text_color(rgb(p.accent)))
                .when(can_write, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_project_pin(pin_path.clone(), !pinned, cx);
                    }))
                }),
            );
        let row = chrome::interactive_control(div().id(("project", ix)), p, true)
            .h_full()
            .pl_3()
            .pr_2()
            .rounded(px(p.panel_radius))
            .bg(rgb(if ix == self.project_cursor {
                p.selected
            } else {
                p.surface
            }))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(p.selected)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_project_path(path.clone(), window, cx)
            }))
            .flex()
            .items_center()
            .gap_3()
            .child(self.project_mark(Some(&project.as_mark()), project.path.as_str(), 32.))
            .child(details)
            .child(actions);
        div().h(px(80.)).px(px(gutter)).pb_2().child(row)
    }
}
