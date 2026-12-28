//! Design study: what the floating tool rail could hold besides its tools.
//! Each [`RailCard`] is one idea, drawn only from what the client already
//! knows about the session (its row, its checkpoints, its pinned plan).
//! Settings → General → Layout switches between them. Where the chat is too
//! narrow for the chosen one, the plain tool pill stands in.
use super::*;
use crate::ui::sessions::background_tasks::background_count;
use crate::ui::usage::cache;
use gpui_component::tooltip::Tooltip;
use wks_native::conversation::plan as task_plan;
use wks_native::kernel::usage::Window as Limit;
use wks_native::sessions::background_tasks as bg;
use wks_native::shell::navigation::RailCard;
use wks_native::workspace::pull_requests::{Link, Need};

/// A card's width: the eight tools in one row, inside its padding.
const CARD_WIDTH: f32 = 252.;
/// The live rail's width.
const LIVE_WIDTH: f32 = 50.;
/// From the chat's edge to the card, and from the card to the column.
const GAPS: f32 = 20.;
/// Between the live rail and the task list beside it.
const BESIDE: f32 = 8.;
/// The open task list scrolls past this.
const PLAN_HEIGHT: f32 = 300.;
const RING: f32 = 22.;
const BAR: f32 = 4.;
/// Rows of one list a card shows before it says how many more there are.
const ROWS: usize = 3;

fn lucide(name: &'static str) -> Icon {
    Icon::empty().path(name)
}

/// Something worth doing next in this session, and why.
struct Move {
    id: &'static str,
    icon: Icon,
    label: String,
    why: String,
    color: u32,
    does: Does,
}

#[derive(Clone)]
enum Does {
    /// Puts these words in the composer; the user still sends them.
    Ask(String),
    Open(Screen),
    Compact,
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

fn rule(p: Palette) -> Div {
    div().w_full().h(px(1.)).bg(rgb(p.border))
}

/// A track filled to `share` (0 to 1).
fn bar(share: f32, color: u32, p: Palette) -> Div {
    div()
        .w_full()
        .h(px(BAR))
        .rounded_full()
        .overflow_hidden()
        .bg(chrome::tonal(p, alpha::HOVER))
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(rgb(color))
                .w(gpui::relative(share.clamp(0., 1.))),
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

/// One labelled figure.
fn stat(label: &'static str, value: impl IntoElement, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .text_size(px(scale::META))
        .child(div().text_color(rgb(p.muted)).child(label))
        .child(div().text_color(rgb(p.text)).child(value))
}

/// An account window: its share, its reset, and a bar.
fn limit(label: &'static str, window: Limit, p: Palette) -> Option<Div> {
    let pct = window.pct?;
    let left = window
        .resets_at
        .map(|at| at * 1000 - timing::now_ms())
        .filter(|left| *left > 0)
        .map(|left| format!(" · resets in {}", timing::duration_label(left)))
        .unwrap_or_default();
    let color = match pct {
        pct if pct >= 90. => p.error,
        pct if pct >= 75. => p.warning,
        _ => p.accent,
    };
    Some(
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(heading(label, format!("{}%{left}", pct.round()), p))
            .child(bar((pct / 100.) as f32, color, p)),
    )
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
    /// The rail's content as it fits this frame: the chosen card, or the
    /// plain tools where the chat has no room beside its column.
    pub(in crate::ui) fn rail_card(&self) -> RailCard {
        let chosen = self.settings.rail_card;
        let width = match chosen {
            RailCard::Tools => return chosen,
            RailCard::Live => LIVE_WIDTH,
            _ => CARD_WIDTH,
        };
        if self.chat_width >= px(CHAT_WIDTH + 2. * (width + GAPS)) {
            chosen
        } else {
            RailCard::Tools
        }
    }

    /// The chosen card, with the session's tools along its foot.
    pub(super) fn render_rail_card(
        &self,
        card: RailCard,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let Some(session) = self.selected_session().cloned() else {
            return div();
        };
        if card == RailCard::Live {
            return self.render_live_rail(&session, enabled, cx);
        }
        let body = match card {
            RailCard::Vitals => self.render_vitals(&session, enabled, cx),
            RailCard::Ship => self.render_ship(&session, cx),
            RailCard::Work => self.render_in_flight(&session, cx),
            _ => self.render_next(&session, cx),
        };
        div()
            .debug_selector(|| "rail-card".into())
            .occlude()
            .w(px(CARD_WIDTH))
            .max_h_full()
            .rounded(px(p.panel_radius))
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .shadow(chrome::floating_shadow(p))
            .text_color(rgb(p.text))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("rail-card-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body.p_3().flex().flex_col().gap_3()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .p_1()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .justify_center()
                    .child(self.chat_actions(enabled, true, cx).flex_row()),
            )
    }

    /// A full-width action: what it does, and the reason for it.
    fn move_row(&self, next: Move, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = self.palette();
        let does = next.does;
        chrome::interactive_control(div().id(next.id), p, true)
            .debug_selector(move || next.id.into())
            .w_full()
            .px_2()
            .py(px(5.))
            .rounded(px(p.control_radius))
            .bg(chrome::tonal(p, alpha::SUBTLE))
            .hover(|s| s.bg(chrome::tonal(p, alpha::HOVER)))
            .flex()
            .items_center()
            .gap_2()
            .child(
                next.icon
                    .size(px(icon_size::LG))
                    .flex_shrink_0()
                    .text_color(rgb(next.color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(scale::META))
                            .font_weight(FontWeight::MEDIUM)
                            .child(next.label),
                    )
                    .when(!next.why.is_empty(), |d| {
                        d.child(
                            div()
                                .truncate()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(next.why),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| match &does {
                Does::Ask(words) => {
                    let words = words.clone();
                    this.composer.update(cx, |input, cx| {
                        input.insert(words, window, cx);
                        input.focus(window, cx);
                    })
                }
                Does::Open(screen) => this.open_feature(*screen, window, cx),
                Does::Compact => this.act(Action::Compact(String::new()), cx),
            }))
    }

    /// Lines added and removed by the session's recorded turns, and by its
    /// last one with the files it changed.
    #[allow(clippy::type_complexity)]
    pub(in crate::ui) fn rail_changes(
        &self,
        session: &Session,
    ) -> Option<((u64, u64), (u64, u64, u64), usize)> {
        let list = self.view.sessions.checkpoints.ready()?;
        let last = list.turns.last()?;
        (list.session == session.id.as_str()).then(|| {
            (
                (
                    list.turns.iter().map(|t| t.insertions).sum(),
                    list.turns.iter().map(|t| t.deletions).sum(),
                ),
                (last.insertions, last.deletions, last.files),
                list.turns.len(),
            )
        })
    }

    /// What the pull request needs, as things to ask the agent for.
    fn pull_request_moves(&self, link: &Link) -> Vec<Move> {
        let p = self.palette();
        let short = link.short();
        let mut moves: Vec<Move> = link
            .needs()
            .into_iter()
            .map(|need| {
                let color = pull_request::need_color(need, p);
                let (id, icon, label, why, words) = match need {
                    Need::FailingChecks => (
                        "rail-fix-checks",
                        Icon::new(IconName::TriangleAlert),
                        "Fix the failing checks",
                        link.checks
                            .as_ref()
                            .map(|c| c.summary())
                            .unwrap_or_default(),
                        format!("The checks on {short} are failing. Find out why and fix them."),
                    ),
                    Need::ChangesRequested => (
                        "rail-answer-review",
                        lucide("lucide/reply.svg"),
                        "Address the review",
                        match link.unresolved {
                            Some(1) => "1 open comment".into(),
                            Some(n) if n > 0 => format!("{n} open comments"),
                            _ => "Changes requested".into(),
                        },
                        format!("Go through the open review comments on {short} and address them."),
                    ),
                    Need::Conflicts => (
                        "rail-resolve-conflicts",
                        lucide("lucide/git-branch.svg"),
                        "Resolve the conflicts",
                        format!("{} has moved on", link.target_branch),
                        format!("{short} conflicts with {}. Resolve it.", link.target_branch),
                    ),
                };
                Move {
                    id,
                    icon,
                    label: label.into(),
                    why,
                    color,
                    does: Does::Ask(words),
                }
            })
            .collect();
        if moves.is_empty() && !link.ended() {
            moves.push(Move {
                id: "rail-open-pr",
                icon: pull_request::icon(),
                label: format!("Open {short}"),
                why: link.state_label().into(),
                color: p.muted,
                does: Does::Open(Screen::PullRequest),
            });
        }
        moves
    }

    fn rail_can_compact(&self, session: &Session, enabled: bool) -> bool {
        enabled && !session.stopped() && !session.compacting && session.provider.launchable()
    }

    /// 1. Vitals: how much room, money and quota is left.
    fn render_vitals(&self, session: &Session, enabled: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let reading = session.context.reading();
        let pct = reading.map(|r| r.pct.clamp(0., 100.));
        let color = gauge::gauge_color(pct, p);
        let held = match reading.map(|r| (r.tokens, r.window)) {
            Some((Some(tokens), Some(window))) => format!(
                "{} of {}",
                gauge::token_label(tokens),
                gauge::token_label(window)
            ),
            _ => "Not reported yet".into(),
        };
        let now = cache::now();
        let warmth = session.prompt_cache.as_ref().map(|c| {
            if c.cold_at(now) {
                ("Cold".to_owned(), p.accent)
            } else {
                let left = timing::duration_label((c.expires_at - now) / 60_000 * 60_000);
                (
                    format!("Warm for {}", left.trim_end_matches(" 00s")),
                    p.text,
                )
            }
        });
        let limits = &session.limits;
        let windows: Vec<Div> = [
            (
                "5-hour limit",
                Limit {
                    pct: limits.five_hour_pct,
                    resets_at: limits.five_hour_resets_at,
                },
            ),
            (
                "Weekly limit",
                Limit {
                    pct: limits.seven_day_pct,
                    resets_at: limits.seven_day_resets_at,
                },
            ),
        ]
        .into_iter()
        .filter_map(|(label, window)| limit(label, window, p))
        .collect();
        let can_compact = self.rail_can_compact(session, enabled);
        div()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(heading("Context", held, p))
                    .child(
                        div()
                            .text_size(px(scale::TITLE))
                            .line_height(gpui::relative(1.1))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(pct.map_or("—".into(), |pct| format!("{}%", pct.round()))),
                    )
                    .child(bar(pct.unwrap_or(0.) as f32 / 100., color, p)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .when_some(session.telemetry.cost_usd, |d, cost| {
                        d.child(stat("Cost so far", format!("${cost:.2}"), p))
                    })
                    .when_some(session.telemetry.output_tokens, |d, tokens| {
                        d.child(stat(
                            "Written",
                            format!("{} tokens", gauge::token_label(tokens)),
                            p,
                        ))
                    })
                    .when_some(warmth, |d, (text, color)| {
                        d.child(stat(
                            "Prompt cache",
                            div().text_color(rgb(color)).child(text),
                            p,
                        ))
                    }),
            )
            .when(!windows.is_empty(), |d| d.child(rule(p)).children(windows))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        self.button("rail-compact", "Compact", can_compact)
                            .flex_1()
                            .when(can_compact, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| {
                                    this.act(Action::Compact(String::new()), cx)
                                }))
                            }),
                    )
                    .child(self.button("rail-model", "Model…", enabled).flex_1().when(
                        enabled,
                        |d| {
                            d.on_click(cx.listener(|this, _, window, cx| {
                                this.open_feature(Screen::Model, window, cx)
                            }))
                        },
                    )),
            )
    }

    /// 2. Ship: the way from this session's changes to a merged branch.
    fn render_ship(&self, session: &Session, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let changes = self.rail_changes(session);
        let link = session.pull_request.as_ref();
        div()
            .map(|d| match link {
                Some(link) => d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(px(scale::CAPTION))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(pull_request::state_color(link, p)))
                                .child(pull_request::icon().size(px(icon_size::SM)))
                                .child(format!("{} · {}", link.short(), link.state_label())),
                        )
                        .child(
                            div()
                                .text_size(px(scale::BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .child(link.title.clone()),
                        )
                        .children(pull_request::standing(link, p).into_iter().map(
                            |(_, text, color)| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(px(scale::META))
                                    .text_color(rgb(p.prose))
                                    .child(status_dot(color))
                                    .child(div().min_w_0().truncate().child(text))
                            },
                        )),
                ),
                None => d.child(heading("Pull request", "None yet", p)),
            })
            .when_some(changes, |d, (all, last, turns)| {
                let share = all.0 as f32 / (all.0 + all.1).max(1) as f32;
                d.child(rule(p)).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(stat("This session", delta(all.0, all.1, p), p))
                        .child(bar(share, p.success, p).bg(rgb(p.error)))
                        .when(turns > 1, |d| {
                            d.child(stat("Last turn", delta(last.0, last.1, p), p))
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(
                        link.map(|link| self.pull_request_moves(link))
                            .unwrap_or_default()
                            .into_iter()
                            // The rest is said above; Next lists them all.
                            .take(1)
                            .map(|next| self.move_row(next, cx)),
                    )
                    .child(self.move_row(
                        Move {
                            id: "rail-review",
                            icon: lucide("lucide/file-diff.svg"),
                            label: "Review the changes".into(),
                            why: String::new(),
                            color: p.muted,
                            does: Does::Open(Screen::Changes),
                        },
                        cx,
                    )),
            )
    }

    /// 3. In flight: what the agent is on, and what runs beside it.
    fn render_in_flight(&self, session: &Session, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let steps = self.pinned_plan();
        let running: Vec<&bg::Task> = session.tasks.iter().filter(|t| t.running()).collect();
        let failed = session.tasks.iter().filter(|t| t.failed()).count();
        let now = timing::now_ms();
        let quiet = |text: String| {
            div()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        div()
            .map(|d| match steps {
                Some(steps) if !steps.is_empty() => {
                    let (done, total) = task_plan::progress(&steps);
                    // From the step under way: what is done is the bar's.
                    let from = steps
                        .iter()
                        .position(|s| s.status != task_plan::Status::Completed)
                        .unwrap_or(total);
                    let more = (total - from).saturating_sub(ROWS + 1);
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(heading("Tasks", format!("{done} of {total}"), p))
                            .child(bar(done as f32 / total as f32, p.success, p))
                            .children(
                                steps[from..]
                                    .iter()
                                    .take(ROWS + 1)
                                    .map(|step| plan::step_row(step, p, true)),
                            )
                            .when(more > 0, |d| d.child(quiet(format!("{more} more")))),
                    )
                }
                _ => d.child(heading("Tasks", "No list", p)),
            })
            .child(rule(p))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(heading(
                        "Running beside it",
                        match failed {
                            0 => String::new(),
                            n => format!("{n} failed"),
                        },
                        p,
                    ))
                    .when(running.is_empty(), |d| d.child(quiet("Nothing".into())))
                    .children(running.iter().take(ROWS).enumerate().map(|(ix, task)| {
                        let confirming =
                            self.tasks.confirm_stop.as_deref() == Some(task.id.as_str());
                        let elapsed = task
                            .elapsed_ms(now)
                            .map(timing::duration_label)
                            .unwrap_or_default();
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(status_dot(p.busy))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(scale::META))
                                            .child(task.title()),
                                    )
                                    .when(!confirming, |d| {
                                        d.child(quiet(format!("{} · {elapsed}", task.kind.label())))
                                    }),
                            )
                            .child(self.render_stop_control(
                                &task.id,
                                confirming,
                                "rail-task-stop",
                                ix,
                                cx,
                            ))
                    })),
            )
            .child(
                self.button("rail-all-tasks", "All background work", true)
                    .w_full()
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_tasks(window, cx))),
            )
    }

    /// 4. Next: the few things most worth doing now, each with its reason.
    fn render_next(&self, session: &Session, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let mut moves = session
            .pull_request
            .as_ref()
            .map(|link| self.pull_request_moves(link))
            .unwrap_or_default();
        if let Some(task) = session.tasks.iter().find(|t| t.failed()) {
            let title = task.title();
            moves.insert(
                0,
                Move {
                    id: "rail-fix-task",
                    icon: Icon::new(IconName::CircleX),
                    label: "Look into the failed command".into(),
                    why: title.clone(),
                    color: p.error,
                    does: Does::Ask(format!("`{title}` failed. Find out why and fix it.")),
                },
            );
        }
        if let Some((_, (added, removed, files), _)) = self.rail_changes(session) {
            let s = if files == 1 { "" } else { "s" };
            moves.push(Move {
                id: "rail-review-turn",
                icon: lucide("lucide/file-diff.svg"),
                label: "Review the last turn".into(),
                why: format!("{files} file{s} · +{added} −{removed}"),
                color: p.accent,
                does: Does::Open(Screen::Changes),
            });
        }
        if let Some(reading) = session.context.reading().filter(|r| r.pct >= 60.) {
            moves.push(Move {
                id: "rail-next-compact",
                icon: Icon::new(IconName::Minimize),
                label: "Compact the conversation".into(),
                why: format!("Context is {}% full", reading.pct.round()),
                color: p.warning,
                does: Does::Compact,
            });
        }
        let quiet = moves.is_empty();
        div()
            .child(heading("Next", "", p))
            .when(quiet, |d| {
                d.child(
                    div()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.muted))
                        .child("Nothing needs you here."),
                )
            })
            .child(
                div().flex().flex_col().gap_1().children(
                    moves
                        .into_iter()
                        .take(5)
                        .map(|next| self.move_row(next, cx)),
                ),
            )
    }

    /// 5. Live rail: the same pill, its icons carrying their own figures.
    fn render_live_rail(&self, session: &Session, enabled: bool, cx: &mut Context<Self>) -> Div {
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
        let covers =
            self.chat_width < px(CHAT_WIDTH + 2. * (LIVE_WIDTH + BESIDE + CARD_WIDTH + GAPS));
        let listed = steps
            .clone()
            .filter(|steps| self.plan_open(session.id.as_str(), steps, covers));
        // Context stays out: the title's gauge has it.
        let figures = steps.is_some()
            || tasks.is_some()
            || session.pull_request.is_some()
            || self.rail_changes(session).is_some();
        let rail = div()
            .debug_selector(|| "rail-live".into())
            .occlude()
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
            .when_some(self.rail_changes(session), |d, (all, _, turns)| {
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
            .when(figures, |d| {
                d.child(div().w(px(20.)).h(px(1.)).bg(rgb(p.border)))
            })
            .child(self.chat_actions(enabled, true, cx));
        div()
            .relative()
            .children(listed.map(|steps| {
                let (done, total) = task_plan::progress(&steps);
                div()
                    .debug_selector(|| "rail-plan".into())
                    .occlude()
                    .absolute()
                    .top_0()
                    .right(px(LIVE_WIDTH + BESIDE))
                    .w(px(CARD_WIDTH))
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
            .child(rail)
    }
}
