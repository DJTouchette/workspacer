//! Readable Markdown with session-routed links and full text selection.
use super::*;
use gpui_component::{
    ActiveTheme,
    text::{ProseColors, TextViewStyle},
};

impl Workspace {
    pub(in crate::ui) fn render_markdown(
        &self,
        key: &str,
        source: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let mut style = self.markdown_style(self.link_handler(cx), false, cx);
        let (hover, menu) = super::link_menu::link_events(cx.entity().downgrade(), None);
        style.on_link_hover = Some(hover);
        style.on_link_menu = Some(menu);
        let key = key.to_owned();
        let debug_key = key.clone();
        div()
            .id(SharedString::from(key.clone()))
            .debug_selector(move || format!("markdown-inline-{debug_key}"))
            .min_w_0()
            .w_full()
            .text_color(rgb(p.prose))
            .line_height(gpui::relative(1.6))
            .child(
                TextView::markdown(
                    // Parsed (and linkified) once per id: a ticket project
                    // learned later re-parses what chat already shows.
                    SharedString::from(format!(
                        "markdown-{key}-{}",
                        wks_native::workspace::references::epoch()
                    )),
                    self.markdown_source(&key, source),
                    window,
                    cx,
                )
                .style(style)
                .selectable(true)
                .on_selection(self.quote_selection_events(cx)),
            )
    }
}

impl Workspace {
    /// Markdown written outside this app (a ticket's description and
    /// comments): nothing in it is linkified (no paths, commits or `#123`
    /// of the session's repository), and only web links open.
    pub(in crate::ui) fn render_untrusted_markdown(
        &self,
        key: &str,
        source: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let open: Arc<gpui_component::text::LinkClickFn> = Arc::new(|url, _, cx| {
            if wks_native::sessions::elicitation::web_url(url) {
                cx.open_url(url);
            }
        });
        let mut style = self.markdown_style(open, false, cx);
        style.linkify = None;
        let debug_key = key.to_owned();
        div()
            .id(SharedString::from(key.to_owned()))
            .debug_selector(move || format!("markdown-inline-{debug_key}"))
            .min_w_0()
            .w_full()
            .text_color(rgb(p.prose))
            .line_height(gpui::relative(1.6))
            .child(
                TextView::markdown(
                    SharedString::from(format!("markdown-{key}")),
                    self.markdown_source(key, source),
                    window,
                    cx,
                )
                .style(style)
                .selectable(true),
            )
    }

    /// `source` as shared text, reusing the copy this key last drew when it
    /// is unchanged: a frame then compares each message instead of copying it.
    fn markdown_source(&self, key: &str, source: &str) -> SharedString {
        let mut held = self.markdown_sources.borrow_mut();
        if let Some(text) = held.get(key)
            && text.as_ref() == source
        {
            return text.clone();
        }
        if held.len() >= 256 {
            held.clear();
        }
        let text = SharedString::from(source.to_owned());
        held.insert(key.to_owned(), text.clone());
        text
    }

    /// The chat's Markdown look, shared by the file viewer's document
    /// preview. `document` scales headings up for long-form reading.
    pub(in crate::ui) fn markdown_style(
        &self,
        on_link_click: Arc<gpui_component::text::LinkClickFn>,
        document: bool,
        cx: &App,
    ) -> TextViewStyle {
        let p = self.palette();
        TextViewStyle {
            on_link_click: Some(on_link_click),
            // Chat paths resolve against the session's cwd on click. A
            // previewed document's own relative paths mean something else.
            linkify: (!document).then(linkify),
            // Set by the caller that knows how its links resolve.
            on_link_hover: None,
            on_link_menu: None,
            unordered_list_marker: Some("• ".into()),
            // Desktop chat parity (components/markdown.tsx): bright emphasis,
            // accent inline code, accent bullets, labeled bordered fences.
            prose: Some(ProseColors {
                strong: rgb(p.text).into(),
                code: rgb(p.accent).into(),
                code_background: rgb(p.code_inline).into(),
                marker: rgb(p.accent).into(),
                muted: rgb(p.muted).into(),
                rule: rgb(p.border).into(),
                border: rgb(p.border).into(),
                code_header: rgb(p.code_header).into(),
            }),
            paragraph_gap: gpui::rems(if document { 0.75 } else { 0.5 }),
            heading_base_font_size: px(self.settings.text_size as f32),
            heading_font_size: Some(if document {
                Arc::new(|level, base| {
                    base + px(match level {
                        1 => 14.,
                        2 => 8.,
                        3 => 4.,
                        4 => 2.,
                        _ => 0.,
                    })
                })
            } else {
                Arc::new(|level, base| {
                    base + px(match level {
                        1 => 9.,
                        2 => 5.,
                        3 => 2.,
                        _ => 0.,
                    })
                })
            }),
            highlight_theme: cx.theme().highlight_theme.clone(),
            is_dark: self.appearance.is_dark(),
            inline_code_family: super::typography::inline_code_family(&cx.theme().mono_font_family),
            // Set by the file viewer, which reads a document's pictures.
            images: None,
            code_block: div()
                .rounded(px(p.control_radius))
                .bg(rgb(p.code_block))
                .style()
                .clone(),
        }
    }
}

impl Workspace {
    pub(in crate::ui) fn render_result(
        &self,
        key: &str,
        title: &str,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let copy = raw.to_owned();
        let mut card = div()
            .id(SharedString::from(format!("result-{key}")))
            .debug_selector(|| "structured-result-card".into())
            .p_3()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .text_size(px(scale::BODY))
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_owned()),
                    )
                    .child(
                        self.icon_button(
                            SharedString::from(format!("copy-result-{key}")),
                            "Copy result JSON",
                            IconName::Copy,
                            true,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        })),
                    ),
            )
            .child(
                div()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("Worker-reported · checks and outcomes have no host verification"),
            );
        match wks_native::conversation::structured_result::StructuredResult::parse(raw) {
            Some(result) => {
                let mut summary = div().flex().flex_wrap().gap_2();
                for (name, value) in &result.chips {
                    summary = summary.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(p.selected))
                            .text_size(px(scale::META))
                            .child(format!("{}: {}", result_label(name), value)),
                    );
                }
                card = card.child(summary);
                for (name, text) in &result.sections {
                    let caveat =
                        wks_native::conversation::structured_result::StructuredResult::is_caveat(
                            name,
                        );
                    card = card.child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(scale::META))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if caveat { p.warning } else { p.muted }))
                                    .child(result_label(name)),
                            )
                            .child(result_literal(&format!("{key}-{name}"), text, window, cx)),
                    );
                }
                if result.empty {
                    card = card.child("No fields reported");
                }
            }
            None => {
                card = card
                    .child(
                        div()
                            .text_color(rgb(p.warning))
                            .child("Result is not a complete JSON object · showing original text"),
                    )
                    .child(result_literal(key, raw, window, cx));
            }
        }
        card
    }
}

fn result_literal(key: &str, text: &str, window: &mut Window, cx: &mut App) -> TextView {
    TextView::html(
        SharedString::from(format!("result-text-{key}")),
        format!(
            "<div>{}</div>",
            wks_native::conversation::presentation::escape_native_html_text(text)
                .replace('\n', "<br>")
        ),
        window,
        cx,
    )
    .selectable(true)
}

fn result_label(key: &str) -> String {
    let mut label = String::new();
    for c in key.chars() {
        if c == '_' || c == '-' {
            label.push(' ');
        } else {
            if c.is_uppercase() && !label.is_empty() {
                label.push(' ');
            }
            label.push(c);
        }
    }
    label
}

/// File path, commit and reference detection for chat and tool output.
pub(in crate::ui) fn linkify() -> Arc<gpui_component::text::LinkifyFn> {
    use gpui_component::text::LinkifySource;
    use wks_native::conversation::path_detect::{Source, links};
    Arc::new(|text, source| {
        links(
            text,
            match source {
                LinkifySource::Text => Source::Text,
                LinkifySource::InlineCode => Source::InlineCode,
                LinkifySource::CodeBlock => Source::Block,
            },
        )
    })
}
