//! A project's saved commands from the chat: run in the session's folder from
//! the live rail or the command palette, and shown docked under the
//! conversation in place of the session's own shell.
use super::*;
use wks_native::{
    kernel::{SessionId, methods},
    sessions::terminal::{self as term, SavedRun},
    workspace::{
        project_commands::ProjectCommand,
        projects::{project_key, same_dir},
    },
};

const MENU_WIDTH: f32 = 280.;
const MENU_HEIGHT: f32 = 320.;

pub(in crate::ui) fn play() -> Icon {
    Icon::empty().path("lucide/play.svg")
}

/// The commands `session` can run, each in the folder that session works in.
#[derive(Clone)]
pub(in crate::ui) struct SessionCommands {
    pub project: String,
    pub list: Vec<(SavedRun, ProjectCommand)>,
}

impl Workspace {
    /// Whether this hub runs saved commands for this client.
    pub(in crate::ui) fn can_run_commands(&self) -> bool {
        !self.demo && self.view.shell.connected && self.view.may_call(methods::TERMINALS_RUN)
    }

    /// The saved commands of `session`'s project. `None` where they cannot
    /// run: on a linked machine, in no project, before the session has started.
    pub(in crate::ui) fn session_commands(&self, session: &str) -> Option<SessionCommands> {
        if !self.can_run_commands()
            || wks_native::topology::federation::host_of(session).is_some()
            || self.launch_shown(session).is_some()
        {
            return None;
        }
        let cwd = { self.view.sessions.roster.iter() }
            .find(|s| s.id.as_str() == session)
            .map(|s| project_key(s.cwd.as_str()))
            .filter(|cwd| !cwd.is_empty())?;
        let project = self.project_of_session(session)?;
        let list = self
            .known_project(&project)
            .map(|known| known.commands.commands)
            .unwrap_or_default()
            .into_iter()
            .map(|command| {
                let run = SavedRun {
                    cwd: cwd.clone(),
                    project: project.clone(),
                    name: command.name.clone(),
                };
                (run, command)
            })
            .collect();
        Some(SessionCommands { project, list })
    }

    /// The saved commands with a live terminal in the folder the panel's
    /// session works in, and the one the panel shows.
    pub(in crate::ui) fn docked_runs(&self) -> Vec<SavedRun> {
        let shown = self.terminal.agent.as_ref();
        let Some(cwd) = self
            .selected_session()
            .filter(|_| !self.selected_remote())
            .map(|s| s.cwd.to_string())
        else {
            return Vec::new();
        };
        { self.view.sessions.terminals.iter() }
            .filter_map(|(key, terminal)| {
                let run = SavedRun::of(key.as_str())?;
                let here = terminal.running() && same_dir(&run.cwd, &cwd);
                (here || Some(key) == shown).then_some(run)
            })
            .collect()
    }

    /// Run a saved command under the chat, or show the terminal it still
    /// runs in.
    pub(in crate::ui) fn run_in_chat(
        &mut self,
        run: &SavedRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal.menu = None;
        // The form shows what became of a launch on its way: it stays.
        if self.refuse_remote(cx) || (self.new_session && self.launching()) {
            return;
        }
        let key = run.key();
        let (cols, rows) = self.terminal_grid(&key, cx);
        self.command(
            Command::Terminal(term::Command::Run {
                agent: key,
                cols,
                rows,
            }),
            cx,
        );
        self.extras.servers.soon = true;
        self.dock_run(run, window, cx);
    }

    /// Show a saved command's terminal under the chat. Runs nothing.
    pub(in crate::ui) fn show_run(
        &mut self,
        run: &SavedRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_terminal(&run.key(), &run.cwd, cx);
        self.dock_run(run, window, cx);
    }

    fn dock_run(&mut self, run: &SavedRun, window: &mut Window, cx: &mut Context<Self>) {
        let key = run.key();
        if self.raise_terminal_popout(&key, cx) {
            return;
        }
        self.leave_docked_terminal(&key, cx);
        self.terminal.open = true;
        self.terminal.agent = Some(SessionId::from(key.as_str()));
        self.terminal.run_for = self.view.sessions.selected.clone();
        // What waited for a launch's receipt was that session's own shell.
        self.terminal.deferred = None;
        self.screen = Screen::Conversation;
        self.new_session = false;
        self.focus_docked_terminal(window, cx);
        cx.notify();
    }

    /// Open the settings of `project`, where its commands are edited.
    pub(in crate::ui) fn edit_project_commands(
        &mut self,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal.menu = None;
        let asked = project.clone();
        if self.ask_window(window, cx, move |this, window, cx| {
            this.edit_project_commands(asked, window, cx)
        }) {
            return;
        }
        self.show_screen(Screen::Projects, window, cx);
        if self.screen == Screen::Projects {
            self.open_identity_editor(project, window, cx);
        }
    }

    /// The commands beside the live rail, open from its play button.
    pub(in crate::ui) fn render_commands_menu(
        &self,
        commands: &SessionCommands,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let row = |id: SharedString| {
            let selector = id.to_string();
            chrome::interactive_control(div().id(id), p, true)
                .debug_selector(move || selector)
                .px_2()
                .py_1()
                .rounded(px(p.control_radius))
                .hover(|s| s.bg(rgb(p.selected)))
                .flex()
                .items_center()
                .gap_2()
        };
        let live = |run: &SavedRun| {
            { self.view.sessions.terminals.get(run.key().as_str()) }
                .is_some_and(term::Terminal::running)
        };
        let rows = commands
            .list
            .iter()
            .enumerate()
            .map(|(ix, (run, command))| {
                let (live, run) = (live(run), run.clone());
                row(format!("rail-command-{ix}").into())
                    .child(
                        play()
                            .size(px(icon_size::SM))
                            .flex_shrink_0()
                            .text_color(rgb(p.muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(scale::META))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(command.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(mono_font())
                                    .text_size(px(scale::CAPTION))
                                    .text_color(rgb(p.muted))
                                    .child(command.command.clone()),
                            ),
                    )
                    .when(live, |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child("Terminal open"),
                        )
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.run_in_chat(&run, window, cx)),
                    )
            });
        let project = commands.project.clone();
        div()
            .debug_selector(|| "rail-commands".into())
            .occlude()
            .w(px(MENU_WIDTH))
            .p_1()
            .rounded(px(p.panel_radius))
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .shadow(chrome::floating_shadow(p))
            .text_color(rgb(p.text))
            .on_mouse_down_out(cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                // Its own button closes it by itself.
                if !this
                    .terminal
                    .menu_button
                    .is_some_and(|button| button.contains(&event.position))
                {
                    this.terminal.menu = None;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("rail-commands-list")
                    .max_h(px(MENU_HEIGHT))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .child(div().my_1().h(px(1.)).bg(rgb(p.border)))
            .child(
                row("rail-commands-edit".into())
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child("Edit commands…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_project_commands(project.clone(), window, cx)
                    })),
            )
    }
}
