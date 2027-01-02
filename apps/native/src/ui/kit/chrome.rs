//! Shared native chrome: quiet actions, readable sections, and preference rows.
use super::gauge::{self, Gauge, context_notice};
use super::island::Notice;
use super::*;
use crate::ui::usage::cache;
use gpui::AnyElement;
use gpui_component::tooltip::Tooltip;
use wks_native::kernel::{Provider, methods};

/// GPUI 0.2.2 replaces the entire text refinement in interaction styles.
/// Seed it from the base style so a color change preserves size, weight and font.
pub(in crate::ui) trait ControlTextStyle: Sized {
    fn hover_text_style(
        self,
        f: impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement,
    ) -> Self;
    fn active_text_style(
        self,
        f: impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement,
    ) -> Self;
}

impl ControlTextStyle for Stateful<Div> {
    fn hover_text_style(
        mut self,
        f: impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement,
    ) -> Self {
        let text = self.style().text.clone();
        self.hover(|mut style| {
            style.text = text;
            f(style)
        })
    }

    fn active_text_style(
        mut self,
        f: impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement,
    ) -> Self {
        let text = self.style().text.clone();
        self.active(|mut style| {
            style.text = text;
            f(style)
        })
    }
}

/// GPUI owns stable focus handles and Enter/Space activation for focusable divs.
/// Reserve the ring at rest so focus never changes control geometry. The ring
/// is keyboard-only (`focus_visible`): a press still focuses the control, but
/// an accent border left behind would read as a chip or toggle still "on".
pub(in crate::ui) fn interactive_control(
    control: Stateful<Div>,
    p: Palette,
    enabled: bool,
) -> Stateful<Div> {
    control
        .border_2()
        .border_color(gpui::rgba(0))
        .when(enabled, |d| {
            d.focusable()
                .tab_stop(true)
                .key_context("NativeControl")
                .cursor_pointer()
                .focus_visible(|s| s.border_color(rgb(p.accent)))
        })
}

/// A wash of the palette's text color at `alpha`: the fill for tonal
/// secondary controls, visible on chat, surface and selected backgrounds
/// alike because it is relative to whatever sits beneath it.
pub(in crate::ui) fn tonal(p: Palette, alpha: f32) -> gpui::Hsla {
    gpui::Hsla::from(rgb(p.text)).opacity(alpha)
}

/// Shared outer measure and gutters for transcript, header and composer.
/// Anthropic brand clay, as the desktop's `CLAUDE_CLAY`.
pub(in crate::ui) const CLAUDE_CLAY: u32 = 0xD97757;

/// Provider mark and brand color, following desktop `agentLogos.tsx`: Claude
/// keeps its clay; the OpenAI mark (Codex) takes the text color.
pub(in crate::ui) fn model_badge(session: &Session, p: Palette, size: f32) -> Div {
    brand_badge(&session.provider, session.display_model(), p, size)
}

/// A provider's brand mark on a rounded tile, for choosing or describing an
/// agent (New Agent, Agent setup). Same marks and colors as [`brand_badge`].
pub(in crate::ui) fn provider_mark(provider: &Provider, size: f32, p: Palette) -> Div {
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded(px((size * 0.3).min(p.control_radius)))
        .bg(rgb(p.selected))
        .flex()
        .items_center()
        .justify_center()
        .child(provider_glyph(provider, size * 0.5, p))
}

/// A provider's brand mark asset and color, when it has one (an unknown
/// provider draws the generic bot icon in the accent color).
pub(in crate::ui) fn provider_glyph_source(
    provider: &Provider,
    p: Palette,
) -> Option<(&'static str, u32)> {
    match provider {
        Provider::Claude => Some(("brand/claude.svg", CLAUDE_CLAY)),
        Provider::Codex => Some(("brand/openai.svg", p.text)),
        Provider::Antigravity => Some(("brand/antigravity.svg", p.accent)),
        _ => None,
    }
}

/// A provider's bare brand mark, `size` square, in its brand color.
pub(in crate::ui) fn provider_glyph(provider: &Provider, size: f32, p: Palette) -> AnyElement {
    let source = provider_glyph_source(provider, p);
    let (mark, color) = (
        source.map(|(path, _)| path),
        source.map_or(p.accent, |(_, c)| c),
    );
    match mark {
        Some(path) => gpui::svg()
            .path(path)
            .size(px(size))
            .text_color(rgb(color))
            .into_any_element(),
        None => Icon::new(IconName::Bot)
            .size(px(size))
            .text_color(rgb(color))
            .into_any_element(),
    }
}

/// The mark of the user's assistant (Juno, unless they renamed it).
pub(in crate::ui) fn assistant_mark(size: f32, p: Palette) -> gpui::Svg {
    gpui::svg()
        .path("brand/juno.svg")
        .size(px(size))
        .flex_shrink_0()
        .text_color(rgb(p.accent))
}

/// The badge for any provider and display name (sessions and child agents).
pub(in crate::ui) fn brand_badge(provider: &Provider, name: String, p: Palette, size: f32) -> Div {
    let color = provider_glyph_source(provider, p).map_or(p.accent, |(_, color)| color);
    badge(provider, name, p, size, color, false)
}

/// [`brand_badge`] in a sidebar row that stands on `fill`: its name is small
/// text there. On a row that steps back (`recedes`) the name is grey and the
/// mark faint.
pub(in crate::ui) fn row_badge(
    provider: &Provider,
    name: String,
    p: Palette,
    size: f32,
    fill: u32,
    recedes: bool,
) -> Div {
    let brand = provider_glyph_source(provider, p).map_or(p.accent, |(_, color)| color);
    let color = if recedes { p.muted } else { brand };
    badge(provider, name, p, size, p.legible(color, fill), recedes)
}

fn badge(
    provider: &Provider,
    name: String,
    p: Palette,
    size: f32,
    name_color: u32,
    faint: bool,
) -> Div {
    let source = provider_glyph_source(provider, p);
    let (mark, color) = (
        source.map(|(path, _)| path),
        source.map_or(p.accent, |(_, c)| c),
    );
    let name = match provider.label() {
        _ if !name.is_empty() => name,
        "" => "Agent".to_owned(),
        label => label.to_owned(),
    };
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .min_w_0()
        .child(
            div()
                .flex_shrink_0()
                .when(faint, |d| d.opacity(0.7))
                .child(match mark {
                    Some(path) => gpui::svg()
                        .path(path)
                        .size(px(size))
                        .flex_shrink_0()
                        .text_color(rgb(color))
                        .into_any_element(),
                    None => Icon::new(IconName::Bot)
                        .size(px(size))
                        .flex_shrink_0()
                        .text_color(rgb(color))
                        .into_any_element(),
                }),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(rgb(name_color))
                .child(name),
        )
}

/// The type scale lives with the other tokens; kept here for `chrome::scale::…` paths.
pub(in crate::ui) use super::tokens::scale;

/// The shared raised surface for page content: settings groups, launch
/// sections and secondary screens all use this one card treatment.
pub(in crate::ui) fn card(p: Palette) -> Div {
    div()
        .rounded(px(p.panel_radius))
        .bg(rgb(p.surface))
        .border_1()
        .border_color(rgb(p.border))
}

/// What a status line means; color and icon follow from it, so loading is
/// never shown as a warning and a success never reads as an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Tone {
    Info,
    Loading,
    Success,
    Warning,
    Error,
}

/// One wrapped status line with its tone's icon; for notices on pages.
pub(in crate::ui) fn notice_line(text: impl Into<SharedString>, tone: Tone, p: Palette) -> Div {
    let (color, text_color) = match tone {
        Tone::Info | Tone::Loading => (p.muted, p.muted),
        Tone::Success => (p.success, p.text),
        Tone::Warning => (p.warning, p.warning),
        Tone::Error => (p.error, p.error),
    };
    div()
        .w_full()
        .flex()
        .items_start()
        .gap_2()
        .text_size(px(scale::META))
        .line_height(gpui::relative(1.45))
        .text_color(rgb(text_color))
        .child(
            div()
                .flex_shrink_0()
                .h(px(scale::META * 1.45))
                .flex()
                .items_center()
                .child(match tone {
                    Tone::Loading => brand_spinner(11., p).into_any_element(),
                    Tone::Success => Icon::new(IconName::CircleCheck)
                        .size(px(icon_size::MD))
                        .text_color(rgb(color))
                        .into_any_element(),
                    Tone::Info => Icon::new(IconName::Info)
                        .size(px(icon_size::MD))
                        .text_color(rgb(color))
                        .into_any_element(),
                    Tone::Warning | Tone::Error => Icon::new(IconName::TriangleAlert)
                        .size(px(icon_size::MD))
                        .text_color(rgb(color))
                        .into_any_element(),
                }),
        )
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// A notice row on its way out: the same words, tone icon and dismiss
/// glyph, no longer interactive, fading in place before the island closes
/// over it.
pub(in crate::ui) fn island_ghost(
    text: &str,
    tone: Tone,
    dismissible: bool,
    p: Palette,
) -> AnyElement {
    div()
        .w_full()
        .flex()
        .items_start()
        .gap_1()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .py(px(5.))
                .child(notice_line(text.to_owned(), tone, p)),
        )
        .when(dismissible, |d| {
            d.child(
                div()
                    .size(px(24.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(p.muted))
                    .child(Icon::new(IconName::Close).size(px(icon_size::MD))),
            )
        })
        .into_any_element()
}

/// Free text from the hub or a local action, classified by how it reads.
/// Used where one notice slot carries both confirmations and failures.
pub(in crate::ui) fn notice_tone(text: &str) -> Tone {
    let lower = text.to_lowercase();
    if lower.ends_with('…') && !lower.contains("fail") && !lower.contains("could not") {
        Tone::Loading
    } else if lower.starts_with("change queued") {
        // Accepted for later, not a problem.
        Tone::Info
    } else if lower.contains("saved")
        || lower == "session created"
        || lower.starts_with("session created in an isolated worktree")
        || lower.starts_with("handoff ready:")
        || lower.starts_with("switched to ")
        || lower.starts_with("allowed for ")
        || lower == "the agent was ended and started again"
        || lower.starts_with("pinned")
        || lower.starts_with("unpinned")
        || lower.ends_with(" applied")
        || lower == "committed."
        || lower.starts_with("pushed.")
        || lower.starts_with("opened pull request")
        || lower.starts_with("removed from ")
        || lower == "pulled."
        || lower.starts_with("discarded changes to ")
        || lower.starts_with("the worktree of ") && lower.ends_with(" is back.")
        || lower.contains(" forward, to ")
        || lower.contains(" moved to ")
            && !lower.contains("not moved")
            && !lower.contains("may not")
        || lower.contains(" is up to date with ")
        || lower.contains(" change accepted:")
    {
        Tone::Success
    } else if lower.contains("fail")
        || lower.contains("error")
        || lower.contains("could not")
        || lower.contains("couldn't")
        || lower.contains("cannot")
        || lower.contains("unavailable")
        || lower.contains("refused")
    {
        Tone::Error
    } else {
        Tone::Warning
    }
}

pub(in crate::ui) fn chat_column() -> Div {
    chat_frame().px_5()
}

/// The chat column's outer measure without its gutters, for a frame whose
/// child carries them (and so keeps them inside its own clip).
pub(in crate::ui) fn chat_frame() -> Div {
    div().w_full().max_w(px(CHAT_WIDTH + 40.)).mx_auto()
}

/// The surface of every card in the transcript: work, receipts, file changes,
/// wakes and updates.
pub(in crate::ui) fn chat_card(p: Palette) -> Div {
    div()
        .w_full()
        .rounded(px(p.panel_radius))
        .border_1()
        .border_color(rgb(p.border))
        .bg(gpui::Hsla::from(rgb(p.surface)).opacity(0.6))
        .overflow_hidden()
        .flex()
        .flex_col()
}

/// A glow around the island in a notice's tone; `strength` 1 is a new
/// notice's greeting at its peak.
pub(in crate::ui) fn tone_glow(tone: Tone, strength: f32, p: Palette) -> gpui::BoxShadow {
    let color = match tone {
        Tone::Info | Tone::Loading => p.accent,
        Tone::Success => p.success,
        Tone::Warning => p.warning,
        Tone::Error => p.error,
    };
    gpui::BoxShadow {
        color: gpui::Hsla::from(rgb(color)).opacity(0.45 * strength),
        offset: gpui::point(px(0.), px(0.)),
        blur_radius: px(22.),
        spread_radius: px(2. * strength),
    }
}

pub(in crate::ui) fn floating_shadow(p: Palette) -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: gpui::Hsla::from(rgb(p.shadow)).opacity(p.shadow_opacity),
        offset: gpui::point(px(0.), px(6.)),
        blur_radius: px(20.),
        spread_radius: px(-4.),
    }]
}

/// An invisible overlay filling its parent that reports the parent's laid-out
/// bounds. `measured` runs on the entity once the frame is done (never inside
/// its own render) and returns whether anything changed worth a re-render.
pub(in crate::ui) fn measure<T: 'static>(
    entity: gpui::WeakEntity<T>,
    measured: impl FnOnce(&mut T, gpui::Bounds<gpui::Pixels>, &mut Context<T>) -> bool + 'static,
) -> impl IntoElement {
    canvas(
        move |bounds, _, cx| {
            cx.defer(move |cx| {
                let _ = entity.update(cx, |this, cx| {
                    if measured(this, bounds, cx) {
                        cx.notify();
                    }
                });
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

pub(in crate::ui) use wks_native::kernel::sidebar::project_label;

impl Workspace {
    /// Compact floating title pill: status, project / title, model chip and
    /// icon actions, sized to its content rather than the whole chat width.
    /// The title capsule and its transient notices as one surface: notices
    /// grow the capsule downward, like an island, instead of floating loose
    /// beneath it. With nothing to say it stays the plain capsule. `status`
    /// is the conversation notice (local first, then the hub's).
    /// `actions` are the capsule's secondary actions, shown on hover or
    /// focus (see `island.rs`); a subagent's capsule has none.
    pub(in crate::ui) fn render_title_island(
        &mut self,
        bar: Stateful<Div>,
        actions: Option<Div>,
        status: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        let height = self.chat_size(window).height;
        let compact = unzoom(height) < 300.;
        let omitted = if self.view.conversation.transcript.omitted
            && !self.view.conversation.transcript.has_older
        {
            OMITTED_NOTICE
        } else {
            ""
        };
        let feature = self.extras.notice.clone();
        // The context gauge rides the main capsule unless it is too narrow
        // (then the composer keeps its meter); a subagent's capsule has none.
        let carried = actions.is_some() && self.title_carries_context();
        let gauge = self
            .selected_session()
            .filter(|_| carried)
            .and_then(Gauge::of);
        let context = self
            .selected_session()
            .filter(|_| carried)
            .and_then(context_notice);
        // Every chat's current context band, so a dismissal survives
        // switching away and back but not a change of band.
        let bands: Vec<String> = self
            .view
            .sessions
            .roster
            .iter()
            .filter_map(|s| context_notice(s).map(|n| n.key))
            .collect();
        // Turn checkpoints that keep being skipped for this chat: said
        // once (dismissible), so the feature does not go quietly off. The
        // assistant works in a folder of its own that is no repository.
        let checkpoints = self
            .view
            .sessions
            .checkpoints
            .ready()
            .filter(|list| {
                self.view.sessions.child.is_none()
                    && self
                        .lookout_session()
                        .is_none_or(|s| s.id.as_str() != list.session)
                    && self
                        .view
                        .sessions
                        .selected
                        .as_ref()
                        .is_some_and(|id| id.as_str() == list.session)
            })
            .and_then(|list| list.stalled_notice())
            .unwrap_or_default();
        // A dismissal hides one text in one slot; once the slot moves on,
        // the same words later are news again.
        self.extras
            .dismissed_notices
            .retain(|(slot, text)| match *slot {
                "status" => *text == status,
                "feature" => *text == feature,
                "omitted" => text == omitted,
                "context" => bands.contains(text),
                "checkpoints" => *text == checkpoints,
                "settings" => *text == self.extras.settings_problem,
                _ => false,
            });
        let shown = |slot: &str, text: &str| {
            !text.is_empty()
                && !self
                    .extras
                    .dismissed_notices
                    .iter()
                    .any(|(s, t)| *s == slot && t == text)
        };
        // The retry belongs to its error: that row stays until it is used.
        let retry = self.view.shell.connected
            && !self.view.conversation.loading
            && self
                .view
                .shell
                .notice
                .starts_with("Conversation unavailable:");
        let (show_status, show_feature, show_omitted) = (
            shown("status", &status) || (retry && !status.is_empty()),
            shown("feature", &feature),
            shown("omitted", omitted),
        );
        let context = context.filter(|n| shown("context", &n.key));
        // Each row with what it says, so the island can move it and, once
        // it goes, fade its words out in place.
        let mut rows: Vec<(Notice, AnyElement)> = Vec::new();
        if !self.view.shell.connected && !self.view.conversation.transcript.rows.is_empty() {
            let text: String = self.connection_copy().title.into();
            let notice = Notice {
                slot: "connection",
                key: text.clone(),
                text,
                tone: Tone::Warning,
                dismissible: false,
            };
            rows.push((notice, self.render_connection_banner(cx).into_any_element()));
        }
        if show_status {
            let tone = notice_tone(&status);
            let action = retry
                .then(|| {
                    self.quiet_button("retry-conversation", "Retry", IconName::Redo, true)
                        .debug_selector(|| "retry-conversation".into())
                        .py_1()
                        .on_click(cx.listener(|this, _, _, cx| this.command(Command::Refresh, cx)))
                        .into_any_element()
                })
                .or_else(|| self.diagnose_notice("diagnose-status", &status, tone, cx));
            let dismiss = (!retry).then(|| status.clone());
            let row =
                self.island_notice("status", status.clone(), tone, action, dismiss, compact, cx);
            let notice = Notice {
                slot: "status",
                key: status.clone(),
                text: status,
                tone,
                dismissible: !retry,
            };
            rows.push((notice, row));
        }
        if show_feature {
            let tone = notice_tone(&feature);
            let dismiss = Some(feature.clone());
            let action = self
                .notice_opens(&feature, cx)
                .or_else(|| self.diagnose_notice("diagnose-feature", &feature, tone, cx));
            let row = self.island_notice(
                "feature",
                feature.clone(),
                tone,
                action,
                dismiss,
                compact,
                cx,
            );
            let notice = Notice {
                slot: "feature",
                key: feature.clone(),
                text: feature,
                tone,
                dismissible: true,
            };
            rows.push((notice, row));
        }
        // A nearly full context. Its words keep the live figures, but the
        // row is named (and dismissed) by its band, so a token tick neither
        // greets again nor undoes a dismissal.
        if let Some(context) = context {
            let can_compact = self.view.shell.connected
                && !self.view.shell.busy
                && self.view.may_call(methods::SESSIONS_COMPACT)
                && self
                    .selected_session()
                    .is_some_and(|s| !s.stopped() && !s.compacting && s.provider.launchable());
            let action = can_compact.then(|| {
                self.quiet_button("context-compact", "Compact now", IconName::Minimize, true)
                    .debug_selector(|| "context-compact".into())
                    .py_1()
                    .on_click(
                        cx.listener(|this, _, _, cx| this.act(Action::Compact(String::new()), cx)),
                    )
                    .into_any_element()
            });
            let row = self.island_notice(
                "context",
                context.text.clone(),
                context.tone,
                action,
                Some(context.key.clone()),
                compact,
                cx,
            );
            let notice = Notice {
                slot: "context",
                key: context.key,
                text: context.text,
                tone: context.tone,
                dismissible: true,
            };
            rows.push((notice, row));
        }
        if shown("checkpoints", &checkpoints) {
            let row = self.island_notice(
                "checkpoints",
                checkpoints.clone(),
                Tone::Warning,
                None,
                Some(checkpoints.clone()),
                compact,
                cx,
            );
            rows.push((
                Notice {
                    slot: "checkpoints",
                    key: checkpoints.clone(),
                    text: checkpoints,
                    tone: Tone::Warning,
                    dismissible: true,
                },
                row,
            ));
        }
        // The saved settings did not load whole: said until dismissed,
        // whatever is opened meanwhile.
        let problem = self.extras.settings_problem.clone();
        if shown("settings", &problem) {
            let row = self.island_notice(
                "settings",
                problem.clone(),
                Tone::Warning,
                None,
                Some(problem.clone()),
                compact,
                cx,
            );
            rows.push((
                Notice {
                    slot: "settings",
                    key: problem.clone(),
                    text: problem,
                    tone: Tone::Warning,
                    dismissible: true,
                },
                row,
            ));
        }
        // Codex on Windows without its sandbox: say so, with the fix.
        if let Some(sandbox) = self
            .selected_session()
            .filter(|_| self.view.sessions.child.is_none() && self.view.shell.connected)
            .and_then(|s| s.windows_sandbox.clone())
            && let Some(text) = sandbox.notice()
        {
            let can = !sandbox.setting_up()
                && !self.view.shell.busy
                && self.view.may_call(methods::SESSIONS_WINDOWS_SANDBOX_SETUP);
            let action = can.then(|| {
                self.quiet_button(
                    "sandbox-setup-notice",
                    "Set up sandbox",
                    IconName::Settings,
                    true,
                )
                .debug_selector(|| "sandbox-setup-notice".into())
                .py_1()
                .on_click(cx.listener(|this, _, _, cx| this.act(Action::SandboxSetup, cx)))
                .into_any_element()
            });
            let tone = if sandbox.setting_up() {
                Tone::Loading
            } else {
                Tone::Warning
            };
            let row = self.island_notice("sandbox", text.clone(), tone, action, None, compact, cx);
            rows.push((
                Notice {
                    slot: "sandbox",
                    key: text.clone(),
                    text,
                    tone,
                    dismissible: false,
                },
                row,
            ));
        }
        if self.view.conversation.loading && !self.view.conversation.transcript.rows.is_empty() {
            let text = "Refreshing conversation…";
            let row = self.island_notice(
                "refresh",
                text.into(),
                Tone::Loading,
                None,
                None,
                compact,
                cx,
            );
            rows.push((
                Notice {
                    slot: "refresh",
                    key: text.into(),
                    text: text.into(),
                    tone: Tone::Loading,
                    dismissible: false,
                },
                row,
            ));
        }
        if show_omitted {
            let action =
                self.quiet_button("omitted-history", "Open History", IconName::BookOpen, true)
                    .py_1()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_feature(Screen::History, window, cx)
                    }))
                    .into_any_element();
            let row = self.island_notice(
                "omitted",
                omitted.into(),
                Tone::Info,
                Some(action),
                Some(omitted.into()),
                compact,
                cx,
            );
            rows.push((
                Notice {
                    slot: "omitted",
                    key: omitted.into(),
                    text: omitted.into(),
                    tone: Tone::Info,
                    dismissible: true,
                },
                row,
            ));
        }
        let now = self.island_motion.now();
        let motion = !self.settings.reduce_motion;
        let (notices, mut elements): (Vec<Notice>, Vec<AnyElement>) = rows.into_iter().unzip();
        // A chat switch shows the other chat's notices where they belong.
        let chat = {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            self.view.sessions.selected.hash(&mut hash);
            if let Some(child) = &self.view.sessions.child {
                (&child.parent, &child.agent).hash(&mut hash);
            }
            hash.finish()
        };
        self.island_motion.sync(&notices, chat, motion, now);
        self.gauge_motion.sync(gauge, chat, motion, now);
        let open = self.island_motion.open(now);
        // The exact figures sit at the head of the revealed actions.
        let now_ms = cache::now();
        let cold = self
            .selected_session()
            .and_then(|s| cache::cold(s, now_ms))
            .map(|cold| cache::marker_tooltip(cold, now_ms));
        let cost = self
            .selected_session()
            .and_then(|s| Some((s.cost_short()?, s.cost_sentence(gauge::token_label)?)))
            .map(|(short, sentence)| (self.title_carries_cost().then_some(short), sentence));
        let actions = actions.map(|actions| match gauge {
            Some(gauge) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(gauge::detail(gauge, cold, cost, p))
                .child(actions),
            None => actions,
        });
        // The island's width once grown around notices: rows lay out at it
        // throughout, so words never rewrap while the outline moves.
        let grown_width = self.title_base_width
            + if actions.is_some() {
                self.title_reveal.width
            } else {
                gpui::px(0.)
            };
        let (bar, extra) = match actions {
            Some(actions) => self.reveal_title_actions(bar, actions, open, now, window, cx),
            None => (bar, gpui::px(0.)),
        };
        if self.island_motion.moving(now) || self.gauge_motion.moving(now) {
            window.request_animation_frame();
        }
        // Measures the capsule's width inside its border, less whatever its
        // actions add this frame: notices wrap at the resting width plus
        // the actions' current share, so the tray follows the outline in the
        // same frame as it grows or shrinks. (The bar, not the island: the
        // tray's own width must not feed back into it.)
        let base = measure(
            cx.entity().downgrade(),
            move |this: &mut Self, bounds, _| {
                let base = bounds.size.width - extra;
                let mut changed = (this.title_base_width - base).abs() > gpui::px(0.01);
                // Beside its actions, a capsule as wide as its column (less
                // the padding and its border) has squeezed the title. That
                // counts once for each width of the column.
                let column = this.header_bounds.size.width;
                let whole =
                    extra <= gpui::px(0.) || bounds.size.width < column - px(40.) - gpui::px(3.);
                let (rest, at) = this.title_rest_width;
                if (whole || at != column) && ((rest - base).abs() > gpui::px(0.01) || at != column)
                {
                    this.title_rest_width = (base, column);
                    changed = true;
                }
                let fixed = (base - this.title_text_width).max(gpui::px(0.));
                if whole && (this.title_fixed_width - fixed).abs() > gpui::px(0.01) {
                    this.title_fixed_width = fixed;
                    changed = true;
                }
                if changed {
                    this.title_base_width = base;
                }
                changed
            },
        );
        let bar = bar
            .child(base)
            .children(gauge.map(|gauge| gauge::hairline(gauge, self.gauge_motion.fill(now), p)));
        // From 70% the capsule holds a quiet glow in the warning tone: the
        // notice greeting's glow, held low and steady.
        let warmth = self.gauge_motion.glow(now);
        if !self.island_motion.shows(now) {
            return match warmth {
                Some((tone, strength)) => {
                    let mut shadow = floating_shadow(p);
                    shadow.push(tone_glow(tone, strength, p));
                    bar.shadow(shadow)
                }
                None => bar,
            }
            .into_any_element();
        }
        // The island's 1px border replaces the bar's own, so the capsule's
        // outline stays where it was and only grows downward.
        let border = gpui::px(1.);
        let width = self.title_base_width + extra;
        // New words fade in rather than pop. With motion, each row grows
        // into place and its words follow; without, the tray just fades.
        let signature = {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            (show_status, show_feature, show_omitted, notices.len()).hash(&mut hash);
            self.extras.notice.hash(&mut hash);
            self.view.shell.notice.hash(&mut hash);
            self.local_notice.hash(&mut hash);
            hash.finish() as usize
        };
        let mut tray_rows: Vec<AnyElement> = Vec::new();
        let mut above: Option<f32> = None;
        for row in self.island_motion.rows() {
            let content = if row.leaving {
                island_ghost(&row.text, row.tone, row.dismissible, p)
            } else {
                match notices.iter().position(|n| n.slot == row.slot) {
                    Some(ix) => std::mem::replace(&mut elements[ix], div().into_any_element()),
                    None => continue,
                }
            };
            let presence = row.presence(now);
            // The gap between two rows (`gap_1`) belongs to both: it opens
            // and closes with whichever of them is arriving or leaving.
            let gap = above.map_or(gpui::px(0.), |above| {
                window.rem_size() * 0.25 * above.min(presence)
            });
            above = Some(presence);
            let (shown, drift) = row.content(now);
            let height = row.height(now);
            let slot = row.slot;
            let row_view = cx.entity().downgrade();
            tray_rows.push(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .mt(gap)
                    .flex()
                    .flex_col()
                    .when_some(height, |d, height| d.h(height).overflow_hidden())
                    .child(
                        div()
                            .flex_shrink_0()
                            // Moving, at the grown width (less the tray's
                            // `px_3`), clipped by the row; at rest, its own.
                            .map(|d| match height {
                                Some(_) if self.title_base_width > px(0.) => {
                                    d.w(grown_width - window.rem_size() * 1.5)
                                }
                                _ => d.w_full(),
                            })
                            .relative()
                            .top(drift)
                            .opacity(shown)
                            .child(content)
                            .child(measure(row_view, move |this: &mut Self, bounds, _| {
                                let now = this.island_motion.now();
                                this.island_motion.measured(slot, bounds.size.height, now)
                            })),
                    )
                    .into_any_element(),
            );
        }
        let grown = open.max(0.);
        let tray = div()
            .id("title-island-notices")
            .debug_selector(|| "title-island-notices".into())
            // Wraps at the capsule's width instead of widening it
            // (until the first measurement, at a modest cap).
            .map(|d| {
                if self.title_base_width > px(0.) {
                    d.w(width)
                } else {
                    d.w_full().max_w(px(420.))
                }
            })
            // Keep the full message scrollable without letting an
            // arbitrary host error cover the transcript and composer.
            .max_h(
                (height
                    - self.dock_height()
                    // pt_3 + pb_5 use two rems at the user's font size.
                    - px(40.) - window.rem_size() * 2.
                    - if compact { gpui::px(0.) } else { gpui::px(24.) })
                .min(height * 0.35)
                .max(gpui::px(1.)),
            )
            .overflow_y_scroll()
            .px_3()
            // The seam and padding (`pt_1`, `pb_2`) grow with the island.
            .when(!compact, |d| {
                d.pt(window.rem_size() * 0.25 * grown)
                    .pb(window.rem_size() * 0.5 * grown)
            })
            .flex()
            .flex_col()
            .border_t(border * grown.min(1.))
            .border_color(gpui::Hsla::from(rgb(p.border)).opacity(0.6 * grown.min(1.)))
            .children(tray_rows);
        let tray = if motion {
            tray.into_any_element()
        } else {
            tray.with_animation(
                ("title-island-reveal", signature),
                Animation::new(std::time::Duration::from_millis(180))
                    .with_easing(gpui::ease_out_quint()),
                |tray, progress| tray.opacity(progress),
            )
            .into_any_element()
        };
        // A new notice greets with a short glow in its tone, then rests.
        let mut shadow = floating_shadow(p);
        for (tone, strength) in warmth.into_iter().chain(self.island_motion.glow(now)) {
            shadow.push(tone_glow(tone, strength, p));
        }
        div()
            .id("title-island")
            .debug_selector(|| "title-island".into())
            .occlude()
            .max_w_full()
            .min_w_0()
            .flex()
            .flex_col()
            // Sized by the bar alone: the tray follows it, never widens it.
            .items_start()
            // Half the capsule's height: the top keeps the pill's curve,
            // and the lower corners soften while the island stretches.
            .rounded_t(px(ISLAND_RADIUS))
            .rounded_b(px(ISLAND_RADIUS + self.island_motion.bulge(now)))
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .shadow(shadow)
            .child(
                bar.bg(gpui::transparent_black())
                    .border_0()
                    .h(px(40.) - border * 2.)
                    .shadow(Vec::new()),
            )
            .child(tray)
            .into_any_element()
    }

    /// One island notice: tone icon and wrapped text, then its action and a
    /// dismiss (keyboard reachable, like every native control). `dismiss` is
    /// what a dismissal records for the slot, `None` for a row that stays.
    #[allow(clippy::too_many_arguments)]
    fn island_notice(
        &self,
        slot: &'static str,
        text: String,
        tone: Tone,
        action: Option<AnyElement>,
        dismiss: Option<String>,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        div()
            .debug_selector(move || format!("island-notice-{slot}"))
            .flex_shrink_0()
            .w_full()
            .flex()
            .items_start()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .py(px(if compact { 0. } else { 5. }))
                    .child(notice_line(text.clone(), tone, p)),
            )
            .children(action)
            .when_some(dismiss, |d, dismiss| {
                d.child(
                    self.icon_button(
                        SharedString::from(format!("dismiss-{slot}-notice")),
                        "Dismiss",
                        IconName::Close,
                        true,
                    )
                    .debug_selector(move || format!("dismiss-{slot}-notice"))
                    .size(px(24.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.extras.dismissed_notices.push((slot, dismiss.clone()));
                        cx.notify();
                    })),
                )
            })
            .into_any_element()
    }

    pub(in crate::ui) fn render_title_bar(
        &self,
        narrow: bool,
        enabled: bool,
        title: &str,
        session: Option<&Session>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        div()
            .id("title-bar")
            .debug_selector(|| "title-bar".into())
            .occlude()
            .max_w_full()
            .min_w_0()
            .h(px(40.))
            .pl_4()
            .pr_1()
            .flex()
            .items_center()
            .gap_2()
            .rounded_full()
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .shadow(floating_shadow(p))
            .when_some(session, |d, session| {
                let (label, color) = if self.view.shell.connected {
                    self.status_of(session, p)
                } else {
                    ("Offline", p.muted)
                };
                d.child(
                    div()
                        .id("title-status")
                        .flex_shrink_0()
                        .tooltip({
                            let label = SharedString::from(label.to_owned());
                            move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                        })
                        // Static: the composer status line owns the animated
                        // loader and elapsed time, so the pill only signals state.
                        .child(status_dot(color)),
                )
                .when(!narrow, |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(140.))
                            .truncate()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child(self.session_project_name(session)),
                    )
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.disabled))
                            .child("/"),
                    )
                })
            })
            .child(
                div()
                    .id("title-text")
                    .debug_selector(|| "title-text".into())
                    .min_w_0()
                    .max_w(px(if narrow { 220. } else { 360. }))
                    .truncate()
                    .text_size(px(scale::BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    // A tap shows the actions where there is no hover.
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.title_reveal.tap(std::time::Instant::now());
                        cx.notify();
                    }))
                    .child(title.to_owned())
                    .child(measure(
                        cx.entity().downgrade(),
                        |this: &mut Self, bounds, _| {
                            let changed = this.title_text_width != bounds.size.width;
                            this.title_text_width = bounds.size.width;
                            changed
                        },
                    )),
            )
            .when_some(session.filter(|_| !narrow), |d, session| {
                // The model chip is the model/effort control: it opens Change
                // model on the session's current model and effort.
                let model_enabled = enabled && self.supported_session();
                let effort = (!session.effort.is_empty())
                    .then(|| wks_native::launch::effort_label(&session.effort));
                // Only a mode that differs from asking is worth the room.
                let access = wks_native::launch::Permission::from_wire(
                    &session.provider,
                    session.access_mode(),
                )
                .filter(|mode| *mode != wks_native::launch::Permission::Ask);
                d.child(
                    interactive_control(div().id("title-model"), p, model_enabled)
                        .debug_selector(|| "title-model".into())
                        .relative()
                        // The model menu's anchor: read when it opens, so a
                        // move needs no redraw.
                        .child(measure(
                            cx.entity().downgrade(),
                            |this: &mut Self, bounds, _| {
                                this.model_menu.session_anchor = bounds;
                                false
                            },
                        ))
                        .flex_shrink_0()
                        .max_w(px(240.))
                        .pl(px(6.))
                        .pr_2()
                        .py(px(3.))
                        .rounded_full()
                        .bg(rgb(p.selected))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(px(scale::CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .child(model_badge(session, p, 12.))
                        .when_some(effort, |d, effort| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(rgb(p.muted))
                                    .child(format!("· {effort}")),
                            )
                        })
                        .when_some(access, |d, access| {
                            d.child(
                                div()
                                    .debug_selector(|| "title-access".into())
                                    .flex_shrink_0()
                                    .text_color(rgb(
                                        if access == wks_native::launch::Permission::FullAccess {
                                            p.warning
                                        } else {
                                            p.muted
                                        },
                                    ))
                                    .child(format!("· {}", access.label())),
                            )
                        })
                        .when(model_enabled, |d| {
                            d.child(
                                Icon::new(IconName::ChevronDown)
                                    .size(px(icon_size::XS))
                                    .text_color(rgb(p.muted)),
                            )
                            .hover(|s| s.bg(rgb(p.border)))
                            .tooltip(|window, cx| {
                                Tooltip::new("Change model, thinking level or access")
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    if this.model_menu.open.is_some() {
                                        this.close_model_menu(window, cx)
                                    } else {
                                        this.open_model_menu(
                                            crate::ui::launch::model_menu::Target::Session,
                                            window,
                                            cx,
                                        )
                                    }
                                },
                            ))
                        }),
                )
            }) // Background work is status, not a hidden action: the chip
            // stays in the capsule, narrow windows included.
            .children(
                session
                    .map(|s| self.status_chips(s, narrow, cx))
                    .unwrap_or_default(),
            )
            .children(
                session
                    .filter(|_| !self.live_rail_shows(narrow))
                    .and_then(|session| self.render_tasks_chip(session, cx)),
            )
            .children(session.and_then(|session| self.render_browser_chip(session, cx)))
    }

    /// The room beside a title squeezed to nothing for what the capsule
    /// reveals; `None` before it was measured.
    pub(in crate::ui) fn title_tools_room(&self) -> Option<gpui::Pixels> {
        let column = self.header_bounds.size.width;
        // The column's padding and the border, then the divider and gaps.
        (column > gpui::px(0.) && self.title_fixed_width > gpui::px(0.))
            .then(|| column - px(40.) - gpui::px(2.) - self.title_fixed_width - px(17.))
    }

    /// Whether the figures end with the session's cost: only where every tool
    /// still fits beside it. Their tooltip and the Usage window always say it.
    fn title_carries_cost(&self) -> bool {
        let session = self.selected_session();
        session.is_some_and(|s| s.cost_short().is_some())
            && self.title_tools_room().is_none_or(|room| {
                let tools = TITLE_TOOLS as f32 * TITLE_TOOL;
                unzoom(room) >= gauge::FIGURES + gauge::COST + tools
            })
    }

    pub(in crate::ui) fn title_tools_that_fit(&self) -> usize {
        self.title_tools_room().map_or(TITLE_TOOLS, |room| {
            let session = self.selected_session();
            let gauge = session.and_then(Gauge::of);
            let cost = if self.title_carries_cost() {
                gauge::COST
            } else {
                0.
            };
            let figures = if gauge.is_some() && self.title_carries_context() {
                gauge::FIGURES + cost
            } else {
                0.
            };
            ((unzoom(room) - figures + 2.) / TITLE_TOOL).max(0.) as usize
        })
    }

    /// The session's tools: revealed in the title capsule, or stacked in the
    /// floating rail at the chat's right edge (`floating`), where a click
    /// needs no reveal to have settled first.
    pub(in crate::ui) fn chat_actions(
        &self,
        enabled: bool,
        floating: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = self.view.sessions.selected.is_some();
        let model_enabled = enabled && self.supported_session();
        // A capsule too narrow for every tool leaves some to the command
        // palette and their keys, rather than drawing past its edge. Each
        // number below is how many others are kept first.
        let fits = if floating {
            TITLE_TOOLS
        } else {
            self.title_tools_that_fit()
        };
        // The live rail's own Changes cell stands in for the plain one.
        let counted = floating
            && self
                .selected_session()
                .is_some_and(|session| self.rail_changes(session).is_some());
        div()
            .flex()
            .when(floating, |d| d.flex_col())
            .items_center()
            .gap(px(2.))
            .flex_shrink_0()
            .children((fits > 0 && !counted).then(|| {
                self.icon_button("open-changes", "Changes", IconName::Replace, selected)
                    .debug_selector(|| "open-changes".into())
                    .when(selected, |d| {
                        d.on_click(cx.listener(move |this, event, window, cx| {
                            if !(floating || this.title_action_allowed(event)) {
                                return;
                            }
                            this.open_feature(Screen::Changes, window, cx)
                        }))
                    })
            }))
            .children((fits > 1).then(|| {
                self.icon_button(
                    "open-editor",
                    "Files and editor (Ctrl+Shift+E)",
                    IconName::FolderOpen,
                    selected,
                )
                .debug_selector(|| "open-editor".into())
                .when(selected, |d| {
                    d.on_click(cx.listener(move |this, event, window, cx| {
                        if floating || this.title_action_allowed(event) {
                            this.open_selected_editor(window, cx)
                        }
                    }))
                })
            }))
            .children((fits > 2).then(|| {
                self.icon_button(
                    "open-terminal",
                    if self.terminal.open {
                        "Hide terminal (Ctrl+`)"
                    } else {
                        "Terminal in this session’s folder (Ctrl+`)"
                    },
                    IconName::SquareTerminal,
                    selected || self.terminal.open,
                )
                .debug_selector(|| "open-terminal".into())
                .when(self.terminal.open, |d| {
                    d.text_color(rgb(self.palette().accent))
                })
                .when(selected || self.terminal.open, |d| {
                    d.on_click(cx.listener(move |this, event, window, cx| {
                        if floating || this.title_action_allowed(event) {
                            this.toggle_terminal(window, cx)
                        }
                    }))
                })
            }))
            .children((fits > 6).then(|| {
                self.icon_button(
                    "open-browser",
                    if self.browser_showing() {
                        "Hide browser (Ctrl+Shift+B)"
                    } else {
                        "Browser (Ctrl+Shift+B)"
                    },
                    IconName::Globe,
                    selected || self.browser_showing(),
                )
                .debug_selector(|| "open-browser".into())
                .when(self.browser_showing(), |d| {
                    d.text_color(rgb(self.palette().accent))
                })
                .when(selected || self.browser_showing(), |d| {
                    d.on_click(cx.listener(move |this, event, window, cx| {
                        if floating || this.title_action_allowed(event) {
                            this.toggle_browser(window, cx)
                        }
                    }))
                })
            }))
            .children((fits > 3).then(|| {
                self.icon_button(
                    "open-history",
                    "Conversation history",
                    IconName::BookOpen,
                    selected,
                )
                .debug_selector(|| "open-history".into())
                .when(selected, |d| {
                    d.on_click(cx.listener(move |this, event, window, cx| {
                        if !(floating || this.title_action_allowed(event)) {
                            return;
                        }
                        this.open_feature(Screen::History, window, cx)
                    }))
                })
            }))
            .children((fits > 4).then(|| {
                self.icon_button("open-session", "Session details", IconName::Info, selected)
                    .debug_selector(|| "open-session".into())
                    .when(selected, |d| {
                        d.on_click(cx.listener(move |this, event, window, cx| {
                            if !(floating || this.title_action_allowed(event)) {
                                return;
                            }
                            this.open_feature(Screen::Session, window, cx)
                        }))
                    })
            }))
            .children((fits > 5).then(|| {
                self.icon_button(
                    "open-model",
                    "Change model or effort",
                    IconName::Settings2,
                    model_enabled,
                )
                .debug_selector(|| "open-model".into())
                .when(model_enabled, |d| {
                    d.on_click(cx.listener(move |this, event, window, cx| {
                        if !(floating || this.title_action_allowed(event)) {
                            return;
                        }
                        this.open_feature(Screen::Model, window, cx)
                    }))
                })
            }))
            .children((fits > 7).then(|| self.handoff_action(floating, cx)))
    }

    /// "Continue with…": another agent's successor (see `handoff.rs`). A Fleet
    /// Manager's page explains why ordinary handoff is not offered.
    fn handoff_action(&self, floating: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let session = self.selected_session();
        let withheld = session.and_then(|s| self.no_work_there(s));
        let enabled =
            session.is_some() && withheld.is_none() && self.view.shell.connected && !self.demo;
        let label = match session.map(wks_native::launch::handoff::target) {
            _ if withheld.is_some() => "This hub may not send work to that machine",
            Some(Ok(Provider::Claude)) => "Continue with Claude…",
            Some(Ok(_)) => "Continue with Codex…",
            _ => "Continue with another provider…",
        };
        self.icon_button("open-handoff", label, IconName::ArrowRight, enabled)
            .debug_selector(|| "open-handoff".into())
            .when(enabled, |d| {
                d.on_click(cx.listener(move |this, event, window, cx| {
                    if !(floating || this.title_action_allowed(event)) {
                        return;
                    }
                    this.open_feature(Screen::Handoff, window, cx)
                }))
            })
    }

    pub(in crate::ui) fn quiet_button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        icon: impl Into<Icon>,
        enabled: bool,
    ) -> Stateful<Div> {
        let p = self.palette();
        interactive_control(div().id(id.into()), p, enabled)
            .px_2()
            .py_2()
            .rounded(px(p.control_radius))
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .text_size(px(scale::META))
            .text_color(rgb(if enabled { p.muted } else { p.disabled }))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover_text_style(|s| s.bg(rgb(p.selected)).text_color(rgb(p.text)))
                    .active_text_style(|s| s.bg(rgb(p.border)).text_color(rgb(p.text)))
            })
            .child(Icon::new(icon).size(px(icon_size::SM)))
            .child(label)
    }

    /// A rounded composer action with icon and label: tonal at rest, or
    /// filled when it is the composer's primary action.
    pub(in crate::ui) fn pill_button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        icon: IconName,
        enabled: bool,
        primary: bool,
    ) -> Stateful<Div> {
        let p = self.palette();
        let (bg, fg, hover, pressed) = match (enabled, primary) {
            (false, _) => (p.selected, p.disabled, p.selected, p.selected),
            (true, true) => (p.primary, p.on_primary, p.primary_hover, p.primary_pressed),
            (true, false) => (p.selected, p.text, p.border, p.border),
        };
        interactive_control(div().id(id.into()), p, enabled)
            .h(px(control::HEIGHT))
            .pl(px(10.))
            .pr(px(12.))
            .rounded_full()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_shrink_0()
            .bg(rgb(bg))
            .text_size(px(scale::META))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(fg))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover_text_style(|s| s.bg(rgb(hover)))
                    .active_text_style(|s| s.bg(rgb(pressed)))
            })
            .child(Icon::new(icon).size(px(icon_size::MD)))
            .child(label)
    }

    pub(in crate::ui) fn icon_button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        icon: impl Into<Icon>,
        enabled: bool,
    ) -> Stateful<Div> {
        self.icon_button_style(id, label, icon, enabled, false)
    }

    /// An action on a message or a card in the chat, there while the pointer is
    /// on it (the row is the "message" group).
    pub(in crate::ui) fn message_icon_button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        icon: impl Into<Icon>,
    ) -> Stateful<Div> {
        self.icon_button(id, label, icon, true)
            .size(px(control::HEIGHT_XS))
            .opacity(0.)
            .group_hover("message", |style| style.opacity(1.))
    }

    pub(in crate::ui) fn primary_icon_button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        icon: impl Into<Icon>,
        enabled: bool,
    ) -> Stateful<Div> {
        self.icon_button_style(id, label, icon, enabled, true)
    }

    fn icon_button_style(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        icon: impl Into<Icon>,
        enabled: bool,
        primary: bool,
    ) -> Stateful<Div> {
        let p = self.palette();
        interactive_control(div().id(id.into()), p, enabled)
            .size(px(control::HEIGHT_SM))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .text_color(rgb(if enabled { p.muted } else { p.disabled }))
            .when(primary, |d| {
                d.bg(rgb(if enabled { p.primary } else { p.selected }))
                    .text_color(rgb(if enabled { p.on_primary } else { p.disabled }))
            })
            .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover_text_style(|s| {
                        s.bg(rgb(if primary { p.primary_hover } else { p.selected }))
                            .text_color(rgb(if primary { p.on_primary } else { p.text }))
                    })
                    .active_text_style(|s| {
                        s.bg(rgb(if primary { p.primary_pressed } else { p.border }))
                            .text_color(rgb(if primary { p.on_primary } else { p.text }))
                    })
            })
            .child(Icon::new(icon).size(px(icon_size::MD)))
    }

    /// A button for actions that stop or remove something: a faint error
    /// wash at rest, error-toned, never mistaken for the page's primary action.
    pub(in crate::ui) fn danger_button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        enabled: bool,
    ) -> Stateful<Div> {
        let p = self.palette();
        let tint = |alpha: f32| gpui::Hsla::from(rgb(p.error)).opacity(alpha);
        interactive_control(div().id(id.into()), p, enabled)
            .min_h(px(control::HEIGHT))
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .justify_center()
            .font_weight(FontWeight::MEDIUM)
            .rounded(px(p.control_radius))
            .text_size(px(scale::META))
            .text_color(rgb(if enabled { p.error } else { p.disabled }))
            .bg(if enabled {
                tint(alpha::TONE)
            } else {
                tonal(p, alpha::FAINT)
            })
            .when(enabled, |d| {
                d.hover_text_style(move |s| s.bg(tint(alpha::TONE_HOVER)).text_color(rgb(p.error)))
                    .active_text_style(move |s| {
                        s.bg(tint(alpha::TONE_PRESSED)).text_color(rgb(p.error))
                    })
            })
            .child(label.into())
    }

    /// Scrolling page body for every non-chat screen. Where the app draws its
    /// own caption the top strip is window chrome: it drags the window and
    /// keeps page actions clear of the minimize / maximize / close buttons.
    pub(in crate::ui) fn page_view(
        &self,
        id: &'static str,
        max_width: f32,
        short: bool,
        content: impl IntoElement,
    ) -> Div {
        self.page_frame(
            Self::page_scroller(id, short)
                .child(div().w_full().max_w(px(max_width)).mx_auto().child(content)),
        )
    }

    /// [`Self::page_view`] that does not scroll itself: `content` fills it and
    /// scrolls its own parts, so a header or a rail can stay put.
    pub(in crate::ui) fn page_fixed(
        &self,
        id: &'static str,
        max_width: f32,
        short: bool,
        content: impl IntoElement,
    ) -> Div {
        self.page_frame(
            Self::page_inset(id, short).child(
                div()
                    .size_full()
                    .max_w(px(max_width))
                    .mx_auto()
                    .child(content),
            ),
        )
    }

    /// [`Self::page_view`] whose items are the scroll container's own
    /// children, so `scroll` can bring one into view by its index.
    pub(in crate::ui) fn page_list(
        &self,
        id: &'static str,
        max_width: f32,
        short: bool,
        scroll: &gpui::ScrollHandle,
        items: Vec<gpui::AnyElement>,
    ) -> Div {
        self.page_frame(
            Self::page_scroller(id, short)
                .track_scroll(scroll)
                .flex()
                .flex_col()
                .children(
                    items
                        .into_iter()
                        .map(|item| div().w_full().max_w(px(max_width)).mx_auto().child(item)),
                ),
        )
    }

    fn page_scroller(id: &'static str, short: bool) -> Stateful<Div> {
        Self::page_inset(id, short)
            .overflow_y_scroll()
            .pb(px(if short { 16. } else { 32. }))
    }

    fn page_inset(id: &'static str, short: bool) -> Stateful<Div> {
        div()
            .id(id)
            .size_full()
            .px(px(if short { 16. } else { 24. }))
            .pt(px(if custom_caption() {
                PAGE_CAPTION_INSET
            } else if short {
                12.
            } else {
                24.
            }))
    }

    fn page_frame(&self, scroller: Stateful<Div>) -> Div {
        let p = self.palette();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(rgb(p.chat))
            .child(scroller)
            .children(page_drag_strip())
    }

    /// The one page header: optional back action, overline, title and a
    /// wrapped description, with trailing actions on the right.
    pub(in crate::ui) fn page_header(
        &self,
        back: Option<Stateful<Div>>,
        overline_text: Option<&'static str>,
        title: impl Into<SharedString>,
        description: Option<SharedString>,
        trailing: Option<AnyElement>,
        short: bool,
    ) -> Div {
        let p = self.palette();
        div()
            .debug_selector(|| "page-header".into())
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .children(back.map(|back| div().flex().child(back.ml(px(-10.)))))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(overline_text.map(|text| overline(text, p)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                div()
                                    .debug_selector(|| "page-title".into())
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(if short {
                                        scale::TITLE_SHORT
                                    } else {
                                        scale::TITLE
                                    }))
                                    .font_weight(FontWeight::BOLD)
                                    .child(title.into()),
                            )
                            .children(trailing.map(|t| {
                                div()
                                    .debug_selector(|| "page-actions".into())
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(t)
                            })),
                    )
                    .children(description.map(|text| {
                        div()
                            .text_size(px(scale::META))
                            .line_height(gpui::relative(1.45))
                            .text_color(rgb(p.muted))
                            .child(text)
                    })),
            )
    }
}

/// The window-chrome strip across the top of a page, when the app draws its
/// own caption: drags the window, stops short of the caption buttons.
pub(in crate::ui) fn page_drag_strip() -> Option<Div> {
    custom_caption().then(|| {
        drag_region(div())
            .debug_selector(|| "page-drag-region".into())
            .absolute()
            .top_0()
            .left_0()
            .right(px(CAPTION_WIDTH))
            .h(px(PAGE_CAPTION_INSET - 8.))
    })
}

/// The title capsule's corner radius (half its 40px height); the notice
/// island under it keeps the same curve.
/// The tools the title capsule reveals, and what each takes with its gap.
pub(in crate::ui) const TITLE_TOOLS: usize = 8;
pub(in crate::ui) const TITLE_TOOL: f32 = control::HEIGHT_SM + 2.;
pub(in crate::ui) const ISLAND_RADIUS: f32 = 20.;
/// Shown while older retained messages are left out of the transcript.
const OMITTED_NOTICE: &str =
    "Showing recent messages. Open History to browse older retained messages.";

/// Top inset of pages under an app-drawn caption: the caption's height plus
/// breathing room, all of it drag surface except the caption buttons.
pub(in crate::ui) const PAGE_CAPTION_INSET: f32 = CAPTION_HEIGHT + 8.;

/// Windows draws no system title bar; the app owns the caption buttons and the
/// drag regions. `WKS_NATIVE_CAPTION=1` previews the same chrome elsewhere.
pub(crate) fn custom_caption() -> bool {
    #[cfg(feature = "ui-tests")]
    if FORCE_CAPTION.get() {
        return true;
    }
    cfg!(target_os = "windows") || std::env::var_os("WKS_NATIVE_CAPTION").is_some()
}

// Per thread, like the test zoom: concurrent GPUI tests must not see another
// test's caption preview.
#[cfg(feature = "ui-tests")]
thread_local! {
    pub(in crate::ui) static FORCE_CAPTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Width reserved at the top-right for the caption buttons.
pub(in crate::ui) const CAPTION_WIDTH: f32 = 46. * 3.;
/// Height of the caption buttons' strip.
pub(in crate::ui) const CAPTION_HEIGHT: f32 = 32.;

impl Workspace {
    /// Minimize / maximize / close at the window's top-right, painted over
    /// everything. On Windows the OS handles them through hit-test areas, which
    /// keeps native behavior (snap layouts on maximize, close confirmation via
    /// `on_window_should_close`); elsewhere they act on click.
    pub(in crate::ui) fn render_caption(&self, window: &Window) -> Option<impl IntoElement> {
        if !custom_caption() {
            return None;
        }
        let p = self.palette();
        let native = cfg!(target_os = "windows");
        let maximized = window.is_maximized();
        let button = |id: &'static str, icon: IconName, area: gpui::WindowControlArea| {
            let close = matches!(area, gpui::WindowControlArea::Close);
            div()
                .id(id)
                .debug_selector(move || format!("caption-{id}"))
                .w(px(46.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(p.muted))
                .when(close, |d| d.rounded_tr(px(p.panel_radius)))
                .hover(move |s| {
                    if close {
                        s.bg(rgb(0xc42b1c)).text_color(rgb(0xffffff))
                    } else {
                        s.bg(rgb(p.selected)).text_color(rgb(p.text))
                    }
                })
                .when(native, |d| d.window_control_area(area))
                .when(!native, |d| {
                    d.on_click(move |_, window, _| match area {
                        gpui::WindowControlArea::Min => window.minimize_window(),
                        gpui::WindowControlArea::Max => window.zoom_window(),
                        _ => window.remove_window(),
                    })
                })
                .child(Icon::new(icon).size(px(icon_size::LG)))
        };
        Some(
            gpui::deferred(
                div()
                    .id("window-caption")
                    .debug_selector(|| "window-caption".into())
                    .absolute()
                    .top_0()
                    .right_0()
                    .h(px(CAPTION_HEIGHT))
                    .flex()
                    .occlude()
                    .child(button(
                        "minimize",
                        IconName::WindowMinimize,
                        gpui::WindowControlArea::Min,
                    ))
                    .child(button(
                        "maximize",
                        if maximized {
                            IconName::WindowRestore
                        } else {
                            IconName::WindowMaximize
                        },
                        gpui::WindowControlArea::Max,
                    ))
                    .child(button(
                        "close",
                        IconName::WindowClose,
                        gpui::WindowControlArea::Close,
                    )),
            )
            .with_priority(1),
        )
    }
}

/// Marks an otherwise-empty area as the window's title bar (drag to move,
/// double-click to maximize) when the app draws its own caption.
pub(in crate::ui) fn drag_region<E: InteractiveElement>(element: E) -> E {
    if custom_caption() {
        // GPUI's focusable shell prevents default on mouse-down. Windows sends
        // WM_NCLBUTTONDOWN through those listeners before DefWindowProc starts
        // the move, so the drag surface must exclude the shell's hitbox too.
        // BlockMouse also excludes underlying transcript selection; later
        // occluding title pills/buttons still exclude this drag hitbox.
        let element = element.occlude();
        let element = if cfg!(target_os = "windows") {
            element.window_control_area(gpui::WindowControlArea::Drag)
        } else {
            element
        };
        // Observe the real Div hitbox in the cross-platform harness. This
        // listener changes neither default handling nor event propagation.
        #[cfg(all(test, feature = "ui-tests"))]
        let element = element.on_mouse_down(gpui::MouseButton::Left, |_, _, _| {
            DRAG_HIT.set(true);
        });
        element
    } else {
        element
    }
}

#[cfg(all(test, feature = "ui-tests"))]
thread_local! {
    pub(in crate::ui) static DRAG_HIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests {
    use super::{Tone, notice_tone};

    #[test]
    fn notices_read_by_what_they_say() {
        assert_eq!(notice_tone("Name saved"), Tone::Success);
        assert_eq!(
            notice_tone("Session created in an isolated worktree on wks/fix-login"),
            Tone::Success
        );
        assert_eq!(
            notice_tone(
                "Session created in the project folder: no isolated worktree (not a git repository)"
            ),
            Tone::Warning
        );
        assert_eq!(
            notice_tone("Switched to Codex: it picks up from a summary of the conversation"),
            Tone::Success
        );
        assert_eq!(notice_tone("Pinned /work/api"), Tone::Success);
        assert_eq!(
            notice_tone("Pushed. Now tracking origin/fix-login."),
            Tone::Success
        );
        assert_eq!(notice_tone("Opened pull request #12."), Tone::Success);
        assert_eq!(notice_tone("Saving project…"), Tone::Loading);
        assert_eq!(notice_tone("Attachment failed: too large"), Tone::Error);
        assert_eq!(
            notice_tone("Could not open the attachment picker."),
            Tone::Error
        );
        assert_eq!(
            notice_tone("This provider cannot be resumed by the native client yet."),
            Tone::Error
        );
        assert_eq!(
            notice_tone("Use a name of at most 200 characters."),
            Tone::Warning
        );
        // Failure wins over a trailing ellipsis.
        assert_eq!(notice_tone("Could not reconnect…"), Tone::Error);
        // Controller receipts for model/effort changes and new sessions.
        assert_eq!(
            notice_tone("Change queued; the provider will apply it when ready"),
            Tone::Info
        );
        assert_eq!(notice_tone("Model change accepted: opus"), Tone::Success);
        assert_eq!(notice_tone("Session created"), Tone::Success);
        assert_eq!(
            notice_tone(
                "Session created. Initial message delivery was not confirmed; check the conversation before sending the retained draft."
            ),
            Tone::Warning
        );
        assert_eq!(
            notice_tone("Model change refused: unsupported"),
            Tone::Error
        );
    }
}
