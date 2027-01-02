//! Omni search / command palette (`Ctrl+K` / `Cmd+K`): jump to any session,
//! start a new agent (globally or in a project), open any screen, or search
//! files, tickets and pull requests from one keyboard-first modal.
mod files;

use super::*;
use crate::ui::shell::settings::{SettingsSection, settings_match};
use gpui::{AnyElement, Task};
use gpui_component::input::{InputEvent, MoveDown, MoveUp};
use std::collections::HashSet;
use wks_native::{
    kernel::{Provider, SessionId, methods, sidebar::menu},
    requests::{SessionsRequest, WorkspaceRequest},
    sessions::terminal::SavedRun,
    topology::federation::host_of,
    workspace::tickets::Summary as TicketSummary,
};

use workspacer_kernel::search_text::{TOO_SHORT, Words};

const PLACEHOLDER: &str = "Search sessions, files, messages, tickets, PRs, projects, commands…";
const BESIDE: &str = "Open a chat beside this one…";

/// Delay after typing stops before asking the hub for tickets and pull requests.
const SEARCH_DELAY: std::time::Duration = std::time::Duration::from_millis(180);
/// Approximate row height used to scroll the highlighted row into view.
const ROW_STEP: f32 = 40.;
/// Max rows shown per section when no query is typed.
const DEFAULT_SESSIONS: usize = 5;
const DEFAULT_TICKETS: usize = 4;
const DEFAULT_PROJECTS: usize = 4;
/// Max rows shown per section while filtering.
const FILTERED_CAP: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OmniSection {
    Actions,
    Commands,
    Sessions,
    ThisChat,
    Files,
    Messages,
    Tickets,
    PullRequests,
    Projects,
    GoTo,
    Settings,
}

impl OmniSection {
    const ALL: [Self; 11] = [
        Self::Actions,
        Self::Sessions,
        // After the sessions: Enter on the first row must open the chat whose
        // title was typed, not run a command that shares a word with it.
        Self::ThisChat,
        Self::Commands,
        Self::Messages,
        Self::Tickets,
        Self::PullRequests,
        Self::Projects,
        Self::GoTo,
        Self::Settings,
        // Last: found late, so they never move a command under the cursor.
        Self::Files,
    ];

    fn heading(self) -> &'static str {
        match self {
            Self::Actions => "ACTIONS",
            Self::Commands => "PROJECT COMMANDS",
            Self::Sessions => "SESSIONS",
            Self::ThisChat => "THIS CHAT",
            Self::Files => "FILES",
            Self::Messages => "MESSAGES",
            Self::Tickets => "TICKETS",
            Self::PullRequests => "PULL REQUESTS",
            Self::Projects => "PROJECTS — NEW AGENT",
            Self::GoTo => "GO TO",
            Self::Settings => "SETTINGS",
        }
    }
}

#[derive(Clone)]
enum OmniIcon {
    Name(IconName),
    Ticket,
    PullRequest,
    Play,
    Port,
    Provider(Provider),
}

type Act = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);

#[derive(Clone)]
enum OmniAction {
    NewSession,
    NewSessionInProject(String),
    SelectSession(SessionId),
    OpenBeside(SessionId),
    /// A row of the right-click menu, on a session and its lineage's root.
    OnSession(menu::Item, SessionId, SessionId),
    /// A Messages hit: its session, from the roster or (history only) as
    /// the hub named it.
    OpenSearchHit(wks_native::sessions::search::SearchHit),
    /// List every match the hub sent, not the first few.
    MoreMessages,
    /// A file of the project, by its absolute path.
    OpenFile(String),
    OpenScreen(Screen),
    OpenSettings(SettingsSection),
    OpenTicket(String),
    NewTicket,
    OpenUrl(String),
    ToggleTerminal,
    /// A saved command, in the folder of the session on screen.
    RunCommand(SavedRun),
    /// The settings of a project, where its commands are.
    EditCommands(String),
    ToggleSidebar,
    /// One setting, found by name.
    OpenSetting(SettingsSection, &'static str),
    /// What the chat in use does.
    InChat(Act),
    /// A command with a shortcut of its own.
    Run(Act),
}

#[derive(Clone)]
struct OmniItem {
    id: String,
    section: OmniSection,
    title: String,
    subtitle: String,
    /// Optional shortcut keycap or status label on the right.
    badge: String,
    /// Monospace key shown before the title (e.g. `PROJ-7` or `#12`).
    key_prefix: String,
    icon: OmniIcon,
    action: OmniAction,
    /// Higher ranks earlier within its section.
    rank: u8,
}

pub(in crate::ui) struct OmniUi {
    pub open: bool,
    /// What is picked opens beside the chat in use.
    beside: bool,
    pub query: Entity<InputState>,
    _watch: gpui::Subscription,
    pub cursor: usize,
    scroll: gpui::ScrollHandle,
    pending: Option<Task<()>>,
    searched: Option<(String, String)>,
    /// All matches in messages are listed, not the first few.
    all_messages: bool,
    /// The settings there are to find, as of when the palette opened.
    settings: Vec<super::settings::SettingHit>,
}

impl OmniUi {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(PLACEHOLDER));
        let _watch = cx.subscribe_in(
            &query,
            window,
            |this: &mut Workspace, _, event: &InputEvent, window, cx| {
                if !this.omni.open {
                    return;
                }
                match event {
                    InputEvent::Change => {
                        this.omni.cursor = 0;
                        this.omni.scroll.set_offset(gpui::Point::default());
                        this.schedule_omni_search(cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter { secondary: false } => {
                        this.activate_omni_cursor(window, cx);
                    }
                    _ => {}
                }
            },
        );
        Self {
            open: false,
            beside: false,
            query,
            _watch,
            cursor: 0,
            scroll: gpui::ScrollHandle::new(),
            pending: None,
            searched: None,
            all_messages: false,
            settings: Vec::new(),
        }
    }
}

/// A pasted session id, or its first 8+ characters: shorter fragments of
/// an id would match almost anything.
fn id_matches(id: &str, query: &str) -> bool {
    let query = query.trim();
    query.len() >= 8
        && id
            .to_ascii_lowercase()
            .starts_with(&query.to_ascii_lowercase())
}

/// Score a match against `query`: `None` if not every search term matches;
/// higher scores for exact or prefix hits on the primary label/key.
fn match_rank(query: &str, primary: &str, haystacks: &[&str]) -> Option<u8> {
    if query.is_empty() {
        return Some(1);
    }
    if !settings_match(query, haystacks) {
        return None;
    }
    let q = query.trim().to_ascii_lowercase();
    let p = primary.trim().to_ascii_lowercase();
    if p == q {
        Some(4)
    } else if p.starts_with(&q) {
        Some(3)
    } else if p.contains(&q) {
        Some(2)
    } else {
        Some(1)
    }
}

/// The last part of a path.
fn folder_of(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_owned()
}

impl Workspace {
    /// Open or close the `Ctrl+K` omni palette.
    pub(in crate::ui) fn toggle_omni(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.omni.open {
            self.close_omni(window, cx);
        } else {
            self.open_omni(window, cx);
        }
    }

    /// The palette with only the sessions that can open beside the chat in
    /// use; closed again when it is up.
    pub(in crate::ui) fn toggle_omni_beside(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.omni.open && self.omni.beside {
            self.close_omni(window, cx);
            return;
        }
        self.open_omni(window, cx);
        self.omni.beside = true;
        self.omni
            .query
            .update(cx, |input, cx| input.set_placeholder(BESIDE, window, cx));
    }

    pub(in crate::ui) fn open_omni(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.omni.beside = false;
        self.links.menu = None;
        self.tickets.writes.menu = None;
        self.nav_menu = None;
        self.review.branch.menu = None;
        self.session_menu = None;
        self.lookout.menu = None;
        self.terminal.menu = None;
        self.close_split_menu();
        self.omni.open = true;
        self.omni.settings = self.setting_hits(cx);
        self.omni.cursor = 0;
        self.omni.pending = None;
        self.omni.searched = None;
        self.omni.scroll.set_offset(gpui::Point::default());
        self.omni.query.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(PLACEHOLDER, window, cx);
            input.focus(window, cx);
        });
        // Warm assigned tickets if a tracker is signed in and the list isn't loaded yet.
        if self.omni_tickets_ready()
            && self.view.workspace.tickets_mine.value.is_none()
            && !self.view.workspace.tickets_mine.is_loading()
        {
            self.request(WorkspaceRequest::TicketsMine, cx);
        }
        cx.notify();
    }

    /// The palette goes; who has the keyboard next is the caller's to say.
    pub(in crate::ui) fn put_omni_away(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.omni.open {
            return false;
        }
        self.omni.open = false;
        self.omni.pending = None;
        self.omni.searched = None;
        self.omni
            .query
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
        true
    }

    pub(in crate::ui) fn close_omni(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.put_omni_away(window, cx) {
            return false;
        }
        if self.screen == Screen::Conversation && !self.new_session {
            self.with_chat_in_use(window, cx, |chat, window, cx| {
                chat.composer
                    .update(cx, |input, cx| input.focus(window, cx))
            });
        } else {
            window.focus(&self.focus);
        }
        true
    }

    fn omni_tickets_ready(&self) -> bool {
        self.view.may_call(methods::TICKETS_SEARCH)
            && self
                .view
                .workspace
                .ticket_providers
                .ready()
                .is_some_and(|t| t.ready().is_some())
    }

    /// Whether to search what was said for `query`: the hub offers it and
    /// the query is long enough to mean something.
    fn omni_messages_ready(&self, query: &str) -> bool {
        self.view.shell.connected
            && self.view.may_call(methods::SESSIONS_SEARCH)
            && wks_native::sessions::search::is_asked(query.trim())
    }

    fn omni_pr_cwd(&self) -> Option<String> {
        let open = self.session_on_screen()?;
        let mut roster = self.view.sessions.roster.iter();
        roster
            .find(|s| s.id.as_str() == open)
            .and_then(|s| s.folder_here())
            .filter(|_| self.view.may_call(methods::PR_SEARCH))
    }

    fn schedule_omni_search(&mut self, cx: &mut Context<Self>) {
        let raw = self.omni.query.read(cx).value().trim().to_owned();
        let search_q = raw.trim_start_matches('#').trim().to_owned();
        self.omni.all_messages = false;
        if search_q.is_empty() || self.omni.beside {
            self.omni.pending = None;
            return;
        }
        let cwd = self.omni_pr_cwd();
        let tickets = self.omni_tickets_ready();
        if cwd.is_none()
            && !tickets
            && !self.omni_messages_ready(&raw)
            && !self.omni_files_ready(&raw, cx)
        {
            self.omni.pending = None;
            return;
        }
        // As typed: files and messages are searched for `12`, not for `#12`.
        let key = (cwd.clone().unwrap_or_default(), raw.clone());
        if self.omni.searched.as_ref() == Some(&key) {
            return;
        }
        self.omni.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.omni.pending = None;
                if !this.omni.open {
                    return;
                }
                let current = this
                    .omni
                    .query
                    .read(cx)
                    .value()
                    .trim()
                    .trim_start_matches('#')
                    .trim()
                    .to_owned();
                if current.is_empty() {
                    return;
                }
                let cwd = this.omni_pr_cwd();
                let tickets = this.omni_tickets_ready();
                let said = this.omni.query.read(cx).value().trim().to_owned();
                this.omni.searched = Some((cwd.clone().unwrap_or_default(), said.clone()));
                this.search_omni_files(&said, cx);
                if this.omni_messages_ready(&said) {
                    this.request(
                        SessionsRequest::Search {
                            query: said,
                            linked: false,
                        },
                        cx,
                    );
                }
                if let Some(cwd) = cwd {
                    this.request(
                        WorkspaceRequest::PrSearch {
                            cwd,
                            query: current.clone(),
                        },
                        cx,
                    );
                }
                if tickets {
                    this.request(WorkspaceRequest::TicketSearch { query: current }, cx);
                }
                cx.notify();
            });
        }));
    }

    fn omni_items(&self, cx: &App) -> Vec<OmniItem> {
        let raw = self.omni.query.read(cx).value().trim().to_owned();
        let query = raw.as_str();
        let ref_query = query.trim_start_matches('#').trim();
        let searching = !query.is_empty();
        let mut items = Vec::new();
        let has_session = self.selected_session().is_some();
        if self.omni.beside {
            return self.omni_sessions(query, FILTERED_CAP);
        }

        // 1. Actions
        if !self.demo
            && let Some(rank) = match_rank(
                query,
                "New agent",
                &[
                    "New agent",
                    "Start a new coding session",
                    "new session agent spawn create launch claude codex",
                ],
            )
        {
            items.push(OmniItem {
                id: "action-new-session".into(),
                section: OmniSection::Actions,
                title: "New agent".into(),
                subtitle: "Start a new session in any project".into(),
                badge: "Ctrl+N".into(),
                key_prefix: String::new(),
                icon: OmniIcon::Name(IconName::Plus),
                action: OmniAction::NewSession,
                rank,
            });
        }
        if has_session
            && let Some(rank) = match_rank(
                query,
                "Toggle terminal",
                &[
                    "Toggle terminal",
                    "Show or hide the session shell",
                    "terminal shell console pty",
                ],
            )
        {
            items.push(OmniItem {
                id: "action-toggle-terminal".into(),
                section: OmniSection::Actions,
                title: "Toggle terminal".into(),
                subtitle: "Show or hide the selected session's shell".into(),
                badge: String::new(),
                key_prefix: String::new(),
                icon: OmniIcon::Name(IconName::SquareTerminal),
                action: OmniAction::ToggleTerminal,
                rank,
            });
        }
        if let Some(rank) = match_rank(
            query,
            "Toggle sidebar",
            &[
                "Toggle sidebar",
                "Collapse or expand the sidebar",
                "sidebar rail",
            ],
        ) {
            items.push(OmniItem {
                id: "action-toggle-sidebar".into(),
                section: OmniSection::Actions,
                title: "Toggle sidebar".into(),
                subtitle: if self.sidebar_collapsed {
                    "Expand the session sidebar".into()
                } else {
                    "Collapse the sidebar to a rail".into()
                },
                badge: String::new(),
                key_prefix: String::new(),
                icon: OmniIcon::Name(if self.sidebar_collapsed {
                    IconName::PanelLeftOpen
                } else {
                    IconName::PanelLeftClose
                }),
                action: OmniAction::ToggleSidebar,
                rank,
            });
        }
        if self.can_write_tickets()
            && let Some(rank) = match_rank(
                query,
                "New ticket",
                &["New ticket", "Create a ticket", "issue bug task file"],
            )
        {
            items.push(OmniItem {
                id: "action-new-ticket".into(),
                section: OmniSection::Actions,
                title: "New ticket".into(),
                subtitle: "Create a ticket".into(),
                badge: String::new(),
                key_prefix: String::new(),
                icon: OmniIcon::Ticket,
                action: OmniAction::NewTicket,
                rank,
            });
        }
        if searching
            && let Some(rank) = match_rank(
                query,
                "Configure Jira / Issue tracker",
                &[
                    "Configure Jira",
                    "Issue tracker settings",
                    "jira tickets token site email config settings",
                ],
            )
        {
            items.push(OmniItem {
                id: "action-jira-settings".into(),
                section: OmniSection::Actions,
                title: "Configure Jira / Issue tracker".into(),
                subtitle: "Settings → Integrations".into(),
                badge: String::new(),
                key_prefix: String::new(),
                icon: OmniIcon::Ticket,
                action: OmniAction::OpenSettings(SettingsSection::Integrations),
                rank,
            });
        }

        let waiting = self
            .next_needing_you(cx)
            .is_some_and(|id| Some(id.as_str()) != self.session_on_screen());
        // Listed unasked only while there is somewhere to jump.
        if (waiting || searching)
            && let Some(rank) = match_rank(
                query,
                "Next session waiting on you",
                &[
                    "Next session waiting on you",
                    "jump attention needs me approval permission question decide failed unread finished",
                ],
            )
        {
            items.push(OmniItem {
                id: "action-next-waiting".into(),
                section: OmniSection::Actions,
                title: "Next session waiting on you".into(),
                subtitle: "Open the next request, failure or unread finish".into(),
                badge: "Ctrl+J".into(),
                key_prefix: String::new(),
                icon: OmniIcon::Name(IconName::Bell),
                action: OmniAction::Run(Workspace::next_waiting),
                rank,
            });
        }
        if searching {
            items.extend(self.omni_commands(query, cx));
            items.extend(self.omni_this_chat(query, cx));
        }

        // 2. Live sessions
        let cap = if searching {
            FILTERED_CAP
        } else {
            DEFAULT_SESSIONS
        };
        items.extend(self.omni_sessions(query, cap));

        // 2a. Files of the project (`search.files`)
        if searching {
            items.extend(self.omni_files(query, cx));
        }

        // 2b. Messages: what was said in any session (`sessions.search`).
        if searching
            && matches!(
                &self.view.sessions.search.request,
                Some(SessionsRequest::Search { query: q, .. }) if q.trim() == query
            )
            && let Some(found) = self.view.sessions.search.ready()
        {
            let cap = match self.omni.all_messages {
                true => found.hits.len(),
                false => FILTERED_CAP,
            };
            for (ix, hit) in found.hits.iter().take(cap).enumerate() {
                let known = self
                    .view
                    .sessions
                    .roster
                    .iter()
                    .find(|s| s.id.as_str() == hit.session_id);
                let title = match known {
                    Some(session) => self.session_title(session),
                    None if !hit.title.is_empty() => hit.title.clone(),
                    None => folder_of(&hit.cwd),
                };
                let title = match hit.agent.as_str() {
                    "" => title,
                    _ => format!("Subagent of {title}"),
                };
                items.push(OmniItem {
                    id: format!("message-{ix}-{}", hit.session_id),
                    section: OmniSection::Messages,
                    title: hit.snippet.clone(),
                    subtitle: if hit.cwd.is_empty() {
                        title
                    } else {
                        format!("{title} · {}", folder_of(&hit.cwd))
                    } + &host_of(&hit.session_id)
                        .map(|host| format!(" · on {host}"))
                        .unwrap_or_default()
                        + if hit.more {
                            " · more in this chat"
                        } else {
                            ""
                        },
                    badge: hit.speaker().into(),
                    key_prefix: String::new(),
                    icon: match known {
                        Some(session) => OmniIcon::Provider(session.provider.clone()),
                        None => OmniIcon::Name(IconName::BookOpen),
                    },
                    action: OmniAction::OpenSearchHit(hit.clone()),
                    rank: 1,
                });
            }
            if found.hits.len() > cap {
                items.push(OmniItem {
                    id: "messages-more".into(),
                    section: OmniSection::Messages,
                    title: format!("Show {} more messages", found.hits.len() - cap),
                    subtitle: String::new(),
                    badge: String::new(),
                    key_prefix: String::new(),
                    icon: OmniIcon::Name(IconName::ChevronDown),
                    action: OmniAction::MoreMessages,
                    rank: 1,
                });
            }
        }

        // 3. Tickets (live search results + assigned tickets, deduplicated)
        let ticket_cap = if searching {
            FILTERED_CAP
        } else {
            DEFAULT_TICKETS
        };
        let mut seen_tickets = HashSet::new();
        let mut ticket_hits = Vec::new();
        let push_ticket = |t: &TicketSummary,
                           from_search: bool,
                           seen: &mut HashSet<String>,
                           out: &mut Vec<OmniItem>| {
            if !seen.insert(t.key.clone()) {
                return;
            }
            let rank = if from_search && !ref_query.is_empty() {
                match_rank(
                    ref_query,
                    &t.key,
                    &[&t.key, &t.title, &t.status, &t.issue_type, &t.assignee],
                )
                .unwrap_or(2)
            } else {
                let Some(r) = match_rank(
                    ref_query,
                    &t.key,
                    &[&t.key, &t.title, &t.status, &t.issue_type, &t.assignee],
                ) else {
                    return;
                };
                r
            };
            out.push(OmniItem {
                id: format!("ticket-{}", t.key),
                section: OmniSection::Tickets,
                title: t.title.clone(),
                subtitle: t.kind(),
                badge: t.status.clone(),
                key_prefix: t.key.clone(),
                icon: OmniIcon::Ticket,
                action: OmniAction::OpenTicket(t.key.clone()),
                rank,
            });
        };
        if searching
            && matches!(
                &self.view.workspace.ticket_search.request,
                Some(WorkspaceRequest::TicketSearch { query: q }) if q == ref_query
            )
            && let Some(list) = self.view.workspace.ticket_search.ready()
        {
            for t in &list.tickets {
                push_ticket(t, true, &mut seen_tickets, &mut ticket_hits);
            }
        }
        if let Some(list) = self.view.workspace.tickets_mine.value.as_deref() {
            for t in &list.tickets {
                push_ticket(t, false, &mut seen_tickets, &mut ticket_hits);
            }
        }
        ticket_hits.sort_by_key(|hit| std::cmp::Reverse(hit.rank));
        items.extend(ticket_hits.into_iter().take(ticket_cap));

        // 4. Pull requests (from pr.search for the selected session's repo)
        if searching
            && let Some(cwd) = self.omni_pr_cwd()
            && matches!(
                &self.view.workspace.pr_search.request,
                Some(WorkspaceRequest::PrSearch { cwd: c, query: q })
                    if *c == cwd && q == ref_query
            )
            && let Some(matches) = self.view.workspace.pr_search.ready()
        {
            let mut pr_hits = Vec::new();
            for pr in &matches.pull_requests {
                let num = format!("#{}", pr.number);
                let rank = match_rank(
                    ref_query,
                    &num,
                    &[&num, &pr.title, &pr.state, &pr.author, &pr.repo],
                )
                .unwrap_or(2);
                pr_hits.push(OmniItem {
                    id: format!("pr-{}", pr.number),
                    section: OmniSection::PullRequests,
                    title: pr.title.clone(),
                    subtitle: if pr.author.is_empty() {
                        pr.repo.clone()
                    } else {
                        format!("{} · {}", pr.repo, pr.author)
                    },
                    badge: pr.state.clone(),
                    key_prefix: num,
                    icon: OmniIcon::PullRequest,
                    action: OmniAction::OpenUrl(pr.url.clone()),
                    rank,
                });
            }
            pr_hits.sort_by_key(|hit| std::cmp::Reverse(hit.rank));
            items.extend(pr_hits.into_iter().take(FILTERED_CAP));
        }

        // 5. Projects (pick to start a new agent in that project)
        if !self.demo {
            let project_cap = if searching {
                FILTERED_CAP
            } else {
                DEFAULT_PROJECTS
            };
            let mut project_hits = Vec::new();
            for project in self.known_projects() {
                let path = project.path.to_string();
                let label = project
                    .label
                    .clone()
                    .filter(|l| !l.trim().is_empty())
                    .unwrap_or_else(|| folder_of(&path));
                if let Some(rank) = match_rank(
                    query,
                    &label,
                    &[&label, &path, "project repo folder new agent"],
                ) {
                    project_hits.push(OmniItem {
                        id: format!("project-{path}"),
                        section: OmniSection::Projects,
                        title: label,
                        subtitle: path.clone(),
                        badge: if project.favourite {
                            "Pinned".into()
                        } else {
                            String::new()
                        },
                        key_prefix: String::new(),
                        icon: OmniIcon::Name(IconName::Folder),
                        action: OmniAction::NewSessionInProject(path),
                        rank: rank + u8::from(project.favourite),
                    });
                }
            }
            project_hits.sort_by_key(|hit| std::cmp::Reverse(hit.rank));
            items.extend(project_hits.into_iter().take(project_cap));
        }

        // 6. Go to screens
        let mut pages: Vec<(&str, &str, &str, &str, OmniIcon, OmniAction)> = vec![
            (
                "goto-pull-requests",
                "Pull requests",
                "Pull requests waiting for your review, and your own",
                "g r",
                OmniIcon::PullRequest,
                OmniAction::OpenScreen(Screen::PullRequests),
            ),
            (
                "goto-tickets",
                "Tickets",
                "Open tickets assigned to you",
                "g i",
                OmniIcon::Ticket,
                OmniAction::OpenScreen(Screen::Tickets),
            ),
            (
                "goto-projects",
                "All projects",
                "Browse and manage project folders",
                "g p",
                OmniIcon::Name(IconName::Folder),
                OmniAction::OpenScreen(Screen::Projects),
            ),
            (
                "goto-history",
                "Session history",
                "Resume or search past sessions",
                "g h",
                OmniIcon::Name(IconName::Inbox),
                OmniAction::OpenScreen(Screen::Recent),
            ),
            (
                "goto-jobs",
                "Scheduled jobs",
                "View and run hub scheduled jobs",
                "g j",
                OmniIcon::Name(IconName::Calendar),
                OmniAction::OpenScreen(Screen::Jobs),
            ),
            (
                "goto-hosts",
                "Hosts",
                "Connected machines, peers and project links",
                "g o",
                OmniIcon::Name(IconName::Globe),
                OmniAction::OpenScreen(Screen::Hosts),
            ),
            (
                "goto-servers",
                "Running servers",
                "Ports your sessions and terminals listen on, dev servers",
                "g v",
                OmniIcon::Port,
                OmniAction::OpenScreen(Screen::Servers),
            ),
            (
                "goto-settings",
                "Settings",
                "Appearance, workspace, providers, Jira and remote",
                "g s",
                OmniIcon::Name(IconName::Settings),
                OmniAction::OpenScreen(Screen::Settings),
            ),
            (
                "goto-setup",
                "Provider setup",
                "Install and connect Claude, Codex and Antigravity",
                "g a",
                OmniIcon::Name(IconName::Bot),
                OmniAction::OpenScreen(Screen::Setup),
            ),
        ];
        if has_session {
            pages.extend([
                (
                    "goto-changes",
                    "Review changes",
                    "Git diff, staging and commits for the current session",
                    "g d",
                    OmniIcon::Name(IconName::File),
                    OmniAction::OpenScreen(Screen::Changes),
                ),
                (
                    "goto-pr",
                    "Pull request",
                    "Review threads on the session's linked pull request",
                    "",
                    OmniIcon::PullRequest,
                    OmniAction::OpenScreen(Screen::PullRequest),
                ),
                (
                    "goto-model",
                    "Model, effort and access",
                    "Switch the current session's model or permission mode",
                    "g m",
                    OmniIcon::Name(IconName::Settings2),
                    OmniAction::OpenScreen(Screen::Model),
                ),
                (
                    "goto-session",
                    "Session details",
                    "Rename, MCP servers and session metadata",
                    "g e",
                    OmniIcon::Name(IconName::Info),
                    OmniAction::OpenScreen(Screen::Session),
                ),
                (
                    "goto-handoff",
                    "Handoff session",
                    "Continue this session on another provider",
                    "",
                    OmniIcon::Name(IconName::ArrowRight),
                    OmniAction::OpenScreen(Screen::Handoff),
                ),
            ]);
        }
        if searching {
            pages.push((
                "goto-design",
                "Design system",
                "Live gallery of palette roles, tokens and components",
                "g y",
                OmniIcon::Name(IconName::Palette),
                OmniAction::OpenScreen(Screen::DesignSystem),
            ));
        }
        let mut page_hits = Vec::new();
        for (id, title, subtitle, shortcut, icon, action) in pages {
            if id == "goto-pull-requests" && !self.view.may_call(methods::PR_INBOX) {
                continue;
            }
            if id == "goto-tickets" && !self.view.may_call(methods::TICKETS_PROVIDERS) {
                continue;
            }
            if let Some(rank) = match_rank(query, title, &[title, subtitle, shortcut, "open go to"])
            {
                page_hits.push(OmniItem {
                    id: id.into(),
                    section: OmniSection::GoTo,
                    title: title.into(),
                    subtitle: subtitle.into(),
                    badge: shortcut.into(),
                    key_prefix: String::new(),
                    icon,
                    action,
                    rank,
                });
            }
        }
        page_hits.sort_by_key(|hit| std::cmp::Reverse(hit.rank));
        items.extend(page_hits.into_iter().take(FILTERED_CAP));

        // 7. Settings, by the words their own page searches
        if searching {
            let mut hits: Vec<_> = self
                .omni
                .settings
                .iter()
                .filter_map(|setting| {
                    let rank = match_rank(
                        query,
                        setting.title,
                        &[
                            setting.title,
                            setting.description,
                            setting.keywords,
                            setting.section.label(),
                        ],
                    )?;
                    Some(OmniItem {
                        id: format!("setting-{}", setting.id),
                        section: OmniSection::Settings,
                        title: setting.title.into(),
                        subtitle: format!("Settings → {}", setting.section.label()),
                        badge: String::new(),
                        key_prefix: String::new(),
                        icon: OmniIcon::Name(IconName::Settings),
                        action: OmniAction::OpenSetting(setting.section, setting.title),
                        rank,
                    })
                })
                .collect();
            hits.sort_by_key(|hit| std::cmp::Reverse(hit.rank));
            items.extend(hits.into_iter().take(FILTERED_CAP));
        }

        items.extend(self.omni_project_commands(query));

        // Sort into canonical section order while preserving intra-section ranking.
        items.sort_by_key(|item| {
            OmniSection::ALL
                .iter()
                .position(|s| *s == item.section)
                .unwrap_or(usize::MAX)
        });
        items
    }

    /// The saved commands of the project the session on screen works in, and
    /// where they are edited once that is searched for.
    fn omni_project_commands(&self, query: &str) -> Vec<OmniItem> {
        let Some(commands) = { self.session_on_screen() }.and_then(|id| self.session_commands(id))
        else {
            return Vec::new();
        };
        let item = |id, title: String, subtitle, icon, action, rank| OmniItem {
            id,
            section: OmniSection::Commands,
            title,
            subtitle,
            badge: String::new(),
            key_prefix: String::new(),
            icon,
            action,
            rank,
        };
        let mut hits = Vec::new();
        for (ix, (run, command)) in commands.list.into_iter().enumerate() {
            let words = [&command.name, &command.command, "run project command"];
            if let Some(rank) = match_rank(query, &command.name, &words) {
                hits.push(item(
                    format!("command-{ix}"),
                    command.name,
                    command.command,
                    OmniIcon::Play,
                    OmniAction::RunCommand(run),
                    rank,
                ));
            }
        }
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.rank));
        hits.truncate(FILTERED_CAP);
        const EDIT: &str = "Edit project commands";
        let words = [EDIT, "save add change a command run dev server script"];
        if !query.is_empty()
            && let Some(rank) = match_rank(query, EDIT, &words)
        {
            hits.push(item(
                "command-edit".into(),
                EDIT.into(),
                self.project_name(&commands.project),
                OmniIcon::Name(IconName::Settings),
                OmniAction::EditCommands(commands.project),
                rank,
            ));
        }
        hits
    }

    fn omni_sessions(&self, query: &str, cap: usize) -> Vec<OmniItem> {
        let p = self.palette();
        let mut session_hits = Vec::new();
        for session in self
            .view
            .sessions
            .roster
            .iter()
            .filter(|s| !self.archived(s.id.as_str()))
            .filter(|s| !self.omni.beside || self.may_open_beside(s.id.as_str()))
        {
            let title = self.session_title(session);
            let folder = folder_of(session.cwd.as_str());
            let provider = session.provider.as_str();
            let status = self.status_of(session, p).0;
            if let Some(rank) = match_rank(
                query,
                &title,
                &[&title, &folder, session.cwd.as_str(), provider, status],
            )
            // A pasted session id (or its first 8+ characters) finds it;
            // shorter fragments of an id would match almost anything.
            .or_else(|| id_matches(session.id.as_str(), query).then_some(4))
            {
                let badge = if self.session_on_screen() == Some(session.id.as_str()) {
                    "Current".into()
                } else {
                    status.to_owned()
                };
                session_hits.push(OmniItem {
                    id: format!("session-{}", session.id),
                    section: OmniSection::Sessions,
                    title,
                    subtitle: folder,
                    badge,
                    key_prefix: String::new(),
                    icon: OmniIcon::Provider(session.provider.clone()),
                    action: if self.omni.beside {
                        OmniAction::OpenBeside(session.id.clone())
                    } else {
                        OmniAction::SelectSession(session.id.clone())
                    },
                    rank,
                });
            }
        }
        session_hits.sort_by_key(|hit| std::cmp::Reverse(hit.rank));
        session_hits.truncate(cap);
        session_hits
    }

    /// Commands that otherwise only have a shortcut or a place of their own.
    fn omni_commands(&self, query: &str, cx: &App) -> Vec<OmniItem> {
        let zoom: [Act; 3] = [
            |this, window, cx| {
                let next = wks_native::shell::navigation::step_interface_scale(
                    this.settings.interface_scale,
                    1,
                );
                this.set_interface_scale(next, window, cx)
            },
            |this, window, cx| {
                let next = wks_native::shell::navigation::step_interface_scale(
                    this.settings.interface_scale,
                    -1,
                );
                this.set_interface_scale(next, window, cx)
            },
            |this, window, cx| this.set_interface_scale(100, window, cx),
        ];
        let [larger, smaller, reset] = zoom;
        let vim = if self.settings.vim_navigation {
            "Turn off Vim navigation"
        } else {
            "Turn on Vim navigation"
        };
        let has_session = self.selected_session().is_some();
        let assistant = format!("Open {}", self.assistant_name());
        let offer = self.move_offer_here();
        let move_on = match offer {
            Some(wks_native::topology::session_move::Offer::Here) => {
                "Continue this session on this computer"
            }
            _ => "Continue this session on another machine",
        };
        let commands: [(&str, &str, &str, &str, IconName, bool, Act); 18] = [
            (
                "open-beside",
                "Open a chat beside this one",
                "split side by side two chats pane column",
                "Ctrl+\\",
                IconName::PanelRight,
                self.splits_on() && has_session,
                Workspace::choose_beside_here,
            ),
            (
                "own-window",
                "Open this chat in its own window",
                "separate move detach pop out monitor",
                "",
                IconName::ExternalLink,
                has_session,
                Workspace::open_in_window_here,
            ),
            (
                "continue-on",
                move_on,
                "move session linked machine computer laptop desktop host",
                "",
                IconName::ArrowRight,
                offer.is_some(),
                Workspace::continue_session_here,
            ),
            (
                "open-assistant",
                &assistant,
                "juno lookout assistant ask fleet what happened",
                "",
                IconName::Bot,
                self.lookout_reachable(),
                |this, _, cx| this.click_lookout(cx),
            ),
            (
                "find-in-chat",
                "Find in this chat",
                "find search messages words conversation",
                "Ctrl+F",
                IconName::Search,
                has_session,
                |this, window, cx| {
                    this.show_screen(Screen::Conversation, window, cx);
                    this.open_find(window, cx);
                },
            ),
            (
                "toggle-browser",
                "Toggle browser",
                "web page preview localhost watch agent recordings",
                "Ctrl+Shift+B",
                IconName::Globe,
                true,
                |this, window, cx| {
                    this.with_chat_in_use(window, cx, |chat, window, cx| {
                        chat.toggle_browser(window, cx)
                    })
                },
            ),
            (
                "own-browser",
                "Open your own browser",
                "web page site localhost separate from the session",
                "",
                IconName::Globe,
                has_session,
                |this, window, cx| {
                    this.with_chat_in_use(window, cx, |chat, window, cx| {
                        chat.show_own_browser(window, cx)
                    })
                },
            ),
            (
                "boards",
                "Boards",
                "pages agents made report screenshots gallery html",
                "",
                IconName::LayoutDashboard,
                self.boards_reachable(),
                |this, _, cx| this.open_board(wks_native::shell::boards::Page::All, cx),
            ),
            (
                "open-editor",
                "Open the editor",
                "files folder browse code",
                "Ctrl+Shift+E",
                IconName::FolderOpen,
                has_session,
                Workspace::open_selected_editor,
            ),
            (
                "search-project",
                "Search in project",
                "find text in files code grep",
                "Ctrl+Shift+F",
                IconName::Search,
                self.chat_in_use().map_or_else(
                    || self.project_search_reachable(),
                    |chat| chat.read(cx).project_search_reachable(),
                ),
                Workspace::open_project_search,
            ),
            (
                "focus-composer",
                "Write a message",
                "focus composer editor type reply",
                "Ctrl+L",
                IconName::SquareTerminal,
                has_session,
                |this, window, cx| this.focus_editor(window, cx),
            ),
            (
                "zoom-in",
                "Larger interface",
                "zoom in bigger scale size",
                "Ctrl++",
                IconName::Plus,
                true,
                larger,
            ),
            (
                "zoom-out",
                "Smaller interface",
                "zoom out scale size",
                "Ctrl+−",
                IconName::Minus,
                true,
                smaller,
            ),
            (
                "zoom-reset",
                "Default interface size",
                "zoom reset scale 100%",
                "Ctrl+0",
                IconName::Undo,
                true,
                reset,
            ),
            (
                "toggle-vim",
                vim,
                "toggle vim keys normal mode shortcuts",
                "",
                IconName::Settings2,
                true,
                |this, _, cx| {
                    this.settings.vim_navigation = !this.settings.vim_navigation;
                    this.save_settings(cx);
                },
            ),
            (
                "usage",
                "Usage",
                "limits accounts quota plan window cost history spend tokens",
                "",
                IconName::Info,
                true,
                |this, _, cx| this.open_usage(cx),
            ),
            (
                "refresh",
                "Refresh sessions",
                "reload update hub",
                "Ctrl+R",
                IconName::Redo,
                true,
                |this, _, cx| this.command(Command::Refresh, cx),
            ),
            (
                "quit",
                "Quit Workspacer",
                "exit close app",
                "Ctrl+Shift+Q",
                IconName::Close,
                true,
                |_, window, cx| window.dispatch_action(Box::new(Quit), cx),
            ),
        ];
        commands
            .into_iter()
            .filter(|command| command.5)
            .filter_map(|(id, title, words, shortcut, icon, _, run)| {
                let rank = match_rank(query, title, &[title, words])?;
                Some(OmniItem {
                    id: format!("action-{id}"),
                    section: OmniSection::Actions,
                    title: title.into(),
                    subtitle: String::new(),
                    badge: shortcut.into(),
                    key_prefix: String::new(),
                    icon: OmniIcon::Name(icon),
                    action: match id {
                        "find-in-chat" | "open-editor" | "search-project" | "focus-composer" => {
                            OmniAction::InChat(run)
                        }
                        _ => OmniAction::Run(run),
                    },
                    rank,
                })
            })
            .collect()
    }

    /// What the chat on screen offers in its right-click menu and nowhere
    /// else for the keyboard.
    fn omni_this_chat(&self, query: &str, cx: &App) -> Vec<OmniItem> {
        use menu::Item;
        let Some(session) = self
            .session_on_screen()
            .and_then(|id| self.view.sessions.roster.iter().find(|s| s.id == id))
        else {
            return Vec::new();
        };
        let root = self.lineage_root(session.id.as_str(), cx);
        // A child a filter hides: what it is listed under is not known.
        let unlisted = !session.parent_session_id.is_empty()
            && !self
                .visible_sessions(cx)
                .into_iter()
                .any(|ix| self.view.sessions.roster[ix].id == session.id);
        let offered = self.session_menu_items(session, &root, cx);
        let title = self.session_title(session);
        offered
            .into_iter()
            .filter_map(|item| {
                let words = match item {
                    Item::Pin | Item::Unpin => "keep at the top",
                    Item::Later(_) => "snooze postpone remind set aside",
                    Item::BringBack => "restore undo later done",
                    Item::Rename => "name title",
                    // By name alone: a word meant for a message may not put
                    // one of these under Enter.
                    Item::Done | Item::Archive | Item::Restore => "",
                    _ => return None,
                };
                if unlisted && item.group() == Item::Pin.group() {
                    return None;
                }
                let label = item.label();
                let rank = match_rank(query, label, &[label, words])?;
                Some(OmniItem {
                    id: format!("chat-{}", item.id()),
                    section: OmniSection::ThisChat,
                    title: label.into(),
                    subtitle: title.clone(),
                    badge: String::new(),
                    key_prefix: String::new(),
                    icon: OmniIcon::Name(crate::ui::sessions::session_menu::icon(item)),
                    action: OmniAction::OnSession(
                        item,
                        session.id.clone(),
                        SessionId::from(root.as_str()),
                    ),
                    rank,
                })
            })
            .collect()
    }

    fn move_omni_cursor(&mut self, step: isize, cx: &mut Context<Self>) {
        let len = self.omni_items(cx).len();
        if len == 0 {
            self.omni.cursor = 0;
            return;
        }
        let current = self.omni.cursor.min(len - 1) as isize;
        let next = (current + step).rem_euclid(len as isize) as usize;
        self.omni.cursor = next;
        // Keep the highlighted item visible inside the scrollable list.
        let top = px(next as f32 * ROW_STEP);
        let view = -self.omni.scroll.offset().y;
        let height = px(320.);
        let next_view = if top < view {
            top
        } else if top + px(ROW_STEP) > view + height {
            top + px(ROW_STEP) - height
        } else {
            view
        };
        self.omni
            .scroll
            .set_offset(gpui::point(gpui::Pixels::ZERO, -next_view));
        cx.notify();
    }

    fn activate_omni_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.omni_items(cx);
        if items.is_empty() {
            return;
        }
        let ix = self.omni.cursor.min(items.len() - 1);
        let action = items[ix].action.clone();
        self.run_omni_action(action, window, cx);
    }

    /// Open the session of a Messages hit, with the find bar at the message.
    pub(in crate::ui) fn open_search_hit(
        &mut self,
        hit: wks_native::sessions::search::SearchHit,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_screen(Screen::Conversation, window, cx);
        let id: SessionId = hit.session_id.as_str().into();
        if self.view.sessions.roster.iter().any(|s| s.id == id) {
            self.go_to_session(id, window, cx);
        } else {
            // Only History knows it: open it as History does.
            self.command(
                Command::OpenRecent(Box::new(Session {
                    id,
                    cwd: hit.cwd.as_str().into(),
                    label: hit.title.clone(),
                    provider: hit.provider.clone(),
                    mode: Some("stopped".into()),
                    ..Default::default()
                })),
                cx,
            );
        }
        if hit.kind == "reference" {
            // An attached issue or pull request: no message says it.
            self.with_chat_in_use(window, cx, |chat, window, cx| {
                chat.composer
                    .update(cx, |input, cx| input.focus(window, cx))
            });
        } else {
            self.with_chat_in_use(window, cx, |chat, window, cx| {
                if !hit.agent.is_empty() {
                    chat.view_child(&hit.session_id, &hit.agent, cx);
                }
                chat.find_hit(hit, query, window, cx)
            });
        }
    }

    fn run_omni_action(&mut self, action: OmniAction, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(action, OmniAction::MoreMessages) {
            self.omni.all_messages = true;
            cx.notify();
            return;
        }
        self.omni.open = false;
        self.omni.pending = None;
        self.omni.searched = None;
        self.omni
            .query
            .update(cx, |input, cx| input.set_value("", window, cx));
        match action {
            OmniAction::NewSession => self.show_new_session(window, cx),
            OmniAction::NewSessionInProject(path) => self.new_agent_in_project(path, window, cx),
            OmniAction::SelectSession(id) => {
                self.show_screen(Screen::Conversation, window, cx);
                self.go_to_session(id.clone(), window, cx);
                // Once it is the open one: a closed Later or Done lists that.
                self.reveal_listed(id.as_str(), cx);
                self.with_chat_in_use(window, cx, |chat, window, cx| {
                    chat.composer
                        .update(cx, |input, cx| input.focus(window, cx))
                });
            }
            OmniAction::OpenBeside(id) => self.open_beside(id.as_str(), window, cx),
            OmniAction::OnSession(item, id, root) => {
                window.focus(&self.focus);
                self.run_session_item(item, id, root, window, cx)
            }
            OmniAction::OpenSearchHit(hit) => {
                let found = self.view.sessions.search.ready();
                let query = found.map_or_else(String::new, |found| found.query.clone());
                self.open_search_hit(hit, &query, window, cx)
            }
            OmniAction::MoreMessages => {}
            OmniAction::OpenFile(path) => self.open_omni_file(path, window, cx),
            OmniAction::OpenScreen(screen) => match screen {
                Screen::Projects | Screen::Settings | Screen::DesignSystem => {
                    self.show_screen(screen, window, cx)
                }
                other if other.of_session() => {
                    self.with_chat_in_use(window, cx, |chat, window, cx| {
                        chat.open_feature(other, window, cx)
                    })
                }
                other => self.open_feature(other, window, cx),
            },
            OmniAction::OpenSettings(section) => {
                self.enter_settings_section(section, cx);
                self.show_screen(Screen::Settings, window, cx);
            }
            OmniAction::NewTicket => self.new_ticket(window, cx),
            OmniAction::OpenTicket(key) => self.show_ticket(key, window, cx),
            OmniAction::OpenUrl(url) => {
                if url.starts_with("https://") || url.starts_with("http://") {
                    cx.open_url(&url);
                }
                window.focus(&self.focus);
            }
            OmniAction::ToggleTerminal => self.with_chat_in_use(window, cx, |chat, window, cx| {
                chat.toggle_terminal(window, cx)
            }),
            OmniAction::RunCommand(run) => self.with_chat_in_use(window, cx, |chat, window, cx| {
                chat.run_in_chat(&run, window, cx)
            }),
            OmniAction::EditCommands(project) => self.edit_project_commands(project, window, cx),
            OmniAction::InChat(command) => self.with_chat_in_use(window, cx, |chat, window, cx| {
                window.focus(&chat.focus);
                command(chat, window, cx)
            }),
            OmniAction::OpenSetting(section, title) => {
                self.open_setting(section, title, window, cx)
            }
            OmniAction::Run(command) => {
                window.focus(&self.focus);
                command(self, window, cx)
            }
            OmniAction::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                self.save_settings(cx);
                window.focus(&self.focus);
            }
        }
        cx.notify();
    }

    pub(in crate::ui) fn render_omni_palette(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.omni.open {
            return None;
        }
        let p = self.palette();
        let query = self.omni.query.read(cx).value().trim().to_owned();
        let items = self.omni_items(cx);
        let cursor = if items.is_empty() {
            0
        } else {
            self.omni.cursor.min(items.len() - 1)
        };
        let remote_loading = !query.is_empty()
            && (self.omni.pending.is_some()
                || self.view.workspace.ticket_search.is_loading()
                || self.view.workspace.pr_search.is_loading()
                || self.view.sessions.search.is_loading()
                || self.view.workspace.file_search.is_loading());
        let searched = Words::new(&query);
        let found = self.view.sessions.search.ready();
        let missing =
            (found.filter(|found| found.query == query)).and_then(|found| found.missing.clone());
        let is_short = items.is_empty() && !query.is_empty() && !searched.is_enough();
        let missing = missing.or_else(|| {
            (is_short && self.view.may_call(methods::SESSIONS_SEARCH)).then(|| TOO_SHORT.to_owned())
        });
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last_section: Option<OmniSection> = None;
        for (ix, item) in items.into_iter().enumerate() {
            if last_section != Some(item.section) {
                last_section = Some(item.section);
                rows.push(
                    div()
                        .px_2()
                        .pt(px(if ix == 0 { 2. } else { 8. }))
                        .pb_1()
                        .child(overline(item.section.heading(), p))
                        .into_any_element(),
                );
            }
            let selected = ix == cursor;
            let selector = format!("omni-item-{}", item.id);
            let action = item.action.clone();
            let icon_el: AnyElement = match item.icon {
                OmniIcon::Name(name) => Icon::new(name)
                    .size(px(icon_size::MD))
                    .text_color(rgb(if selected { p.accent } else { p.muted }))
                    .flex_shrink_0()
                    .into_any_element(),
                OmniIcon::Ticket => crate::ui::workspace::tickets::icon()
                    .size(px(icon_size::MD))
                    .text_color(rgb(if selected { p.accent } else { p.muted }))
                    .flex_shrink_0()
                    .into_any_element(),
                OmniIcon::PullRequest => crate::ui::workspace::pull_request::icon()
                    .size(px(icon_size::MD))
                    .text_color(rgb(if selected { p.accent } else { p.muted }))
                    .flex_shrink_0()
                    .into_any_element(),
                OmniIcon::Port => crate::ui::sessions::servers::icon()
                    .size(px(icon_size::MD))
                    .text_color(rgb(if selected { p.accent } else { p.muted }))
                    .flex_shrink_0()
                    .into_any_element(),
                OmniIcon::Play => crate::ui::sessions::project_commands::play()
                    .size(px(icon_size::MD))
                    .text_color(rgb(if selected { p.accent } else { p.muted }))
                    .flex_shrink_0()
                    .into_any_element(),
                OmniIcon::Provider(provider) => chrome::provider_glyph(&provider, icon_size::MD, p),
            };
            rows.push(
                div()
                    .id(("omni-row", ix))
                    .debug_selector(move || selector.clone())
                    .px_2()
                    .py_2()
                    .rounded(px(p.control_radius))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(rgb(p.selected)))
                    .hover(|d| d.bg(rgb(p.selected)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            let action = match action.clone() {
                                OmniAction::SelectSession(id)
                                    if event.modifiers().secondary() && this.splits_on() =>
                                {
                                    OmniAction::OpenBeside(id)
                                }
                                action => action,
                            };
                            this.run_omni_action(action, window, cx)
                        }),
                    )
                    .child(icon_el)
                    .when(!item.key_prefix.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .font_family(mono_font())
                                .text_size(px(scale::META))
                                .text_color(rgb(if selected { p.accent } else { p.text }))
                                .child(item.key_prefix),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(scale::BODY))
                                    .font_weight(if selected {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(rgb(p.text))
                                    .child(match item.section {
                                        OmniSection::Messages => {
                                            let mark = gpui::HighlightStyle {
                                                background_color: Some(chrome::tonal(
                                                    p,
                                                    alpha::RULE,
                                                )),
                                                ..Default::default()
                                            };
                                            let marks = searched.places(&item.title).into_iter();
                                            gpui::StyledText::new(item.title)
                                                .with_highlights(marks.map(|at| (at, mark)))
                                                .into_any_element()
                                        }
                                        _ => item.title.into_any_element(),
                                    }),
                            )
                            .when(!item.subtitle.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(scale::CAPTION))
                                        .text_color(rgb(p.muted))
                                        .child(item.subtitle),
                                )
                            }),
                    )
                    .when(!item.badge.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(radius::TAG))
                                .bg(chrome::tonal(p, alpha::SUBTLE))
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(item.badge),
                        )
                    })
                    .into_any_element(),
            );
        }
        let body: AnyElement = if rows.is_empty() {
            div()
                .debug_selector(|| "omni-empty".into())
                .py_8()
                .px_4()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(if self.omni.beside && query.is_empty() {
                    "There is no other session to open.".to_owned()
                } else if remote_loading {
                    "Searching…".to_owned()
                } else {
                    format!("Nothing matches “{query}”.")
                })
                .into_any_element()
        } else {
            div()
                .id("omni-results")
                .debug_selector(|| "omni-results".into())
                .track_scroll(&self.omni.scroll)
                .overflow_y_scroll()
                .max_h(px(360.))
                .p_2()
                .flex()
                .flex_col()
                .children(rows)
                .into_any_element()
        };
        let card = div()
            .id("omni-palette")
            .debug_selector(|| "omni-palette".into())
            .occlude()
            .w_full()
            .max_w(px(620.))
            .flex()
            .flex_col()
            .rounded(px(p.panel_radius))
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .shadow(chrome::floating_shadow(p))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.move_omni_cursor(-1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.move_omni_cursor(1, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(if remote_loading {
                        brand_spinner(icon_size::MD, p).into_any_element()
                    } else {
                        Icon::new(IconName::Search)
                            .size(px(icon_size::LG))
                            .text_color(rgb(p.muted))
                            .into_any_element()
                    })
                    .child(
                        div()
                            .debug_selector(|| "omni-input".into())
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.omni.query).appearance(false)),
                    )
                    .child(keycap("Esc", p)),
            )
            .child(body)
            .children(missing.map(|missing| {
                div()
                    .debug_selector(|| "omni-missing".into())
                    .px_3()
                    .py_2()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(missing)
            }))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("↑↓ navigate · Enter open · Esc close")
                    .child(if self.omni.beside {
                        "Sessions".to_owned()
                    } else {
                        self.omni_scopes(cx)
                    }),
            );
        // Sit the search field around eye level (~22% down) rather than hugging
        // the title bar. The card stays top-anchored so it doesn't jump as the
        // result list grows, and the offset shrinks on short windows so the
        // full-height card (~480px) still fits.
        let viewport_h = window.viewport_size().height;
        let top = (viewport_h * 0.22)
            .min((viewport_h - px(480.)).max(px(24.)))
            .max(px(24.));
        Some(
            gpui::deferred(
                div()
                    .id("omni-scrim")
                    .debug_selector(|| "omni-scrim".into())
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_start()
                    .justify_center()
                    .pt(top)
                    .px_4()
                    .bg(chrome::tonal(p, alpha::FAINT))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.close_omni(window, cx);
                        }),
                    )
                    .child(card),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod id_tests {
    use super::id_matches;

    #[test]
    fn only_a_long_enough_id_prefix_matches() {
        let id = "7f3c2a91-4b0e-4c1d-9a55-0d2e8f6b1c42";
        assert!(id_matches(id, "7f3c2a91"));
        assert!(id_matches(id, " 7F3C2A91-4B0E "));
        assert!(id_matches(id, id));
        assert!(!id_matches(id, "7f3c2a9"));
        assert!(!id_matches(id, "4b0e-4c1d"));
        assert!(!id_matches(id, "42"));
    }
}
