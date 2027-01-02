use super::*;
use crate::ui::conversation::decisions;
use crate::ui::workspace::file_viewer;
use gpui::{AnyElement, WeakEntity};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Icon, IconName};
use wks_native::{conversation::tool_preview, conversation::transcript::Row};

pub(in crate::ui) fn identity(row: &Row) -> String {
    row.tool
        .as_ref()
        .filter(|tool| !tool.id.is_empty())
        .map(|tool| match row.id_again {
            true => format!("call:{}:{}", tool.id, row.key),
            false => format!("call:{}", tool.id),
        })
        .unwrap_or_else(|| format!("row:{}", row.key))
}

fn category_icon(category: &str) -> IconName {
    match category {
        "Skill" => IconName::BookOpen,
        "Workflow" => IconName::GalleryVerticalEnd,
        "Subagent" => IconName::Bot,
        "Board" => IconName::LayoutDashboard,
        _ => IconName::Settings,
    }
}

/// Orchestration calls (Skill, Subagent, Workflow) stand alone but share the
/// work-card shell: a tinted bordered card whose header reads like a work
/// step, with the call's extra detail (`extras`) inside the card body.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn card(
    row: &Row,
    session: &str,
    expansion: Option<bool>,
    workspace: WeakEntity<Workspace>,
    appearance: (Palette, bool),
    extras: Vec<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let p = appearance.0;
    let tool = row.tool.as_ref().expect("tool row");
    let origin = wks_native::sessions::child_agents::tool_kind(tool);
    let mut preview = tool_preview::parse(
        &tool.name,
        &tool.input,
        tool.complete.then_some(tool.output.as_str()),
    );
    if matches!(tool.category(), "Skill" | "Subagent" | "Workflow" | "Board") {
        preview.target = tool.target();
    }
    if tool.category() == "Subagent" && preview.description.is_empty() {
        preview.title = "Spawn session".into();
    }
    let denied = row.decision.as_deref().filter(|d| d.denied());
    let expanded = expansion.unwrap_or(tool.is_error && denied.is_none());
    let key = row.key;
    let stable_identity = identity(row);
    let element_key = format!("{session}-{stable_identity}");
    let title = preview.title.clone();
    let subtitle = if preview.target == title {
        String::new()
    } else {
        preview.target.clone()
    };
    let (status, color, icon) = if tool.is_error {
        ("Failed", p.error, IconName::TriangleAlert)
    } else if tool.complete && tool.category() == "Subagent" {
        ("Dispatched", p.success, IconName::Check)
    } else if tool.complete {
        ("Done", p.success, IconName::Check)
    } else {
        ("Running", p.busy, IconName::LoaderCircle)
    };
    let duration = match (row.timestamp_ms, tool.completed_at_ms) {
        (Some(start), Some(end)) if end >= start => Some(timing::duration_label(end - start)),
        _ => None,
    };
    let status_icon = Icon::new(icon).size(px(icon_size::SM));
    let status_icon = if !tool.complete && !tool.is_error {
        let turn = motion::looping(std::time::Duration::from_millis(800), 0.);
        status_icon
            .transform(gpui::Transformation::rotate(gpui::percentage(turn)))
            .into_any_element()
    } else {
        status_icon.into_any_element()
    };
    let lead = match origin {
        Some(origin) => {
            let managed = origin == wks_native::sessions::child_agents::ChildKind::Workspacer;
            div()
                .id(SharedString::from(format!("{element_key}-origin")))
                .flex_shrink_0()
                .debug_selector(move || {
                    if managed {
                        "workspacer-spawn-icon".into()
                    } else {
                        "native-spawn-icon".into()
                    }
                })
                .tooltip(move |window, cx| {
                    Tooltip::new(if managed {
                        "Workspacer spawn"
                    } else {
                        "Provider-native subagent"
                    })
                    .build(window, cx)
                })
                .child(
                    Icon::new(if managed {
                        IconName::Bot
                    } else {
                        IconName::SquareTerminal
                    })
                    .size(px(14.))
                    .text_color(rgb(if tool.is_error {
                        p.error
                    } else {
                        p.accent
                    })),
                )
        }
        None => div()
            .id(SharedString::from(format!("{element_key}-icon")))
            .child(
                Icon::new(category_icon(tool.category()))
                    .size(px(icon_size::LG))
                    .flex_shrink_0()
                    .text_color(rgb(if tool.is_error { p.error } else { p.accent })),
            ),
    };
    let mono = gpui_component::Theme::global(cx).mono_font_family.clone();
    let radius = px((p.panel_radius - 1.).max(0.));
    let note = denied.and_then(|d| decisions::decision_note(d, p));
    let has_body = !extras.is_empty() || row.truncated || expanded || note.is_some();
    let details = expanded.then(|| {
        details(
            &preview,
            tool,
            &element_key,
            appearance,
            workspace.clone(),
            window,
            cx,
        )
    });
    let header = div()
        .id(SharedString::from(format!("{element_key}-toggle")))
        .debug_selector(move || format!("tool-toggle-{key}"))
        .rounded_t(radius)
        .when(!has_body, |d| d.rounded_b(radius))
        .pl_3()
        // Room for the transcript's hover copy button over the right edge.
        .pr(px(40.))
        .py_2()
        .flex()
        .items_center()
        .gap_2()
        .focusable()
        .tab_stop(true)
        .key_context("NativeControl")
        .focus_visible(|s| s.bg(rgb(p.selected)))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.selected)))
        .child(lead)
        .child(
            // Shrinks before the status badge: a long title truncates at
            // narrow widths instead of pushing "Running" off the card.
            div()
                .min_w_0()
                .max_w(px(320.))
                .truncate()
                .text_size(px(scale::META))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.text))
                .child(title),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(mono)
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(subtitle),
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
        // A call turned down never ran: "Denied" is all its status.
        .when(denied.is_none(), |d| {
            d.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py(px(1.))
                    .rounded_full()
                    .bg(gpui::Hsla::from(rgb(color)).opacity(0.12))
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(color))
                    .child(status_icon)
                    .child(status),
            )
        })
        .when_some(duration, |d, label| {
            d.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.disabled))
                    .child(label),
            )
        })
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.disabled))
                .child(tool.category()),
        )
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
        .on_click(move |_, _, cx| {
            let _ = workspace.update(cx, |this, cx| {
                if this
                    .view
                    .conversation
                    .transcript
                    .rows
                    .iter()
                    .any(|r| identity(r) == stable_identity)
                {
                    this.pause_follow();
                    let anchor = this.scroll_anchor();
                    this.tool_expansion
                        .insert(stable_identity.clone(), !expanded);
                    this.list.splice(
                        0..this.view.conversation.transcript.rows.len(),
                        this.view.conversation.transcript.rows.len(),
                    );
                    this.list.scroll_to(anchor);
                }
                cx.notify();
            });
        });

    chrome::chat_card(p)
        .id(SharedString::from(format!("{element_key}-card")))
        .debug_selector(|| "orchestration-card".into())
        .when(tool.is_error && denied.is_none(), |d| {
            d.border_color(rgb(p.error))
        })
        .child(header)
        .children(note.map(|note| note.px_3().pb_2()))
        .when(!extras.is_empty(), |d| {
            d.child(
                div()
                    .px_3()
                    .pb_3()
                    .pt_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .children(extras),
            )
        })
        .when(row.truncated, |d| {
            d.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.warning))
                    .child("Tool content was clipped to the retained-history limit."),
            )
        })
        .children(details)
        .into_any_element()
}

/// Where the preview of `text` starts: at its start, unless the words found at
/// `place` would be past its end; then a little before them.
fn shown_from(text: &str, place: Option<usize>) -> usize {
    const LINES_BEFORE: usize = 12;
    const BYTES_BEFORE: usize = 2_000;
    let Some(place) = place.map(|place| text.floor_char_boundary(place)) else {
        return 0;
    };
    let before = &text[..place];
    if before.lines().count() <= 140 && before.chars().count() <= 10_000 {
        return 0;
    }
    let line = before.rmatch_indices('\n').nth(LINES_BEFORE);
    let line = line.map_or(0, |(at, _)| at + 1);
    text.ceil_char_boundary(line.max(place.saturating_sub(BYTES_BEFORE)))
}

/// Expanded tool input/output, shared by standalone cards and work-card steps.
/// File locations in the output open in the viewer, relative to the tool's
/// own working directory when it reported one.
pub(in crate::ui) fn details(
    preview: &tool_preview::ToolPreview,
    tool: &wks_native::conversation::presentation::Tool,
    element_key: &str,
    appearance: (Palette, bool),
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let (p, twelve_hour) = appearance;
    let cwd = preview.working_directory.to_string();
    let (on_hover, on_menu) = super::link_menu::link_events(workspace.clone(), Some(cwd.clone()));
    let on_link = file_viewer::output_link_handler(workspace, cwd);
    let found = super::find::FoundTool::of(&tool.id, cx);
    let mut body = div()
        .id(SharedString::from(format!("{element_key}-details")))
        .when_some(found.as_ref(), |d, found| {
            d.track_scroll(found.scroll()).child(found.edge(false))
        })
        .debug_selector(|| "tool-details".into())
        .max_h(px(520.))
        .overflow_y_scroll()
        .px_3()
        .pb_3()
        .pt_2()
        .border_t_1()
        .border_color(rgb(p.border))
        .flex()
        .flex_col()
        .gap_3()
        .when(!preview.working_directory.is_empty(), |d| {
            d.child(
                div()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(preview.working_directory.clone()),
            )
        })
        .when(!preview.description.is_empty(), |d| {
            d.child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.text))
                    .child(preview.description.clone()),
            )
        });
    for (index, block) in preview.blocks.iter().take(16).enumerate() {
        let place = found.as_ref().and_then(|found| found.place(&block.text));
        let from = shown_from(&block.text, place);
        let rest = &block.text[from..];
        let text = rest.lines().take(160).collect::<Vec<_>>().join("\n");
        let text: String = text.chars().take(12_000).collect();
        let clipped = from > 0 || text.len() < rest.trim_end_matches('\n').len();
        body = body.child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(block.label.clone()),
                        )
                        .when(block.language != "text", |d| d.child(block.language)),
                )
                .child(
                    div().debug_selector(|| "tool-block-text".into()).child(
                        TextView::markdown(
                            SharedString::from(format!("{element_key}-{index}")),
                            tool_preview::fenced(block.language, &text),
                            window,
                            cx,
                        )
                        .style(gpui_component::text::TextViewStyle {
                            on_link_click: Some(on_link.clone()),
                            linkify: Some(super::markdown::linkify()),
                            on_link_hover: Some(on_hover.clone()),
                            on_link_menu: Some(on_menu.clone()),
                            highlight_theme: gpui_component::Theme::global(cx)
                                .highlight_theme
                                .clone(),
                            is_dark: gpui_component::Theme::global(cx).mode.is_dark(),
                            ..Default::default()
                        })
                        .selectable(true),
                    ),
                )
                .when(
                    block.label == "Output" && tool.completed_at_ms.is_some(),
                    |d| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(timing::timestamp_label(
                                    tool.completed_at_ms,
                                    timing::now_ms(),
                                    twelve_hour,
                                )),
                        )
                    },
                )
                .when(clipped, |d| {
                    d.child(
                        div()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child("Preview shortened"),
                    )
                }),
        );
    }
    if preview.blocks.len() > 16 {
        body = body.child(
            div()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(format!(
                    "{} additional sections omitted from preview",
                    preview.blocks.len() - 16
                )),
        );
    }
    body = body.children(found.map(|found| found.edge(true)));
    super::smooth_scroll::scroll_zone(body)
}

#[cfg(test)]
mod tests {
    use super::shown_from;

    #[test]
    fn a_preview_starts_near_the_words_found() {
        let text: String = (0..500).map(|n| format!("línea {n}\n")).collect();
        let at = |n: usize| text.find(&format!("línea {n}\n"));
        assert_eq!(shown_from(&text, None), 0);
        assert_eq!(shown_from(&text, at(100)), 0);
        assert_eq!(Some(shown_from(&text, at(400))), at(388));
        // One long line is cut inside, at a character.
        let line = "é".repeat(20_000);
        let from = shown_from(&line, Some(30_001));
        assert!(line.is_char_boundary(from) && (27_000..30_001).contains(&from));
        assert_eq!(shown_from("short", Some(99)), 0);
    }
}
