//! The live rail: the session's floating tools, topped by what is going on in
//! it (task list, changes, pull request, background work), drawn only from
//! what the client already knows. Where the chat is too narrow for it, the
//! title keeps the tools and those figures.
use super::*;
use crate::ui::sessions::background_tasks::background_count;
use crate::ui::sessions::{project_commands, servers};
use gpui_component::tooltip::Tooltip;
use wks_native::conversation::plan as task_plan;

/// The task list's width.
const LIST_WIDTH: f32 = 252.;
/// The live rail's width.
const LIVE_WIDTH: f32 = 50.;
/// Between the live rail and the task list beside it.
const BESIDE: f32 = 8.;
/// The open task list scrolls past this.
const PLAN_HEIGHT: f32 = 300.;
const RING: f32 = 22.;

fn lucide(name: &'static str) -> Icon {
    Icon::empty().path(name)
}

fn overline(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .text_size(px(scale::CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(p.muted))
        .child(text.into())
}

/// A small heading with a quiet figure at its right end.
fn heading(text: impl Into<SharedString>, end: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(overline(text, p))
        .child(
            div()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(end.into()),
        )
}

/// `+a −d` in the diff's colours.
fn delta(added: u64, removed: u64, p: Palette) -> Div {
    div()
        .flex()
        .gap_1()
        .font_weight(FontWeight::MEDIUM)
        .child(div().text_color(rgb(p.success)).child(format!("+{added}")))
        .child(div().text_color(rgb(p.error)).child(format!("−{removed}")))
}

/// How much of the task list is done, as a ring.
fn ring(share: f32, color: u32, p: Palette) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let line = px(3.);
            let center = bounds.center();
            let radius = (bounds.size.width - line) / 2.;
            let at = |share: f32| {
                let turn = share * std::f32::consts::TAU;
                gpui::point(
                    center.x + radius * turn.sin(),
                    center.y - radius * turn.cos(),
                )
            };
            let mut arc = |share: f32, color: gpui::Hsla| {
                let mut path = gpui::PathBuilder::stroke(line);
                path.move_to(at(0.));
                // Two halves: an arc of a whole turn has no direction.
                for to in [share.min(0.5), share] {
                    path.arc_to(
                        gpui::point(radius, radius),
                        gpui::px(0.),
                        false,
                        true,
                        at(to),
                    );
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            };
            arc(0.999, chrome::tonal(p, alpha::HOVER));
            if share > 0. {
                arc(share.min(0.999), rgb(color).into());
            }
        },
    )
    .w(px(RING))
    .h(px(RING))
}

impl Workspace {
    /// Lines added and removed by the session's recorded turns, and how many
    /// turns those are.
    pub(in crate::ui) fn rail_changes(&self, session: &Session) -> Option<((u64, u64), usize)> {
        let list = self.view.sessions.checkpoints.ready()?;
        (list.session == session.id.as_str() && !list.turns.is_empty()).then(|| {
            (
                (
                    list.turns.iter().map(|t| t.insertions).sum(),
                    list.turns.iter().map(|t| t.deletions).sum(),
                ),
                list.turns.len(),
            )
        })
    }

    /// The tool pill, its icons carrying their own figures.
    pub(super) fn render_live_rail(
        &self,
        session: &Session,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let cell = |id: &'static str, tip: SharedString| {
            chrome::interactive_control(div().id(id), p, true)
                .debug_selector(move || id.into())
                .w_full()
                .py_1()
                .rounded(px(p.control_radius))
                .hover(|s| s.bg(rgb(p.selected)))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(3.))
                .text_size(px(scale::OVERLINE))
                .line_height(gpui::relative(1.2))
                .font_weight(FontWeight::MEDIUM)
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        };
        let icon = |icon: Icon, color: u32| icon.size(px(icon_size::XL)).text_color(rgb(color));
        let tasks = background_count(session);
        let steps = self.pinned_plan().filter(|steps| !steps.is_empty());
        // Open by itself only where it covers nothing: in the margin beside
        // the column. Elsewhere it waits for a click.
        let covers = self.chat_width < px(CHAT_WIDTH + 2. * (RAIL_ROOM + BESIDE + LIST_WIDTH));
        let listed = steps
            .clone()
            .filter(|steps| self.plan_open(session.id.as_str(), steps, covers));
        let commands = self
            .session_commands(session.id.as_str())
            .filter(|commands| !commands.list.is_empty());
        let picking = { commands.clone() }
            .filter(|_| self.terminal.menu.as_deref() == Some(session.id.as_str()));
        let listed = listed.filter(|_| picking.is_none());
        let ports = self.session_servers(session.id.as_str());
        // Context stays out: the title's gauge has it.
        let figures = steps.is_some()
            || tasks.is_some()
            || commands.is_some()
            || !ports.is_empty()
            || session.pull_request.is_some()
            || self.rail_changes(session).is_some();
        let rail = div()
            .id("rail-live")
            .debug_selector(|| "rail-live".into())
            .occlude()
            // A short window scrolls it rather than losing its foot.
            .min_h_0()
            .overflow_y_scroll()
            .w(px(LIVE_WIDTH))
            .px_1()
            .py_2()
            .rounded(px(LIVE_WIDTH / 2.))
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .shadow(chrome::floating_shadow(p))
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .when_some(steps, |d, steps| {
                let (done, total) = task_plan::progress(&steps);
                let tip = match task_plan::active(&steps) {
                    Some(step) => format!("Tasks: {}", step.label()),
                    None if done == total => "All tasks done".into(),
                    None => format!("{} tasks to do", total - done),
                };
                d.child(
                    cell("rail-live-plan", tip.into())
                        .when(listed.is_some(), |d| d.bg(rgb(p.selected)))
                        .child(ring(done as f32 / total as f32, p.success, p))
                        .child(format!("{done}/{total}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_plan(covers, cx))),
                )
            })
            .when_some(self.rail_changes(session), |d, (all, turns)| {
                d.child(
                    cell(
                        "rail-live-changes",
                        format!("Changes over {turns} turns").into(),
                    )
                    .child(icon(lucide("lucide/file-diff.svg"), p.muted))
                    .child(delta(all.0, all.1, p).flex_col().items_center().gap_0())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_feature(Screen::Changes, window, cx)
                    })),
                )
            })
            .when_some(session.pull_request.as_ref(), |d, link| {
                let color = link
                    .needs()
                    .first()
                    .map_or(pull_request::state_color(link, p), |need| {
                        pull_request::need_color(*need, p)
                    });
                d.child(
                    cell("rail-live-pr", pull_request::chip_tip(link, p).into())
                        .child(icon(pull_request::icon(), color))
                        .child(div().text_color(rgb(color)).child(link.short()))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_feature(Screen::PullRequest, window, cx)
                        })),
                )
            })
            .when_some(tasks, |d, (running, tip)| {
                let color = if running > 0 { p.busy } else { p.muted };
                d.child(
                    cell("rail-live-tasks", tip)
                        .when(self.tasks.open, |d| d.bg(rgb(p.selected)))
                        .child(icon(Icon::new(IconName::LayoutDashboard), color))
                        .child(div().text_color(rgb(color)).child(running.to_string()))
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_tasks(window, cx))),
                )
            })
            .when_some(ports.first().cloned(), |d, first| {
                let (one, port) = (ports.len() == 1, first.port);
                let tip = if one {
                    format!(
                        "{} listens on port {port}. Open it in the browser",
                        first.program
                    )
                } else {
                    let all: Vec<_> = ports.iter().map(|s| s.port.to_string()).collect();
                    format!("Running servers on ports {}", all.join(", "))
                };
                let label = if one { port as usize } else { ports.len() };
                d.child(
                    cell("rail-live-servers", tip.into())
                        .child(icon(servers::icon(), p.success))
                        .child(div().text_color(rgb(p.success)).child(label.to_string()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if one {
                                this.open_in_browser_pane(&first.url(), window, cx)
                            } else {
                                this.open_feature(Screen::Servers, window, cx)
                            }
                        })),
                )
            })
            .when(commands.is_some(), |d| {
                d.child(
                    cell("rail-live-commands", "Run a project command".into())
                        .relative()
                        .when(picking.is_some(), |d| d.bg(rgb(p.selected)))
                        .child(icon(project_commands::play(), p.muted))
                        .child(chrome::measure(
                            cx.entity().downgrade(),
                            |this: &mut Self, bounds, _| {
                                this.terminal.menu_button = Some(bounds);
                                false
                            },
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let open = this.terminal.menu.take().is_some();
                            this.terminal.menu = { this.view.sessions.selected.as_ref() }
                                .filter(|_| !open)
                                .map(ToString::to_string);
                            cx.notify();
                        })),
                )
            })
            .when(figures, |d| {
                d.child(div().w(px(20.)).h(px(1.)).bg(rgb(p.border)))
            })
            .child(self.chat_actions(enabled, true, cx));
        div()
            .relative()
            .max_h_full()
            .flex()
            .flex_col()
            .children(listed.map(|steps| {
                let (done, total) = task_plan::progress(&steps);
                div()
                    .debug_selector(|| "rail-plan".into())
                    .occlude()
                    .absolute()
                    .top_0()
                    .right(px(LIVE_WIDTH + BESIDE))
                    .w(px(LIST_WIDTH))
                    .p_3()
                    .rounded(px(p.panel_radius))
                    .bg(rgb(p.surface))
                    .border_1()
                    .border_color(rgb(p.border))
                    .shadow(chrome::floating_shadow(p))
                    .text_color(rgb(p.text))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(heading("Tasks", format!("{done} of {total}"), p))
                    .child(
                        div()
                            .id("rail-plan-steps")
                            .max_h(px(PLAN_HEIGHT))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .children(steps.iter().map(|step| plan::step_row(step, p, true))),
                    )
            }))
            .children(picking.map(|commands| {
                div()
                    .absolute()
                    .top_0()
                    .right(px(LIVE_WIDTH + BESIDE))
                    .child(self.render_commands_menu(&commands, cx))
            }))
            .child(rail)
    }
}
