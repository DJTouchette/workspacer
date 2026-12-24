//! Work cards: a run of adjacent tool calls as one overview card, following the
//! desktop WorkCard. A summary header (steps, files, commands, +/−, duration)
//! sits above one-line steps; clicking a step opens its input/output in place.
use super::*;
use crate::ui::conversation::decisions;
use crate::ui::workspace::file_viewer;
use gpui::AnyElement;
use gpui_component::{Icon, IconName};
use std::ops::Range;
use std::rc::Rc;
use wks_native::{
    conversation::presentation::Tool,
    conversation::tool_preview,
    conversation::transcript::Row,
    conversation::turn_work::{self, Folds, TurnWork},
    sessions::child_agents::ChildAgent,
};

/// Older steps beyond this stay behind an "earlier steps" toggle.
const VISIBLE_STEPS: usize = 6;

/// The turns Simplified chat gives a line, which of them are open, and the view they
/// were read from.
#[derive(Default)]
pub(in crate::ui) struct FoldsHeld {
    view: std::sync::Weak<View>,
    folds: Rc<Folds>,
    open: Vec<bool>,
}

fn category_icon(tool: &Tool) -> IconName {
    match tool.category() {
        "Edit" => IconName::Replace,
        "Read" => IconName::File,
        "Command" | "Code" => IconName::SquareTerminal,
        "Search" => IconName::Search,
        _ if tool.name.to_ascii_lowercase().contains("web") => IconName::Globe,
        _ => IconName::Settings,
    }
}

pub(in crate::ui) fn spinner(size: f32) -> AnyElement {
    let turn = motion::looping(std::time::Duration::from_millis(800), 0.);
    Icon::new(IconName::LoaderCircle)
        .size(px(size))
        .transform(gpui::Transformation::rotate(gpui::percentage(turn)))
        .into_any_element()
}

impl Workspace {
    fn toggle_tool(&mut self, identity: String, expanded: bool, cx: &mut Context<Self>) {
        if !self
            .view
            .conversation
            .transcript
            .rows
            .iter()
            .any(|r| tools::identity(r) == identity)
        {
            return;
        }
        self.pause_follow();
        let anchor = self.scroll_anchor();
        self.tool_expansion.insert(identity, !expanded);
        let count = self.view.conversation.transcript.rows.len();
        self.list.splice(0..count, count);
        self.list.scroll_to(anchor);
        cx.notify();
    }

    pub(in crate::ui) fn toggle_open(
        &mut self,
        key: String,
        default: bool,
        cx: &mut Context<Self>,
    ) {
        if self.chat.open.len() > 2048 {
            self.chat.open.clear();
        }
        self.pause_follow();
        let anchor = self.scroll_anchor();
        let value = self.chat.open.entry(key).or_insert(default);
        *value = !*value;
        let count = self.view.conversation.transcript.rows.len();
        self.list.splice(0..count, count);
        self.list.scroll_to(anchor);
        cx.notify();
    }

    /// `round_top`/`round_bottom` give the hover fill the card's corners;
    /// overflow clipping is rectangular, so a square fill would poke out.
    fn render_step(
        &mut self,
        row: &Arc<Row>,
        (round_top, round_bottom): (bool, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let tool = row.tool.as_ref().expect("tool row");
        let denied = row.decision.as_deref().filter(|d| d.denied());
        let session = self.chat_owner();
        let identity = tools::identity(row);
        let element_key = format!("{session}-{identity}");
        let expanded = self
            .tool_expansion
            .get(&identity)
            .copied()
            .unwrap_or(tool.is_error && denied.is_none());
        let preview = self.step_previews.get(&element_key, [row], || {
            tool_preview::parse(
                &tool.name,
                &tool.input,
                tool.complete.then_some(tool.output.as_str()),
            )
        });
        let cwd = self
            .selected_session()
            .map(|s| s.cwd.as_str().trim_end_matches('/').to_owned())
            .unwrap_or_default();
        let target = if tool.category() == "Skill" {
            tool.target()
        } else if preview.target == preview.title {
            String::new()
        } else if !cwd.is_empty()
            && let Some(relative) = preview.target.strip_prefix(&format!("{cwd}/"))
        {
            relative.to_owned()
        } else {
            preview.target.clone()
        };
        let duration = match (row.timestamp_ms, tool.completed_at_ms) {
            (Some(start), Some(end)) if end >= start => Some(timing::duration_label(end - start)),
            _ => None,
        };
        let mono = gpui_component::Theme::global(cx).mono_font_family.clone();
        let note = denied.and_then(|d| decisions::decision_note(d, p));
        let key = row.key;
        let radius = px((p.panel_radius - 1.).max(0.));
        let header = div()
            .id(SharedString::from(format!("{element_key}-step")))
            .when(round_top, |d| d.rounded_t(radius))
            .when(round_bottom && !expanded && note.is_none(), |d| {
                d.rounded_b(radius)
            })
            .debug_selector(move || format!("tool-toggle-{key}"))
            .px_3()
            .py(px(6.))
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.selected)))
            .child(
                Icon::new(category_icon(tool))
                    .size(px(icon_size::MD))
                    .flex_shrink_0()
                    .text_color(rgb(if tool.is_error { p.error } else { p.muted })),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(px(320.))
                    .truncate()
                    .text_size(px(scale::META))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.text))
                    .child(preview.title.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono)
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(target),
            )
            .when(preview.added > 0, |d| {
                d.child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.success))
                        .child(format!("+{}", preview.added)),
                )
            })
            .when(preview.removed > 0, |d| {
                d.child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.error))
                        .child(format!("−{}", preview.removed)),
                )
            })
            .children(
                row.decision
                    .as_deref()
                    .map(|d| decisions::decision_chip(d, p)),
            )
            .when(tool.is_error && denied.is_none(), |d| {
                d.child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.error))
                        .child("Failed"),
                )
            })
            .when_some(duration, |d, label| {
                d.child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.disabled))
                        .child(label),
                )
            })
            .when(!tool.complete && !tool.is_error && denied.is_none(), |d| {
                d.child(div().text_color(rgb(p.busy)).child(spinner(12.)))
            })
            .child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(12.))
                .flex_shrink_0()
                .text_color(rgb(p.disabled)),
            )
            .on_click(
                cx.listener(move |this, _, _, cx| this.toggle_tool(identity.clone(), expanded, cx)),
            );
        let mut step = div().flex().flex_col().child(header);
        // Under the title it is about, whatever the step's own details do.
        step = step.children(note.map(|note| note.pl(px(33.)).pr_3().pb_2()));
        if expanded {
            step = step.child(tools::details(
                &preview,
                tool,
                &element_key,
                (p, self.settings.twelve_hour_clock),
                cx.entity().downgrade(),
                window,
                cx,
            ));
            if row.truncated {
                step = step.child(
                    div()
                        .px_3()
                        .pb_2()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.warning))
                        .child("Tool content was clipped to the retained-history limit."),
                );
            }
            let input = tool.value();
            if let Some(path) = input["file_path"]
                .as_str()
                .or_else(|| input["path"].as_str())
            {
                let cwd = self
                    .selected_session()
                    .map(|s| s.cwd.as_str())
                    .unwrap_or("");
                let link = file_viewer::tool_link(
                    cwd,
                    wks_native::conversation::links::tool_line(&input),
                    path,
                );
                step = step.child(div().px_3().pb_2().child(self.file_button(
                    &format!("live:{session}:{key}-file"),
                    link,
                    path,
                    cx,
                )));
            }
        }
        step
    }

    pub(in crate::ui) fn render_work_card(
        &mut self,
        span: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let view = self.view.clone();
        let rows = &view.conversation.transcript.rows;
        let session = self.chat_owner();
        let card_key = format!("work:{session}:{}", tools::identity(&rows[span.start]));
        let summary = self
            .work_summaries
            .get(&card_key, rows.range(span.clone()), || {
                tool_preview::summarize_work(rows.range(span.clone()).map(AsRef::as_ref))
            });
        let steps = span.len();
        let open = summary.failed > 0
            || summary.denied > 0
            || steps == 1
            || self.chat.open.get(&card_key).copied().unwrap_or(true);
        let earlier_key = format!("{card_key}:earlier");
        let show_earlier = self.chat.open.get(&earlier_key).copied().unwrap_or(false);
        let hidden = if show_earlier {
            0
        } else {
            span.len().saturating_sub(VISIBLE_STEPS)
        };
        let radius = px((p.panel_radius - 1.).max(0.));
        let mut card = div()
            .debug_selector(|| "tool-activity-group".into())
            .w_full()
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(gpui::Hsla::from(rgb(p.surface)).opacity(0.6))
            .overflow_hidden()
            .flex()
            .flex_col();
        // A single call needs no header: its step row is the whole overview.
        if steps > 1 {
            let status = if summary.running > 0 {
                div().text_color(rgb(p.busy)).child(spinner(13.))
            } else if summary.failed > 0 {
                div()
                    .text_color(rgb(p.error))
                    .child(Icon::new(IconName::TriangleAlert).size(px(icon_size::MD)))
            } else {
                div()
                    .text_color(rgb(p.success))
                    .child(Icon::new(IconName::Check).size(px(icon_size::MD)))
            };
            let toggle_key = card_key.clone();
            card = card.child(
                div()
                    .id(SharedString::from(format!("{card_key}-header")))
                    .debug_selector(|| "work-card-toggle".into())
                    .rounded_t(radius)
                    .when(!open, |d| d.rounded_b(radius))
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.selected)))
                    .child(status)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(scale::META))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child(format!("{steps} steps")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child(summary.text.clone()),
                    )
                    .when(summary.added > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.success))
                                .child(format!("+{}", summary.added)),
                        )
                    })
                    .when(summary.removed > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.error))
                                .child(format!("−{}", summary.removed)),
                        )
                    })
                    .when(summary.running > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.busy))
                                .child(format!("{} running", summary.running)),
                        )
                    })
                    .when(summary.failed > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.error))
                                .child(format!("{} failed", summary.failed)),
                        )
                    })
                    .when(summary.denied > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.error))
                                .child(format!("{} denied", summary.denied)),
                        )
                    })
                    .when_some(summary.duration_ms, |d, ms| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.disabled))
                                .child(timing::duration_label(ms)),
                        )
                    })
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(12.))
                        .text_color(rgb(p.disabled)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_open(toggle_key.clone(), true, cx)
                    })),
            );
        }
        if open {
            let mut list = div()
                .flex()
                .flex_col()
                .when(steps > 1, |d| d.border_t_1().border_color(rgb(p.border)));
            if hidden > 0 {
                list = list.child(
                    div()
                        .id(SharedString::from(format!("{card_key}-earlier")))
                        .px_3()
                        .py(px(5.))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(p.selected)))
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(match hidden {
                            1 => "1 earlier step".to_owned(),
                            n => format!("{n} earlier steps"),
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_open(earlier_key.clone(), false, cx)
                        })),
                );
            }
            let shown = rows.range(span.start + hidden..span.end);
            let last = shown.len().saturating_sub(1);
            for (n, row) in shown.enumerate() {
                list = list.child(self.render_step(row, (steps == 1, n == last), window, cx));
            }
            card = card.child(list);
        }
        card
    }

    /// Whether the conversation in the chat has a turn under way (or one that
    /// waits on an answer), and whether it is at work right now.
    pub(super) fn turn_under_way(&self) -> (bool, bool) {
        match &self.view.sessions.child {
            Some(target) => {
                let agents = &self.child_ui.agents;
                agents
                    .by_tool
                    .values()
                    .flatten()
                    .chain(&agents.unanchored)
                    .find(|child| child.id == target.agent.as_str())
                    .map_or((false, false), |child| {
                        (child.running() || child.needs_you(), child.running())
                    })
            }
            None => self.selected_session().map_or((false, false), |s| {
                (s.working() || s.blocked(), s.working())
            }),
        }
    }

    /// The turns as Simplified chat shows them; `None` with it off.
    fn turn_lines(&self) -> Option<std::cell::Ref<'_, FoldsHeld>> {
        if !self.settings.simplified_chat {
            return None;
        }
        self.read_turn_lines();
        Some(self.folds.borrow())
    }

    /// The turn row `ix` folds into in Simplified chat, and whether it is open.
    pub(in crate::ui) fn fold_of(&self, ix: usize) -> Option<(Rc<Folds>, usize, bool)> {
        let held = self.turn_lines()?;
        let turn = held.folds.of(ix)?;
        Some((held.folds.clone(), turn, held.open[turn]))
    }

    /// Row `ix` is a call that only left a reaction, or part of a turn that did
    /// nothing else. Inside work opened to read whole, it shows with the rest.
    pub(in crate::ui) fn hides(&self, ix: usize) -> bool {
        self.turn_lines().is_some_and(|held| held.folds.hides(ix))
            && !self.group_of(ix).is_some_and(|mut span| {
                span.any(|ix| self.fold_of(ix).is_some_and(|(_, _, open)| open))
            })
    }

    /// The turn whose line stands on row `ix`, and whether it is open.
    pub(in crate::ui) fn line_at(&self, ix: usize) -> Option<(Rc<Folds>, usize, bool)> {
        let held = self.turn_lines()?;
        let turn = held.folds.line(ix)?;
        Some((held.folds.clone(), turn, held.open[turn]))
    }

    fn read_turn_lines(&self) {
        let mut held = self.folds.borrow_mut();
        if !std::ptr::eq(held.view.as_ptr(), Arc::as_ptr(&self.view)) {
            let transcript = &self.view.conversation.transcript;
            let folds = turn_work::fold_turns(transcript, self.turn_under_way().0);
            let prefix = format!("turn:{}:", self.chat_owner());
            let opened: std::collections::BTreeSet<&str> = self
                .chat
                .open
                .range(prefix.clone()..)
                .map_while(|(key, open)| Some((key.strip_prefix(&prefix)?, *open)))
                .filter_map(|(mark, open)| open.then_some(mark))
                .collect();
            let open = folds
                .turns
                .iter()
                .map(|turn| {
                    !opened.is_empty()
                        && transcript
                            .rows
                            .range(turn.rows.clone())
                            .any(|row| opened.contains(tools::identity(row).as_str()))
                })
                .collect();
            *held = FoldsHeld {
                view: Arc::downgrade(&self.view),
                folds: Rc::new(folds),
                open,
            };
        }
    }

    fn toggle_turn(&mut self, row: u64, cx: &mut Context<Self>) {
        let view = self.view.clone();
        let rows = &view.conversation.transcript.rows;
        let Some((folds, turn, open)) = rows
            .iter()
            .position(|r| r.key == row)
            .and_then(|ix| self.fold_of(ix))
        else {
            return;
        };
        let turn = &folds.turns[turn];
        let owner = self.chat_owner();
        let mark = |row: &Row| format!("turn:{owner}:{}", tools::identity(row));
        if open {
            for row in rows.range(turn.rows.clone()) {
                self.chat.open.remove(&mark(row));
            }
        } else {
            // A call's id outlives a reload, and an earlier page that puts
            // other rows first.
            let row = rows
                .range(turn.rows.clone())
                .find(|row| row.tool.is_some())
                .unwrap_or(&rows[turn.first]);
            self.chat.open.insert(mark(row), true);
        }
        self.folds.take();
        self.pause_follow();
        let anchor = self.scroll_anchor();
        self.list.splice(0..rows.len(), rows.len());
        self.list.scroll_to(anchor);
        cx.notify();
    }

    /// Whether the line over the turn already says how long the reply of row
    /// `key` took.
    pub(in crate::ui) fn worked_says_took(&self, key: u64) -> bool {
        self.turn_lines().is_some_and(|held| {
            let mut turns = held.folds.turns.iter();
            turns.any(|turn| turn.reply == Some(key))
        })
    }

    /// Simplified chat: "Worked for 4 min" in place of a turn's work, which
    /// opens to it as it reads without Simplified chat. Over a plain reply it
    /// only says the time: no arrow, and no click.
    pub(in crate::ui) fn render_worked_line(
        &self,
        turn: &TurnWork,
        open: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let working = turn.live && self.view.shell.connected && self.turn_under_way().1;
        let clock = (self.view.sessions.child.is_none())
            .then_some(self.view.sessions.selected.as_ref())
            .flatten()
            .and_then(|id| self.turn_clocks.get(id.as_str()));
        let label = turn_work::worked_label(turn.worked_ms(
            working.then(timing::now_ms),
            clock.and_then(|clock| clock.active_since()),
            clock.into_iter().flat_map(|clock| {
                clock
                    .completed
                    .iter()
                    .map(|turn| (turn.started_ms, turn.ended_ms))
            }),
        ));
        let key = self.view.conversation.transcript.rows[turn.first].key;
        let selector = format!("work-line:{label}");
        div()
            .id(SharedString::from(format!(
                "work-line-{}-{key}",
                self.chat_owner()
            )))
            .debug_selector(|| "work-line".into())
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(scale::META))
            .text_color(rgb(p.muted))
            .children((working || turn.opens).then(|| {
                // As wide as the spinner, so the label stays put when the
                // work ends.
                div()
                    .w(px(22.))
                    .flex()
                    .justify_center()
                    .flex_shrink_0()
                    .child(if working {
                        brand_spinner(10., p).debug_selector(|| "work-line-working".into())
                    } else {
                        div().debug_selector(|| "work-line-arrow".into()).child(
                            Icon::new(if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(icon_size::XS)),
                        )
                    })
            }))
            .child(div().debug_selector(move || selector).child(label))
            .when(turn.opens, |line| {
                line.cursor_pointer()
                    .hover(move |s| s.text_color(rgb(p.text)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_turn(key, cx)))
            })
    }

    /// What a folded row still shows: a denial with its note, and a subagent
    /// that waits on you.
    pub(in crate::ui) fn render_folded_row(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let tool = row.tool.as_ref()?;
        if let Some(decision) = row.decision.as_deref().filter(|d| d.denied()) {
            let call = tool_preview::parse(&tool.name, &tool.input, None);
            let what = Some((call.title, call.target));
            let line = decisions::decision_line(decision, what, None, self.palette(), cx);
            return Some(line.pl(px(40.)));
        }
        self.child_ui
            .agents
            .by_tool
            .get(&tool.id)
            .is_some_and(|children| children.iter().any(ChildAgent::needs_you))
            .then(|| self.render_message(row, "live", false, window, cx))
    }
}
