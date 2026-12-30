//! Asking before closing the app ends work: agents its own engine runs that
//! are mid-turn or wait on the user, and commands still running in its
//! terminals. Work on another hub goes on without this app, so it is never
//! asked about.
use super::*;
use gpui::deferred;

/// What a close would end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct Ending {
    /// Agents in a turn, by title.
    pub working: Vec<String>,
    /// Agents that wait on an approval or an answer.
    pub waiting: Vec<String>,
    /// Commands in terminals.
    pub jobs: Vec<String>,
    /// All of it can be left running instead.
    pub keepable: bool,
}

/// The question a close asks, and how to look for what it would end.
pub(in crate::ui) struct Closing {
    /// Looks at the terminals this process owns.
    pub running: Box<dyn Fn() -> Vec<String>>,
    /// Whether a close stops agents, and whether it need not.
    pub stops_agents: Box<dyn Fn() -> Option<bool>>,
    /// What is being asked about.
    pub asking: Option<Ending>,
    /// The question's own, while it is asked.
    pub focus: Option<FocusHandle>,
}

impl Default for Closing {
    fn default() -> Self {
        Self {
            running: Box::new(wks_native::embedded::running_terminal_jobs),
            stops_agents: Box::new(wks_native::embedded::closing_stops_agents),
            asking: None,
            focus: None,
        }
    }
}

/// "npm", "npm and vim", "npm, vim and 2 more".
fn listed(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, two, rest @ ..] => format!("{one}, {two} and {} more", rest.len()),
    }
}

impl Ending {
    fn agents(&self) -> usize {
        self.working.len() + self.waiting.len()
    }

    fn title(&self) -> &'static str {
        match (self.agents(), self.jobs.len()) {
            (0, 1) => "A terminal is still running a command",
            (0, _) => "Terminals are still running commands",
            (1, _) => "An agent is not done",
            _ => "Agents are not done",
        }
    }

    /// Who is at what, a line each.
    fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for (names, one, many) in [
            (&self.working, "is working", "are working"),
            (&self.waiting, "is waiting for you", "are waiting for you"),
        ] {
            if !names.is_empty() {
                let verb = if names.len() == 1 { one } else { many };
                lines.push(format!("{} {verb}.", listed(names)));
            }
        }
        match (self.agents(), self.jobs.is_empty()) {
            (0, _) => lines.push(format!("Closing Workspacer ends {}.", listed(&self.jobs))),
            (_, false) => lines.push(format!("Terminals are running {}.", listed(&self.jobs))),
            _ => {}
        }
        lines
    }
}

impl Workspace {
    /// What closing now would end; `None` when nothing is at work.
    fn closing_ends(&self) -> Option<Ending> {
        let jobs = (self.extras.closing.running)();
        let mut ending = Ending {
            jobs,
            ..Default::default()
        };
        if let Some(keepable) = (self.extras.closing.stops_agents)() {
            ending.keepable = keepable;
            // A session of another machine's hub goes on there. An archived
            // one was put away: its agent is ending.
            let ours = self.view.sessions.roster.iter().filter(|session| {
                wks_native::topology::federation::host_of(session.id.as_str()).is_none()
                    && !self.archived(session.id.as_str())
            });
            for session in ours {
                if session.approval.is_some() || session.questions.is_some() {
                    ending.waiting.push(self.session_title(session).to_string());
                } else if session.working() {
                    ending.working.push(self.session_title(session).to_string());
                }
            }
        }
        (ending.agents() > 0 || !ending.jobs.is_empty()).then_some(ending)
    }

    /// Whether closing must wait for the user: something is still at work,
    /// and the window now asks about it.
    pub(in crate::ui) fn ask_before_closing(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ending) = self.closing_ends() else {
            return false;
        };
        self.extras.closing.asking = Some(ending);
        window.activate_window();
        // Drawn as high as the question, it would lie over it.
        self.put_omni_away(window, cx);
        // Escape answers Cancel, wherever the focus was.
        window.focus(&self.focus);
        cx.notify();
        true
    }

    /// The keyboard is the question's while it is asked: Tab goes round its
    /// answers, and nothing behind it is pressed.
    pub(in crate::ui) fn hold_closing_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closing = &mut self.extras.closing;
        if closing.asking.is_none() {
            if let Some(focus) = closing.focus.take()
                && focus.contains_focused(window, cx)
            {
                window.focus(&self.focus);
            }
            return;
        }
        let focus = closing.focus.get_or_insert_with(|| cx.focus_handle());
        if !focus.is_focused(window) && !focus.contains_focused(window, cx) {
            window.focus(focus);
        }
    }

    /// Escape, Cancel or Keep open. `false` when nothing was being asked.
    pub(in crate::ui) fn keep_open(&mut self, cx: &mut Context<Self>) -> bool {
        let asked = self.extras.closing.asking.take().is_some();
        if asked {
            cx.notify();
        }
        asked
    }

    /// The question was answered with closing.
    fn close_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_open(cx);
        // Unsaved edits are a question of their own.
        if self.confirm_unsaved_close(window, cx) {
            self.close_main_window(window, cx);
        }
    }

    pub(in crate::ui) fn render_closing(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let ending = self.extras.closing.asking.as_ref()?;
        let focus = self.extras.closing.focus.as_ref()?;
        let p = self.palette();
        let agents = ending.agents();
        let (cancel, stop) = match agents {
            0 => ("Keep open", "Close anyway"),
            1 => ("Cancel", "Stop it"),
            _ => ("Cancel", "Stop them"),
        };
        let keep = (agents > 0 && ending.keepable).then_some(match agents {
            1 => "Keep it running",
            _ => "Keep them running",
        });
        let lines = ending.lines().into_iter().chain(keep.map(|_| {
            let goes_on = if agents == 1 {
                "it goes on"
            } else {
                "they go on"
            };
            let minutes = wks_native::embedded::agents_kept_minutes();
            format!(
                "Kept running, {goes_on} while Workspacer is closed, for up to {minutes} minutes."
            )
        }));
        let card = div()
            .debug_selector(|| "closing-jobs".into())
            .track_focus(focus)
            .occlude()
            .w(px(460.))
            .max_w(gpui::relative(0.9))
            .p_5()
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .text_color(rgb(p.text))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(scale::HEADING))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(ending.title()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .children(lines),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        self.button("closing-keep", cancel, true)
                            .debug_selector(|| "closing-keep".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.keep_open(cx);
                            })),
                    )
                    .children(keep.map(|label| {
                        self.button("closing-detach", label, true)
                            .debug_selector(|| "closing-detach".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                wks_native::embedded::keep_agents_through_restart();
                                this.close_anyway(window, cx);
                            }))
                    }))
                    .child(
                        self.danger_button("closing-close", stop, true)
                            .debug_selector(|| "closing-close".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_anyway(window, cx);
                            })),
                    ),
            );
        Some(
            deferred(
                div()
                    .id("closing-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(gpui::Hsla::from(rgb(p.shadow)).opacity(0.45))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(card),
            )
            .with_priority(3),
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_close_says_who_is_at_what() {
        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let ending = super::Ending {
            working: names(&["docs"]),
            waiting: names(&["api", "web"]),
            jobs: names(&["npm"]),
            keepable: true,
        };
        assert_eq!(ending.title(), "Agents are not done");
        assert_eq!(
            ending.lines(),
            [
                "docs is working.",
                "api and web are waiting for you.",
                "Terminals are running npm."
            ]
        );
        let jobs = super::Ending {
            jobs: names(&["npm"]),
            ..Default::default()
        };
        assert_eq!(jobs.title(), "A terminal is still running a command");
        assert_eq!(jobs.lines(), ["Closing Workspacer ends npm."]);
    }

    #[test]
    fn the_commands_are_named_and_a_long_list_is_counted() {
        let names = |n: usize| {
            ["npm", "vim", "top", "ssh"][..n]
                .iter()
                .map(|s| s.to_string())
        };
        let listed = |n| super::listed(&names(n).collect::<Vec<_>>());
        assert_eq!(listed(1), "npm");
        assert_eq!(listed(2), "npm and vim");
        assert_eq!(listed(4), "npm, vim and 2 more");
    }
}
