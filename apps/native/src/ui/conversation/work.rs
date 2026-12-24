//! Work cards: a run of adjacent tool calls as one overview card, following the
//! desktop WorkCard. A summary header (steps, files, commands, +/−, duration)
//! sits above one-line steps; clicking a step opens its input/output in place.
use super::*;
use crate::ui::conversation::decisions;
use crate::ui::workspace::file_viewer;
use gpui::AnyElement;
use gpui_component::{Icon, IconName};
use std::ops::Range;
use wks_native::{
    conversation::presentation::Tool, conversation::tool_preview, conversation::transcript::Row,
};

/// Older steps beyond this stay behind an "earlier steps" toggle.
const VISIBLE_STEPS: usize = 6;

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

    /// An assistant note between calls in a merged turn card, aligned with
    /// the step titles so the card reads as one narrated piece of work.
    fn render_note(
        &mut self,
        row: &Row,
        session: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let key = row.key;
        div()
            .debug_selector(move || format!("work-note-{key}"))
            .pl(px(33.))
            .pr_3()
            .py(px(6.))
            // A note introduces the calls after it, so it opens a new section.
            .border_t_1()
            .border_color(gpui::Hsla::from(rgb(p.border)).opacity(0.5))
            .text_size(px((self.settings.text_size as f32 - 1.).max(11.)))
            .child(self.render_markdown(
                &format!("work-note:{session}:{key}"),
                &row.text,
                window,
                cx,
            ))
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
        // Merged turns interleave assistant notes; only calls count as steps.
        let steps = rows
            .range(span.clone())
            .filter(|r| r.tool.is_some())
            .count();
        if self.settings.simple_chat {
            return self.render_work_line(span, &card_key, steps, &summary, window, cx);
        }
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
        let hidden_steps = rows
            .range(span.start..span.start + hidden)
            .filter(|r| r.tool.is_some())
            .count();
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
                        .child(match hidden_steps {
                            0 => "Earlier notes".to_owned(),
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
                list = list.child(if row.tool.is_some() {
                    self.render_step(row, (steps == 1, n == last), window, cx)
                } else {
                    self.render_note(row, &session, window, cx)
                });
            }
            card = card.child(list);
        }
        card
    }

    /// Simple mode: a run of work as one quiet line, closed until asked for,
    /// failed or not. While it runs the line says what is happening now, so a
    /// long turn changes in place instead of growing.
    fn render_work_line(
        &mut self,
        span: Range<usize>,
        card_key: &str,
        steps: usize,
        summary: &tool_preview::WorkSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let view = self.view.clone();
        let rows = &view.conversation.transcript.rows;
        let session = self.chat_owner();
        let open_key = format!("{card_key}:simple");
        let open = self.chat.open.get(&open_key).copied().unwrap_or(false);
        let last = &rows[span.end - 1];
        let live = span.end == rows.len()
            && view.shell.connected
            && self.selected_session().is_some_and(|s| s.working());
        let (label, detail) = if live {
            match &last.tool {
                Some(tool) if !tool.complete => {
                    let now = self.step_previews.get(
                        &format!("{session}-{}", tools::identity(last)),
                        [last],
                        || tool_preview::parse(&tool.name, &tool.input, None),
                    );
                    let target = if now.target == now.title {
                        String::new()
                    } else {
                        now.target.clone()
                    };
                    (now.title.clone(), target)
                }
                None if last.role == "Thinking" => ("Thinking".into(), String::new()),
                _ => ("Working".into(), summary.text.clone()),
            }
        } else if steps > 0 {
            let steps = match steps {
                1 => "1 step".into(),
                n => format!("{n} steps"),
            };
            (steps, summary.text.clone())
        } else if rows.range(span.clone()).any(|r| r.role == "Thinking") {
            let thought = rows
                .get(span.end)
                .and_then(|next| Some(next.timestamp_ms? - rows[span.start].timestamp_ms?))
                .filter(|ms| (1_000..3_600_000).contains(ms))
                .map(|ms| format!("Thought for {}", timing::duration_label(ms)))
                .unwrap_or_else(|| "Thought".into());
            (thought, String::new())
        } else {
            ("Plan updated".into(), String::new())
        };
        let toggle_key = open_key.clone();
        let count = |text: String, color| div().flex_shrink_0().text_color(rgb(color)).child(text);
        let selector = format!("work-line:{label}");
        let line = div()
            .id(SharedString::from(format!("{open_key}-toggle")))
            .debug_selector(|| "work-line".into())
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .text_size(px(scale::META))
            .text_color(rgb(p.muted))
            .cursor_pointer()
            .hover(move |s| s.text_color(rgb(p.text)))
            .child(
                // As wide as the spinner, so the label stays put when the
                // work ends (and lines up with a thinking line's).
                div()
                    .w(px(22.))
                    .flex()
                    .justify_center()
                    .flex_shrink_0()
                    .child(if live && !open {
                        brand_spinner(10., p)
                    } else {
                        div().child(
                            Icon::new(if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(icon_size::XS)),
                        )
                    }),
            )
            .child(
                div()
                    .debug_selector(move || selector)
                    .flex_shrink_0()
                    .max_w(px(320.))
                    .truncate()
                    .child(label),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(p.disabled))
                    .child(detail),
            )
            .when(summary.added > 0, |d| {
                d.child(count(format!("+{}", summary.added), p.success))
            })
            .when(summary.removed > 0, |d| {
                d.child(count(format!("−{}", summary.removed), p.error))
            })
            .when(summary.failed > 0, |d| {
                d.child(
                    count(format!("{} failed", summary.failed), p.error)
                        .debug_selector(|| "work-line-failed".into()),
                )
            })
            .when_some(summary.duration_ms.filter(|_| !live), |d, ms| {
                d.child(count(timing::duration_label(ms), p.disabled))
            })
            .on_click(
                cx.listener(move |this, _, _, cx| this.toggle_open(toggle_key.clone(), false, cx)),
            );
        let mut body = div().w_full().flex().flex_col().child(line);
        if !open {
            // A closed line folds work away, never a denial and its note.
            let denials: Vec<_> = rows
                .range(span.clone())
                .filter_map(|row| {
                    let (tool, decision) = (row.tool.as_ref()?, row.decision.as_deref()?);
                    decision.denied().then(|| {
                        let call = tool_preview::parse(&tool.name, &tool.input, None);
                        decisions::decision_line(
                            decision,
                            Some((call.title, call.target)),
                            None,
                            p,
                            cx,
                        )
                        .pl(px(40.))
                    })
                })
                .collect();
            return body.children(denials);
        }
        let earlier_key = format!("{card_key}:earlier");
        let hidden = if self.chat.open.get(&earlier_key).copied().unwrap_or(false) {
            0
        } else {
            span.len().saturating_sub(VISIBLE_STEPS)
        };
        let mut card = div()
            .debug_selector(|| "tool-activity-group".into())
            .mt_1()
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(gpui::Hsla::from(rgb(p.surface)).opacity(0.6))
            .overflow_hidden()
            .flex()
            .flex_col();
        if hidden > 0 {
            card = card.child(
                div()
                    .id(SharedString::from(format!("{card_key}-earlier")))
                    .debug_selector(|| "work-line-earlier".into())
                    .px_3()
                    .py(px(5.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.selected)))
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(format!("{hidden} earlier"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_open(earlier_key.clone(), false, cx)
                    })),
            );
        }
        let shown = rows.range(span.start + hidden..span.end);
        let end = shown.len() - 1;
        for (n, row) in shown.enumerate() {
            card = card.child(if row.tool.is_some() {
                self.render_step(row, (n == 0 && hidden == 0, n == end), window, cx)
            } else if tool_preview::is_note(row) {
                self.render_note(row, &session, window, cx)
            } else {
                // Thinking and plan changes, as they look on their own.
                self.render_message(row, "live", false, window, cx)
            });
        }
        body = body.child(card);
        body
    }
}
