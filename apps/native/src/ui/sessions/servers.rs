//! Running servers: which ports the sessions' and terminals' programs listen
//! on, beside the chat and on a page of their own.
use super::*;
use crate::ui::fleet::jobs;
use wks_native::{
    kernel::{SessionId, methods},
    requests::{ContextRequest, SessionsRequest},
    sessions::servers::{Server, Servers},
    topology::federation::host_of,
    workspace::projects::same_dir,
};

pub(in crate::ui) const DESCRIPTION: &str =
    "Ports that programs in your sessions’ folders listen on, on the hub’s machine.";
const EVERY: std::time::Duration = std::time::Duration::from_secs(5);
/// Beside a chat the list is read again each this many [`EVERY`], and as soon
/// as a turn begins or ends or a project command runs.
const QUIET: u32 = 6;

pub(in crate::ui) fn icon() -> Icon {
    Icon::empty().path("lucide/ethernet-port.svg")
}

/// Keeping the list fresh while something shows it.
#[derive(Default)]
pub(in crate::ui) struct Watch {
    poll: Option<Task<()>>,
    /// Looks since the last read.
    waited: u32,
    /// Something may have started a server.
    pub soon: bool,
    /// The chat on screen, and whether its agent was working.
    seen: Option<(SessionId, bool)>,
}

impl Workspace {
    fn can_list_servers(&self) -> bool {
        !self.demo && self.view.shell.connected && self.view.may_call(methods::SESSIONS_SERVERS)
    }

    pub(in crate::ui) fn watch_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Here, not at the next look: a turn can be over by then.
        let now = self.selected_session().map(|s| (s.id.clone(), s.working()));
        if self.extras.servers.seen != now {
            self.extras.servers.seen = now;
            self.extras.servers.soon = true;
        }
        if self.extras.servers.poll.is_some() || !self.can_list_servers() {
            return;
        }
        // Also after a lost connection, whose list may be old.
        self.extras.servers.soon = true;
        self.extras.servers.poll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let on = this.update_in(cx, |this, window, cx| {
                    if !this.can_list_servers() {
                        this.extras.servers.poll = None;
                        return false;
                    }
                    if window.is_window_active() && this.servers_due() {
                        this.read_servers(cx);
                    }
                    true
                });
                if !on.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// Whether what is on screen needs the list read again.
    fn servers_due(&mut self) -> bool {
        let slot = &self.view.sessions.servers;
        if slot.is_loading() || self.new_session {
            return false;
        }
        if self.screen == Screen::Servers {
            return true;
        }
        if self.screen != Screen::Conversation {
            return false;
        }
        let watch = &mut self.extras.servers;
        watch.waited += 1;
        std::mem::take(&mut watch.soon) || watch.waited >= QUIET
    }

    pub(in crate::ui) fn read_servers(&mut self, cx: &mut Context<Self>) {
        self.extras.servers.waited = 0;
        // Not `request`: that clears the page's notice.
        self.command(
            Command::Request(ContextRequest::Sessions(SessionsRequest::Servers)),
            cx,
        );
    }

    /// The servers of `session`, for the tools beside its chat.
    pub(in crate::ui) fn session_servers(&self, session: &str) -> Vec<Server> {
        let list = self.view.sessions.servers.value.as_deref();
        list.map(|servers| servers.of(session).into_iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The session a server leads to: whose agent started it, whose terminal
    /// it runs in, else the first at work in its folder.
    fn server_session(&self, server: &Server) -> Option<&Session> {
        let terminal = server.terminal.as_deref().and_then(|shell| {
            { self.view.sessions.terminals.iter() }
                .find(|(_, terminal)| terminal.shell.as_deref() == Some(shell))
                .map(|(key, _)| key.as_str())
        });
        let owner = server.session.as_ref().map(SessionId::as_str);
        let roster = &self.view.sessions.roster;
        { owner.into_iter().chain(terminal) }
            .chain(server.sessions.iter().map(SessionId::as_str))
            .find_map(|id| roster.iter().find(|s| s.id.as_str() == id))
    }

    /// Whose the server is, in words.
    fn server_owner(&self, server: &Server) -> String {
        if let Some(command) = &server.command {
            return format!("Project command “{command}”");
        }
        let title = self.server_session(server).map(|s| self.session_title(s));
        match (&server.session, &server.terminal, title) {
            (Some(_), _, Some(title)) => format!("Started by {title}"),
            (Some(_), _, None) => "Started by a session that is gone".into(),
            (None, Some(_), _) => "In a terminal".into(),
            (None, None, _) => "Found by its folder".into(),
        }
    }

    pub(in crate::ui) fn render_servers(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let slot = &self.view.sessions.servers;
        let page = div().flex().flex_col().gap_3();
        let failure = slot.failure();
        let Some(servers) = slot.value.as_deref() else {
            return page.child(match failure {
                Some(error) => {
                    chrome::notice_line(error.to_owned(), chrome::Tone::Error, p).into_any_element()
                }
                None => {
                    chrome::notice_line("Loading…", chrome::Tone::Loading, p).into_any_element()
                }
            });
        };
        let failure =
            failure.map(|error| chrome::notice_line(error.to_owned(), chrome::Tone::Error, p));
        if servers.rows.is_empty() {
            return page.children(failure).child(
                jobs::jobs_state(
                    IconName::Info,
                    "No servers are running",
                    "When an agent, a terminal or a project command starts one, it shows up here with its port.",
                    p.muted,
                    p,
                )
                .debug_selector(|| "servers-empty".into()),
            );
        }
        page.children(failure)
            .children(self.server_folders(servers, cx))
    }

    fn server_folders(&self, servers: &Servers, cx: &mut Context<Self>) -> Vec<Div> {
        let p = self.palette();
        let mut ix = 0;
        { servers.by_folder().into_iter() }
            .map(|(folder, rows)| {
                let here = { self.view.sessions.roster.iter() }.find(|s| {
                    host_of(s.id.as_str()).is_none() && same_dir(s.cwd.as_str(), &folder)
                });
                let tree = here.is_some_and(|s| !s.project_cwd.is_empty());
                let name = here.map_or_else(
                    || self.project_name(&folder),
                    |session| self.session_project_name(session),
                );
                let title = if tree {
                    format!("{name} · worktree {}", chrome::project_label(&folder))
                } else {
                    name
                };
                let rows: Vec<_> = { rows.into_iter() }
                    .map(|server| {
                        ix += 1;
                        self.render_server(ix - 1, server, cx)
                    })
                    .collect();
                chrome::card(p)
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(scale::BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(mono_font())
                                    .text_size(px(scale::CAPTION))
                                    .text_color(rgb(p.muted))
                                    .child(folder),
                            ),
                    )
                    .children(rows)
            })
            .collect()
    }

    fn render_server(&self, ix: usize, server: &Server, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let (address, url) = (server.address(), server.url());
        let session = self.server_session(server).map(|s| s.id.clone());
        // The session that started it, not one that is only in its folder. One
        // that has ended has no browser.
        let starter = { server.session.clone() }.filter(|id| {
            self.view
                .sessions
                .roster
                .iter()
                .any(|s| s.id == *id && !s.stopped())
        });
        let copied = address.clone();
        div()
            .debug_selector(move || format!("server-{ix}"))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(px(56.))
                    .flex_shrink_0()
                    .font_family(mono_font())
                    .text_size(px(scale::BODY))
                    .text_color(rgb(p.accent))
                    .child(server.port.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(scale::META))
                            .child(server.program.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(format!(
                                "{} · process {}",
                                self.server_owner(server),
                                server.pid
                            )),
                    )
                    .when(server.exposed, |d| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.warning))
                                .child("Other machines on the network can reach it"),
                        )
                    }),
            )
            .when_some(session, |d, id| {
                d.child(
                    self.button_style(
                        SharedString::from(format!("server-session-{ix}")),
                        "Session",
                        true,
                        false,
                    )
                    .debug_selector(move || format!("server-session-{ix}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_screen(Screen::Conversation, window, cx);
                        this.go_to_session(id.clone(), window, cx);
                    })),
                )
            })
            .child(
                self.button_style(
                    SharedString::from(format!("server-open-{ix}")),
                    "Open",
                    true,
                    false,
                )
                .debug_selector(move || format!("server-open-{ix}"))
                // In its session's browser, or the user's own when no session
                // started it.
                .on_click(cx.listener(move |this, _, window, cx| match &starter {
                    Some(id) => this.open_in_session_browser(id.clone(), &url, window, cx),
                    None => this.open_in_own_browser(&url, window, cx),
                })),
            )
            .child(
                self.icon_button(
                    SharedString::from(format!("server-copy-{ix}")),
                    "Copy the address",
                    IconName::Copy,
                    true,
                )
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copied.clone()));
                }),
            )
    }
}
