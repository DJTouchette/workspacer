//! Asking before closing the app ends a command still running in a terminal.
//! Only terminals this app's own engine runs end with it (see
//! [`wks_native::embedded::running_terminal_jobs`]).
use super::*;
use gpui::deferred;

/// The commands a close would end, and how to look for them.
pub(in crate::ui) struct Closing {
    /// Looks at the terminals this process owns.
    pub running: Box<dyn Fn() -> Vec<String>>,
    /// The commands being asked about; empty while nothing is asked.
    pub asking: Vec<String>,
}

impl Default for Closing {
    fn default() -> Self {
        Self {
            running: Box::new(wks_native::embedded::running_terminal_jobs),
            asking: Vec::new(),
        }
    }
}

/// "npm", "npm and vim", "npm, vim and 2 more".
fn listed(jobs: &[String]) -> String {
    match jobs {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, two, rest @ ..] => format!("{one}, {two} and {} more", rest.len()),
    }
}

impl Workspace {
    /// Whether closing must wait for the user: a terminal still runs a
    /// command, and the window now asks about it.
    pub(in crate::ui) fn ask_about_terminal_jobs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let jobs = (self.extras.closing.running)();
        if jobs.is_empty() {
            return false;
        }
        self.extras.closing.asking = jobs;
        window.activate_window();
        // Escape answers Keep open, wherever the focus was.
        window.focus(&self.focus);
        cx.notify();
        true
    }

    /// Escape or Keep open. `false` when nothing was being asked.
    pub(in crate::ui) fn keep_open(&mut self, cx: &mut Context<Self>) -> bool {
        let asked = !std::mem::take(&mut self.extras.closing.asking).is_empty();
        if asked {
            cx.notify();
        }
        asked
    }

    pub(in crate::ui) fn render_closing(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let jobs = &self.extras.closing.asking;
        if jobs.is_empty() {
            return None;
        }
        let p = self.palette();
        let title = match jobs.len() {
            1 => "A terminal is still running a command",
            _ => "Terminals are still running commands",
        };
        let card = div()
            .debug_selector(|| "closing-jobs".into())
            .occlude()
            .w(px(420.))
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
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(format!("Closing Workspacer ends {}.", listed(jobs))),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        self.button("closing-keep", "Keep open", true)
                            .debug_selector(|| "closing-keep".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.keep_open(cx);
                            })),
                    )
                    .child(
                        self.danger_button("closing-close", "Close anyway", true)
                            .debug_selector(|| "closing-close".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.keep_open(cx);
                                // Unsaved edits are a question of their own.
                                if this.confirm_unsaved_close(window, cx) {
                                    this.close_main_window(window, cx);
                                }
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
