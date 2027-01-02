//! The Workspace window. Views are grouped by bounded context (`sessions/`,
//! `conversation/`, `launch/`, `fleet/`, `usage/`, `workspace/`, `topology/`,
//! `shell/`); `kit/` holds the shared widgets and design tokens.
mod browser;
mod conversation;
mod fleet;
mod kit;
mod launch;
mod sessions;
mod shell;
mod topology;
mod usage;
mod workspace;

use chrome::ControlTextStyle;
pub(crate) use chrome::custom_caption;
use gpui::{
    Animation, AnimationExt, App, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable,
    FontWeight, KeyBinding, ListAlignment, ListOffset, ListScrollEvent, ListState, Render,
    SharedString, Stateful, Task, Window, actions, canvas, div, list, prelude::*, rgb,
    uniform_list,
};
// The shared widgets are the UI prelude: every view reaches them by name
// through `use super::*`.
use kit::{
    chrome, fixed_rows, gauge, link_menu, markdown, memo, motion, scroll, smooth_scroll, syntax,
    tokens, typography, window_destroy,
};
use tokens::{alpha, chat, control, icon_size, radius, scale};
// The views this window composes.
use conversation::{island, plan, side_chat, split, tools, transcript};
use sessions::{
    async_questions, background_tasks, children, cleanup, kept, message_queue, session_tools,
    terminal, turn_changes,
};
use shell::{bus_commands, features, portrait, settings, theme_editor};
use topology::{overload, remote};
use usage::cache;
use workspace::{explorer, pr_diff, projects, pull_request, review};

/// Interface size multiplier on top of the OS display scale (which GPUI
/// already applies): 1.0 = 100%. Every literal size in the UI goes through
/// [`px`], and gpui-component's rem-based widgets follow the theme font size,
/// which is set through `px` too, so one factor zooms the whole app.
#[cfg_attr(all(test, feature = "ui-tests"), allow(dead_code))]
static ZOOM_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3f80_0000);

// GPUI tests run concurrently, one per thread. A process-wide zoom set by
// one test would resize every other test's layout mid-assertion, so UI-test
// builds keep it per thread (each test's whole GPUI app lives on one).
#[cfg(all(test, feature = "ui-tests"))]
thread_local! {
    static TEST_ZOOM: std::cell::Cell<f32> = const { std::cell::Cell::new(1.) };
}

pub(crate) fn zoom() -> f32 {
    #[cfg(all(test, feature = "ui-tests"))]
    return TEST_ZOOM.get();
    #[cfg(not(all(test, feature = "ui-tests")))]
    f32::from_bits(ZOOM_BITS.load(std::sync::atomic::Ordering::Relaxed))
}

pub(crate) fn set_zoom(zoom: f32) {
    let zoom = if zoom.is_finite() {
        zoom.clamp(0.5, 2.5)
    } else {
        1.
    };
    #[cfg(all(test, feature = "ui-tests"))]
    TEST_ZOOM.set(zoom);
    #[cfg(not(all(test, feature = "ui-tests")))]
    ZOOM_BITS.store(zoom.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// Logical pixels at the current interface size. Shadows `gpui::px` for the
/// whole UI module tree (`use super::*`).
pub(crate) fn px(value: f32) -> gpui::Pixels {
    gpui::px(value * zoom())
}

/// Convert measured logical pixels (mouse, viewport) back to unzoomed units,
/// for values stored in settings.
pub(crate) fn unzoom(value: gpui::Pixels) -> f32 {
    f32::from(value) / zoom()
}
use gpui_component::{
    Icon, IconName,
    input::{Input, InputState},
    select::{SearchableVec, Select, SelectEvent, SelectState},
    text::TextView,
};
use launch::{PickerItem, model_items};
use shell::navigation::Screen;
use std::{collections::HashMap, sync::Arc};
use wks_native::controller::{Action, Command, Controller, NewSession, View};
use wks_native::conversation::timing::{self, TurnClock};
use wks_native::kernel::Provider;
use wks_native::launch::LaunchProvider;
use wks_native::launch::{CatalogKey, ModelChoice, Permission};
use wks_native::sessions::display_state::{DisplayState, Overlays};
use wks_native::sessions::kept_drafts::NEW_SESSION;
use wks_native::sessions::session::Session;
use wks_native::shell::appearance::{Appearance, Palette, preference_path};
use wks_native::shell::navigation::Settings;
use wks_native::workspace::projects::KnownProject;

const CHAT_WIDTH: f32 = 900.;

/// Fade height above the conversation dock; within its 12px of transcript padding.
const DOCK_FADE: f32 = 12.;
/// Height the dock's cards keep however tall the composer grows, so an
/// approval or question set stays visible and scrollable beside a big draft.
const DOCK_CARDS_FLOOR: f32 = 72.;

/// Bundled provider marks and extra Lucide icons layered over
/// gpui-component's icon set.
pub struct Assets;

/// Embeds each bundled icon under its asset path.
macro_rules! bundled_icons {
    ($($path:literal),* $(,)?) => {
        fn bundled_icon(path: &str) -> Option<&'static [u8]> {
            match path {
                $($path => Some(include_bytes!(concat!("../assets/icons/", $path))),)*
                _ => None,
            }
        }
    };
}

bundled_icons!(
    "brand/claude.svg",
    "brand/openai.svg",
    "brand/antigravity.svg",
    "brand/juno.svg",
    "lucide/file-diff.svg",
    "lucide/message-square-plus.svg",
    "lucide/message-square.svg",
    "lucide/user-round.svg",
    "lucide/reply.svg",
    "lucide/smile-plus.svg",
    "lucide/megaphone.svg",
    "lucide/snowflake.svg",
    "lucide/git-branch.svg",
    "lucide/git-pull-request.svg",
    "lucide/history.svg",
    "lucide/server.svg",
    "lucide/ethernet-port.svg",
    "lucide/text-quote.svg",
    "lucide/ticket.svg",
    "lucide/bell-off.svg",
    "lucide/paperclip.svg",
    "lucide/hourglass.svg",
    "lucide/shield-check.svg",
    "lucide/rotate-cw.svg",
    "lucide/play.svg",
    "lucide/pause.svg",
    "lucide/monitor-smartphone.svg",
    "lucide/trash-2.svg",
    "lucide/mouse-pointer-2.svg",
    "lucide/ellipsis.svg",
    "lucide/square-dashed-mouse-pointer.svg",
);

impl gpui::AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        match bundled_icon(path) {
            Some(bytes) => Ok(Some(std::borrow::Cow::Borrowed(bytes))),
            None => gpui_component_assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        gpui_component_assets::Assets.list(path)
    }
}

pub fn configure_theme(appearance: Appearance, window: Option<&mut Window>, cx: &mut App) {
    configure_palette(appearance, appearance.palette(), window, cx);
}

/// Point the component library at `p`; `appearance` supplies the syntax
/// colors and light/dark mode (a custom theme passes the built-in it reads like).
pub fn configure_palette(
    appearance: Appearance,
    p: Palette,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    typography::register_fonts(cx);
    use gpui_component::{Theme, ThemeMode};
    Theme::change(
        if appearance.is_dark() {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        window,
        cx,
    );
    let theme = Theme::global_mut(cx);
    theme.colors.background = rgb(p.base).into();
    theme.colors.foreground = rgb(p.text).into();
    theme.colors.border = rgb(p.border).into();
    theme.colors.input = rgb(p.border).into();
    theme.colors.primary = rgb(p.primary).into();
    theme.colors.primary_hover = rgb(p.primary_hover).into();
    theme.colors.secondary_hover = rgb(p.selected).into();
    theme.colors.ring = rgb(p.accent).into();
    theme.colors.primary_foreground = rgb(p.on_primary).into();
    theme.colors.caret = rgb(p.accent).into();
    theme.colors.link = rgb(p.accent).into();
    theme.colors.muted = rgb(p.surface).into();
    theme.colors.muted_foreground = rgb(p.muted).into();
    theme.colors.switch = rgb(p.selected).into();
    theme.colors.switch_thumb = rgb(if appearance.is_dark() {
        p.text
    } else {
        p.surface
    })
    .into();
    theme.colors.popover = rgb(p.surface).into();
    theme.colors.popover_foreground = rgb(p.text).into();
    // Text selection is translucent and painted beneath the glyphs (see the
    // vendored Inline patch), so selected text keeps its syntax colors.
    theme.colors.selection = gpui::rgba(p.selection).into();
    theme.highlight_theme = syntax::highlight_theme(appearance);
    theme.font_size = px(15.);
    theme.font_family = "Inter".into();
    theme.mono_font_family = "JetBrains Mono".into();
    theme.mono_font_size = px(13.);
    theme.radius = px(p.control_radius);
}

fn mono_font() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "JetBrains Mono"
    }
}

// Same brace-and-cursor geometry as desktop components/Brand.tsx.
fn brand_mark(size: f32, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(1.))
        .font_family(mono_font())
        .text_size(px(size))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(p.accent))
        .child("{")
        .child(
            div()
                .w(px(size * 0.22))
                .h(px(size * 0.72))
                .rounded(px(radius::HAIRLINE))
                .bg(rgb(p.accent)),
        )
        .child("}")
}

/// Which rows a view shows, cheaply: what row-derived state is keyed on.
type RowsSignature = (
    Option<wks_native::kernel::SessionId>,
    Option<wks_native::kernel::AgentId>,
    bool,
    u64,
    usize,
    Option<u64>,
);

/// What the turn duration labels were built from: the rows and the
/// selected session's completed turns.
/// How long the window may sit in the background before the app counts as
/// away and lets a sleep-on-idle host sleep.
/// Said when a message would resume a session while another launch is on
/// its way: one launch at a time, and the draft stays to send once it is.
const LAUNCH_BUSY: &str =
    "Another session is starting; send this once it is up. Your message is still here.";
/// The same, when the launch on its way resumes this very session (asked
/// from another window): it is coming up already.
const RESUME_BUSY: &str =
    "This session is already resuming; send this once it is up. Your message is still here.";

/// A finished turn's seen mark: its session, and the mark's time.
type SeenMark = (String, i64);

/// How often one finished-turn mark the hub refused is asked again.
const MAX_SEEN_RETRIES: u32 = 3;

const AWAY_AFTER: std::time::Duration = std::time::Duration::from_secs(5 * 60);

type DurationLabelsKey = (RowsSignature, Option<(usize, Option<i64>)>);

/// A session's sidebar children and the subagents inventory they came from.
type SidebarChildren = (
    Arc<Vec<wks_native::sessions::child_agents::Subagent>>,
    std::rc::Rc<Vec<wks_native::sessions::child_agents::ChildAgent>>,
);

fn rows_signature(view: &View) -> RowsSignature {
    (
        view.sessions.selected.clone(),
        view.sessions
            .child
            .as_ref()
            .map(|child| child.agent.clone()),
        view.conversation.loading,
        view.conversation.transcript.revision,
        view.conversation.transcript.rows.len(),
        view.conversation.transcript.rows.back().map(|row| row.key),
    )
}

/// The working indicator, `{ | }`: still, muted braces around a centred accent
/// bar that fades down and back every 2.4s. Nothing travels, so many at once
/// stay calm. Under reduced motion the bar rests at full strength.
fn brand_spinner(size: f32, p: Palette) -> Div {
    let bar_width = (size * 0.18).round().max(2.);
    let track_width = (size * 0.85).round();
    let faded = gpui::bounce(gpui::ease_in_out)(motion::breathing(
        std::time::Duration::from_millis(2400),
        0.,
    ));
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px((size * 0.06).max(1.)))
        .font_family(mono_font())
        .text_size(px(size))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(p.muted))
        .child("{")
        .child(
            div()
                .relative()
                .w(px(track_width))
                .h(px(size * 0.72))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .w(px(bar_width))
                        .h_full()
                        .rounded(px((size * 0.05).max(1.)))
                        .bg(rgb(p.accent))
                        .left(px((track_width - bar_width) / 2.))
                        .opacity(1. - 0.8 * faded),
                ),
        )
        .child("}")
}

/// A row's mark in the sidebar: the loader's fading bar while it works, else a
/// dot in the colour of what it waits for.
fn session_mark(mark: wks_native::kernel::sidebar::mark::Mark, p: Palette) -> Div {
    use wks_native::kernel::sidebar::mark::Mark;
    if mark != Mark::Working {
        return status_dot(tone_color(mark.tone(), p));
    }
    let faded = gpui::bounce(gpui::ease_in_out)(motion::breathing(
        std::time::Duration::from_millis(2400),
        0.,
    ));
    still_mark(p.accent).opacity(1. - 0.6 * faded)
}

/// The working mark's bar, at rest.
fn still_mark(color: u32) -> Div {
    div()
        .w(px(3.))
        .h(px(11.))
        .flex_shrink_0()
        .rounded(px(radius::HAIRLINE))
        .bg(rgb(color))
}

fn status_dot(color: u32) -> Div {
    div()
        .size(px(6.))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(color))
}

fn overline(label: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .text_size(px(chrome::scale::OVERLINE))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.muted))
        .child(label.into())
}

fn keycap(label: &'static str, p: Palette) -> Div {
    div()
        .px_1()
        .rounded(px(radius::TAG))
        .bg(rgb(p.surface))
        .text_size(px(scale::OVERLINE))
        .font_family(mono_font())
        .text_color(rgb(p.muted))
        .child(label)
}

/// The status label and its colour for a session row, without the shared
/// open set or archive (a History row): see [`state_label`].
fn session_status(session: &Session, p: Palette) -> (&str, u32) {
    state_label(session.display_state(Overlays::NONE), p)
}

/// The palette colour of a shared status tone.
fn tone_color(tone: wks_native::kernel::sidebar::status::Tone, p: Palette) -> u32 {
    use wks_native::kernel::sidebar::status::Tone;
    match tone {
        Tone::Muted => p.muted,
        Tone::Disabled => p.disabled,
        Tone::Busy => p.busy,
        Tone::Warning => p.warning,
        Tone::Success => p.success,
        Tone::Error => p.error,
        Tone::Accent => p.accent,
    }
}

/// The label and colour a Display state reads as.
fn state_label(state: DisplayState<'_>, p: Palette) -> (&str, u32) {
    let word = wks_native::kernel::sidebar::status::display(state);
    (word.label, tone_color(word.tone, p))
}

fn session_badge(session: &Session, p: Palette, connected: bool) -> Div {
    let (label, color) = if connected {
        session_status(session, p)
    } else {
        ("Offline", p.muted)
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(scale::CAPTION))
        .text_color(rgb(color))
        .child(if connected && session.working() {
            brand_spinner(12., p)
        } else {
            status_dot(color)
        })
        .child(label.to_owned())
}

actions!(
    native,
    [
        SendMessage,
        ComposerEnter,
        SendNow,
        QueueMessage,
        SlashUp,
        SlashDown,
        SlashAccept,
        SlashEnter,
        SlashClose,
        RefUp,
        RefDown,
        RefAccept,
        RefEnter,
        RefClose,
        ModelMenuClose,
        PickCancel,
        QueueEditSave,
        QueueEditCancel,
        CommentSave,
        CommentClose,
        SubmitAsyncAnswers,
        SubmitAnswers,
        AnswerEnter,
        CreateSession,
        NextSession,
        PreviousSession,
        NextWaiting,
        AllowPending,
        DenyPending,
        FocusComposer,
        QuoteSelection,
        Refresh,
        NormalMode,
        ShowProjects,
        ShowSettings,
        ShowConversation,
        ShowHistory,
        ShowChanges,
        ShowSetup,
        ShowDesignSystem,
        ShowSessionDetails,
        ShowModel,
        ShowJobs,
        ShowHosts,
        ShowTickets,
        ShowServers,
        ShowPullRequests,
        Search,
        OpenProject,
        FirstItem,
        LastItem,
        PageUp,
        PageDown,
        CycleTheme,
        ToggleVim,
        CycleProvider,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ViewerTab,
        DialogTab,
        DialogTabBack,
        ViewerToggleSource,
        ViewerFind,
        FindInChat,
        FindOlder,
        FindNewer,
        ViewerSave,
        OpenEditor,
        SearchProject,
        ToggleTerminal,
        ToggleBrowser,
        SwitchSession,
        SearchEnter,
        OpenBeside,
        PreviousChat,
        NextChat,
        CloseChat,
        Quit
    ]
);

/// How the composer's draft leaves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Submit {
    /// The ordinary send: steers a running turn, else starts one.
    Send,
    /// Read immediately, setting the running work aside.
    Now,
    /// Held by the hub until the turn ends.
    Queue,
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", NormalMode, Some("Workspace")),
        KeyBinding::new("escape", NormalMode, Some("Workspace > Input")),
        KeyBinding::new("ctrl-,", ShowSettings, Some("Workspace")),
        KeyBinding::new("cmd-,", ShowSettings, Some("Workspace")),
        KeyBinding::new("ctrl-p", ShowProjects, Some("Workspace")),
        KeyBinding::new("ctrl-k", SwitchSession, Some("Workspace")),
        KeyBinding::new("cmd-k", SwitchSession, Some("Workspace")),
        KeyBinding::new("ctrl-k", SwitchSession, Some("Workspace > Input")),
        KeyBinding::new("cmd-k", SwitchSession, Some("Workspace > Input")),
        KeyBinding::new("ctrl-\\", OpenBeside, Some("Workspace")),
        KeyBinding::new("cmd-\\", OpenBeside, Some("Workspace")),
        KeyBinding::new("ctrl-alt-left", PreviousChat, Some("Workspace")),
        KeyBinding::new("ctrl-alt-right", NextChat, Some("Workspace")),
        // Out of an open file too.
        KeyBinding::new("ctrl-alt-left", PreviousChat, Some("FileViewer")),
        KeyBinding::new("ctrl-alt-right", NextChat, Some("FileViewer")),
        KeyBinding::new("ctrl-w h", PreviousChat, Some("VimNormal && Chats")),
        KeyBinding::new("ctrl-w l", NextChat, Some("VimNormal && Chats")),
        KeyBinding::new("ctrl-w k", PreviousChat, Some("VimNormal && Chats")),
        KeyBinding::new("ctrl-w j", NextChat, Some("VimNormal && Chats")),
        KeyBinding::new("ctrl-w q", CloseChat, Some("VimNormal && Chats")),
        KeyBinding::new("ctrl-=", ZoomIn, Some("Workspace")),
        KeyBinding::new("ctrl-+", ZoomIn, Some("Workspace")),
        KeyBinding::new("ctrl--", ZoomOut, Some("Workspace")),
        KeyBinding::new("ctrl-0", ZoomReset, Some("Workspace")),
        KeyBinding::new("cmd-=", ZoomIn, Some("Workspace")),
        KeyBinding::new("cmd-+", ZoomIn, Some("Workspace")),
        KeyBinding::new("cmd--", ZoomOut, Some("Workspace")),
        KeyBinding::new("cmd-0", ZoomReset, Some("Workspace")),
        KeyBinding::new("cmd-p", ShowProjects, Some("Workspace")),
        KeyBinding::new("t", CycleTheme, Some("VimNormal")),
        KeyBinding::new("v", ToggleVim, Some("VimNormal")),
        KeyBinding::new("a", CycleProvider, Some("VimNormal")),
        KeyBinding::new("j", NextSession, Some("VimNormal")),
        KeyBinding::new("k", PreviousSession, Some("VimNormal")),
        KeyBinding::new("i", FocusComposer, Some("VimNormal")),
        // A chat text view holds focus once text is selected in it.
        KeyBinding::new("r", QuoteSelection, Some("Workspace > TextView")),
        KeyBinding::new("n", CreateSession, Some("VimNormal")),
        KeyBinding::new("/", Search, Some("VimNormal")),
        KeyBinding::new("g p", ShowProjects, Some("VimNormal")),
        KeyBinding::new("g s", ShowSettings, Some("VimNormal")),
        KeyBinding::new("g c", ShowConversation, Some("VimNormal")),
        KeyBinding::new("g h", ShowHistory, Some("VimNormal")),
        KeyBinding::new("g d", ShowChanges, Some("VimNormal")),
        KeyBinding::new("g a", ShowSetup, Some("VimNormal")),
        KeyBinding::new("g y", ShowDesignSystem, Some("VimNormal")),
        KeyBinding::new("g e", ShowSessionDetails, Some("VimNormal")),
        KeyBinding::new("g m", ShowModel, Some("VimNormal")),
        KeyBinding::new("g j", ShowJobs, Some("VimNormal")),
        KeyBinding::new("g o", ShowHosts, Some("VimNormal")),
        KeyBinding::new("g v", ShowServers, Some("VimNormal")),
        KeyBinding::new("g i", ShowTickets, Some("VimNormal")),
        KeyBinding::new("g r", ShowPullRequests, Some("VimNormal")),
        KeyBinding::new("h", ShowProjects, Some("VimNormal")),
        KeyBinding::new("l", OpenProject, Some("VimNormal")),
        KeyBinding::new("enter", OpenProject, Some("VimNormal")),
        KeyBinding::new("g g", FirstItem, Some("VimNormal")),
        KeyBinding::new("shift-g", LastItem, Some("VimNormal")),
        KeyBinding::new("ctrl-u", PageUp, Some("VimNormal")),
        KeyBinding::new("ctrl-d", PageDown, Some("VimNormal")),
        KeyBinding::new("ctrl-n", CreateSession, Some("Workspace")),
        KeyBinding::new("cmd-n", CreateSession, Some("Workspace")),
        KeyBinding::new("ctrl-enter", SendMessage, Some("Workspace")),
        KeyBinding::new("cmd-enter", SendMessage, Some("Workspace")),
        // Input owns its own Enter bindings, so match the focused editor's
        // context as well; a root-only binding loses to its newline action.
        KeyBinding::new("ctrl-enter", SendMessage, Some("Workspace > Input")),
        KeyBinding::new("cmd-enter", SendMessage, Some("Workspace > Input")),
        // Inside the question picker Ctrl/Cmd+Enter sends its answers, never
        // the composer draft. Same depth as the Input binding above, so these
        // must come after it to win.
        KeyBinding::new("ctrl-enter", SubmitAnswers, Some("QuestionPicker")),
        KeyBinding::new("cmd-enter", SubmitAnswers, Some("QuestionPicker")),
        KeyBinding::new("ctrl-enter", SubmitAnswers, Some("QuestionPicker > Input")),
        KeyBinding::new("cmd-enter", SubmitAnswers, Some("QuestionPicker > Input")),
        // Enter in a typed answer: send or move on, never a newline.
        KeyBinding::new("enter", AnswerEnter, Some("QuestionPicker > Input")),
        // Settings → Keyboard → Send with Enter: only the chat composer carries
        // the ComposerEnter context, so every other field keeps its Enter.
        KeyBinding::new("enter", ComposerEnter, Some("ComposerEnter > Input")),
        KeyBinding::new(
            "shift-enter",
            gpui_component::input::Enter { secondary: false },
            Some("ComposerEnter > Input"),
        ),
        // While the agent works: the send key steers the running turn, Tab
        // (with a draft) queues it for the turn's end, and send-now asks the
        // agent to read it immediately. With Enter sending, Ctrl/Cmd+Enter is
        // send now; Ctrl/Cmd+Shift+Enter is in either mode. Same depth as the
        // Input bindings above, so these come after them to win.
        KeyBinding::new("ctrl-enter", SendNow, Some("ComposerEnter > Input")),
        KeyBinding::new("cmd-enter", SendNow, Some("ComposerEnter > Input")),
        KeyBinding::new("ctrl-shift-enter", SendNow, Some("Composer > Input")),
        KeyBinding::new("cmd-shift-enter", SendNow, Some("Composer > Input")),
        KeyBinding::new("tab", QueueMessage, Some("Composer > Input")),
        // The session search doubles as a switcher (Ctrl+K): Enter opens the
        // match. An action, so the key never reaches the input as text.
        KeyBinding::new("enter", SearchEnter, Some("SessionSearch > Input")),
        // The open `/` menu (its context exists only while it shows rows)
        // takes the keys that move through and pick from it, ahead of the
        // composer's own Enter, Tab and arrows.
        KeyBinding::new("up", SlashUp, Some("SlashMenu > Input")),
        KeyBinding::new("down", SlashDown, Some("SlashMenu > Input")),
        KeyBinding::new("enter", SlashEnter, Some("SlashMenu > Input")),
        KeyBinding::new("tab", SlashAccept, Some("SlashMenu > Input")),
        KeyBinding::new("escape", SlashClose, Some("SlashMenu > Input")),
        // The open `#` or `@` menu, the same way.
        KeyBinding::new("up", RefUp, Some("RefMenu > Input")),
        KeyBinding::new("down", RefDown, Some("RefMenu > Input")),
        KeyBinding::new("enter", RefEnter, Some("RefMenu > Input")),
        KeyBinding::new("tab", RefAccept, Some("RefMenu > Input")),
        KeyBinding::new("escape", RefClose, Some("RefMenu > Input")),
        // The open model menu: Escape closes it from its search or anywhere
        // in it, ahead of the search field's own Escape.
        KeyBinding::new("escape", ModelMenuClose, Some("ModelMenu > Input")),
        KeyBinding::new("escape", ModelMenuClose, Some("ModelMenu")),
        // The comment on a picked element, the same way.
        KeyBinding::new("escape", PickCancel, Some("BrowserPick > Input")),
        KeyBinding::new("escape", PickCancel, Some("BrowserPick")),
        // The queue panel's inline editor.
        KeyBinding::new("enter", QueueEditSave, Some("QueueEditor > Input")),
        KeyBinding::new("ctrl-enter", QueueEditSave, Some("QueueEditor > Input")),
        KeyBinding::new("cmd-enter", QueueEditSave, Some("QueueEditor > Input")),
        KeyBinding::new(
            "shift-enter",
            gpui_component::input::Enter { secondary: false },
            Some("QueueEditor > Input"),
        ),
        KeyBinding::new("escape", QueueEditCancel, Some("QueueEditor > Input")),
        // The editor of a comment on diff lines.
        KeyBinding::new("ctrl-enter", CommentSave, Some("CommentForm > Input")),
        KeyBinding::new("cmd-enter", CommentSave, Some("CommentForm > Input")),
        KeyBinding::new("escape", CommentClose, Some("CommentForm > Input")),
        KeyBinding::new("escape", CommentClose, Some("CommentForm")),
        // An async question card: Ctrl/Cmd+Enter sends its answers, never the
        // composer draft (the Workspace bindings above would).
        KeyBinding::new("ctrl-enter", SubmitAsyncAnswers, Some("AsyncQuestion")),
        KeyBinding::new("cmd-enter", SubmitAsyncAnswers, Some("AsyncQuestion")),
        KeyBinding::new(
            "ctrl-enter",
            SubmitAsyncAnswers,
            Some("AsyncQuestion > Input"),
        ),
        KeyBinding::new(
            "cmd-enter",
            SubmitAsyncAnswers,
            Some("AsyncQuestion > Input"),
        ),
        KeyBinding::new("alt-down", NextSession, Some("Workspace")),
        KeyBinding::new("alt-up", PreviousSession, Some("Workspace")),
        KeyBinding::new("ctrl-j", NextWaiting, Some("Workspace")),
        KeyBinding::new("cmd-j", NextWaiting, Some("Workspace")),
        KeyBinding::new("g n", NextWaiting, Some("VimNormal")),
        KeyBinding::new("y", AllowPending, Some("Deciding")),
        KeyBinding::new("x", DenyPending, Some("Deciding")),
        KeyBinding::new("ctrl-l", FocusComposer, Some("Workspace")),
        KeyBinding::new("cmd-l", FocusComposer, Some("Workspace")),
        KeyBinding::new("ctrl-r", Refresh, Some("Workspace")),
        KeyBinding::new("cmd-r", Refresh, Some("Workspace")),
        // "Continue on another machine", what asks before closing, and what lies
        // over the chat: Escape, Tab between its controls, and nothing of what
        // is behind.
        KeyBinding::new("escape", NormalMode, Some("MoveDialog || ClosingQuestion")),
        KeyBinding::new(
            "tab",
            DialogTab,
            Some("MoveDialog || ClosingQuestion || Cover"),
        ),
        KeyBinding::new(
            "shift-tab",
            DialogTabBack,
            Some("MoveDialog || ClosingQuestion || Cover"),
        ),
        // An open right-click menu of the sidebar.
        KeyBinding::new("down", DialogTab, Some("SidebarMenu")),
        KeyBinding::new("tab", DialogTab, Some("SidebarMenu")),
        KeyBinding::new("up", DialogTabBack, Some("SidebarMenu")),
        KeyBinding::new("shift-tab", DialogTabBack, Some("SidebarMenu")),
        // The file viewer is modal: Tab must not walk focus out to the
        // covered composer or sidebar.
        KeyBinding::new("tab", ViewerTab, Some("FileViewer")),
        KeyBinding::new("shift-tab", ViewerTab, Some("FileViewer")),
        // Markdown documents: rendered preview ⇄ source, and Ctrl+F from
        // the preview searches the source (the editor binds its own Ctrl+F).
        KeyBinding::new("ctrl-shift-v", ViewerToggleSource, Some("FileViewer")),
        KeyBinding::new("cmd-shift-v", ViewerToggleSource, Some("FileViewer")),
        KeyBinding::new("ctrl-f", ViewerFind, Some("FileViewer")),
        KeyBinding::new("cmd-f", ViewerFind, Some("FileViewer")),
        // Find in the chat. A terminal and a web page keep the key.
        KeyBinding::new("ctrl-f", FindInChat, Some("Workspace")),
        KeyBinding::new("cmd-f", FindInChat, Some("Workspace")),
        KeyBinding::new("ctrl-f", FindInChat, Some("Workspace > Input")),
        KeyBinding::new("cmd-f", FindInChat, Some("Workspace > Input")),
        KeyBinding::new("ctrl-f", gpui::NoAction, Some("Terminal")),
        KeyBinding::new("ctrl-f", gpui::NoAction, Some("BrowserPage")),
        KeyBinding::new("cmd-f", gpui::NoAction, Some("BrowserPage")),
        // Actions, so the key never reaches the field as text.
        KeyBinding::new("enter", FindOlder, Some("ChatFind > Input")),
        KeyBinding::new("shift-enter", FindNewer, Some("ChatFind > Input")),
        KeyBinding::new("ctrl-s", ViewerSave, Some("FileViewer")),
        KeyBinding::new("cmd-s", ViewerSave, Some("FileViewer")),
        // The editor on the selected session's folder, and its terminal.
        KeyBinding::new("ctrl-shift-e", OpenEditor, Some("Workspace")),
        KeyBinding::new("cmd-shift-e", OpenEditor, Some("Workspace")),
        // Text search in that folder's files, from the chat or the editor.
        KeyBinding::new("ctrl-shift-f", SearchProject, Some("Workspace")),
        KeyBinding::new("cmd-shift-f", SearchProject, Some("Workspace")),
        KeyBinding::new("ctrl-shift-f", SearchProject, Some("FileViewer")),
        KeyBinding::new("cmd-shift-f", SearchProject, Some("FileViewer")),
        KeyBinding::new("g f", OpenEditor, Some("VimNormal")),
        KeyBinding::new("ctrl-`", ToggleTerminal, Some("Workspace")),
        KeyBinding::new("cmd-`", ToggleTerminal, Some("Workspace")),
        KeyBinding::new("g t", ToggleTerminal, Some("VimNormal")),
        KeyBinding::new("ctrl-shift-b", ToggleBrowser, Some("Workspace")),
        KeyBinding::new("cmd-shift-b", ToggleBrowser, Some("Workspace")),
        KeyBinding::new("g b", ToggleBrowser, Some("VimNormal")),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("ctrl-shift-q", Quit, None),
    ]);
}

/// Which action receipts this window has acted on. Sends never hold the
/// controller, so receipts settle out of action order (a Stop sent after a
/// send can answer first) and several can settle between two reads of the
/// view: each read acts on every kept receipt not seen before, never on the
/// newest alone, and never by comparing action numbers.
#[derive(Default)]
struct ReceiptLog {
    /// Numbers of the view's kept receipts, all acted on. A receipt once
    /// dropped from the view never comes back, so only these need keeping.
    seen: std::collections::HashSet<u64>,
    /// Receipts the latest view brought, in settle order.
    fresh: Vec<wks_native::controller::ActionReceipt>,
    /// Receipts a read set aside before acting on them all (see `hold`).
    held: Vec<wks_native::controller::ActionReceipt>,
}

impl ReceiptLog {
    fn advance(&mut self, view: &View) {
        let mut fresh = std::mem::take(&mut self.held);
        fresh.extend(
            view.sessions
                .action_receipts()
                .filter(|receipt| !self.seen.contains(&receipt.number))
                .cloned(),
        );
        let excess = fresh
            .len()
            .saturating_sub(wks_native::sessions::state::MAX_ACTION_RECEIPTS);
        fresh.drain(..excess);
        self.fresh = fresh;
        self.seen = view
            .sessions
            .action_receipts()
            .map(|receipt| receipt.number)
            .collect();
    }

    /// This read stopped before acting on all of its receipts: the next
    /// one brings them again.
    fn hold(&mut self) {
        self.held = std::mem::take(&mut self.fresh);
    }
}

/// The work card of every row, and the view it was read from.
type Groups = std::cell::RefCell<(std::sync::Weak<View>, Vec<Option<std::ops::Range<usize>>>)>;

pub struct Workspace {
    /// The window's own workspace, or a chat beside it.
    role: side_chat::Role,
    /// The side chats in this window. Read while this workspace updates, so
    /// never update it from inside an update of one of them.
    side_chats: Vec<gpui::WeakEntity<Workspace>>,
    /// The chats side by side (see `conversation/split.rs`).
    split: split::SplitUi,
    split_rows: sessions::split_rows::SplitRows,
    /// The place beside the chats, for a file, a page or tasks.
    panel: conversation::side_panel::PanelRoom,
    /// Off the screen while another chat may show its session: this one only
    /// finishes what it started.
    resting: bool,
    /// Drawn where the user can see it: its session is being looked at.
    on_screen: bool,
    ui_bus: bus_commands::UiState,
    extras: features::Extras,
    tools: session_tools::ToolsUi,
    /// Turn checkpoints placed in the chat, and their open panel.
    turn_changes: turn_changes::TurnChangesUi,
    pr: pull_request::PrUi,
    pr_diff: pr_diff::PrDiffUi,
    reviews: workspace::pr_inbox::ReviewsUi,
    merges: workspace::pr_merge::MergeUi,
    tickets: workspace::tickets::TicketsUi,
    refs: sessions::references::RefsUi,
    mentions: sessions::file_mentions::MentionsUi,
    /// Session details' Tickets & links card.
    session_refs: sessions::session_refs::SessionRefsUi,
    omni: shell::palette::OmniUi,
    find: conversation::find::FindUi,
    explorer: explorer::Explorer,
    review: review::ReviewUi,
    terminal: terminal::TerminalUi,
    shells: sessions::shells::Shells,
    browser: browser::BrowserUi,
    boards: shell::boards::BoardsUi,
    /// Everything but the docked terminal, as a view of its own; see
    /// [`MainView`].
    main: Entity<MainView>,
    remote: remote::RemoteUi,
    /// Linked machines: the sidebar's machine filter and the peer editor.
    linked: topology::federation::LinkedUi,
    chat: transcript::ChatUi,
    decision: conversation::decisions::DecisionUi,
    links: link_menu::LinkUi,
    child_ui: children::ChildUi,
    tasks: background_tasks::TasksUi,
    queue: message_queue::QueueUi,
    async_questions: async_questions::AsyncQuestionUi,
    plan: plan::PlanUi,
    screen: Screen,
    settings: Settings,
    fonts: typography::FontControls,
    settings_path: Option<std::path::PathBuf>,
    project_scope: String,
    settings_error: String,
    project_filter: Option<String>,
    project_cursor: usize,
    project_path: Entity<InputState>,
    search: Entity<InputState>,
    settings_search: Entity<InputState>,
    settings_section: settings::SettingsSection,
    settings_agents_tab: settings::AgentsTab,
    usage_open: bool,
    usage_pane: usage::history::UsagePane,
    smooth_scroll: smooth_scroll::SmoothScroll,
    navigation_selected: Option<wks_native::kernel::SessionId>,
    sidebar_collapsed: bool,
    /// Where the sidebar's Workspace menu was opened from, while it is open.
    nav_menu: Option<gpui::Point<gpui::Pixels>>,
    /// A sidebar session's right-click menu, while it is open.
    session_menu: Option<sessions::session_menu::SessionMenu>,
    menu_keys: sessions::menu_keys::MenuKeys,
    row_focus: sessions::row_focus::RowFocus,
    /// Session details to open once this session is the selected one (a
    /// menu's Rename on a session not yet shown).
    details_pending: Option<wks_native::kernel::SessionId>,
    sidebar_drag: Option<(gpui::Pixels, f32)>,
    /// Tall-window layout: its shape tracking, rail flyout and bottom dock.
    layout: portrait::LayoutUi,
    has_connected: bool,
    sidebar_scroll: gpui::UniformListScrollHandle,
    /// The docked sidebar's sessions: variable height, so group headings sit
    /// between full-height rows. The rail keeps `sidebar_scroll`.
    sidebar_list: ListState,
    /// Which [`sidebar_list`](Self::sidebar_list) rows are headings, as last
    /// measured; a change re-measures the list.
    sidebar_shape: std::cell::RefCell<Vec<sessions::sidebar::RowHeight>>,
    /// The Triage view's window state: open sections, the Done page,
    /// queued pin moves, settled changes seen and the redraw clock.
    triage: sessions::triage::TriageUi,
    /// The Lookout row's window state: a started Lookout to open, its menu,
    /// and the open/close answers already handled.
    lookout: sessions::lookout::LookoutUi,
    /// The Triage view's one-time tidy offer: its Undo, and the answers
    /// already handled.
    shared_sidebar: sessions::shared_sidebar::SharedSidebar,
    first_tidy: sessions::first_tidy::FirstTidyUi,
    /// The finished turn this window last told the hub it saw
    /// (`sessionSeen.mark`): session and its mark's time, sent once.
    seen_sent: Option<(String, i64)>,
    /// A failed `sessionSeen.mark` already handled (its request number),
    /// and how often the mark it was for has been asked again
    /// ([`Self::retry_failed_seen`]).
    seen_failed: (u64, Option<(SeenMark, u32)>),
    projects_scroll: gpui::UniformListScrollHandle,
    /// Armed while the window is in the background: when it fires, the app
    /// counts as away (see [`AWAY_AFTER`]). Dropping it cancels it.
    away_timer: Option<gpui::Task<()>>,
    /// The app told the controller it is away; coming back says so once.
    away_sent: bool,
    focus_watch: Vec<gpui::Subscription>,
    /// The built-in palette in use, or the one a custom theme derives from
    /// (syntax colors and light/dark mode follow it).
    appearance: Appearance,
    /// Custom themes on this device; the active one overrides the palette.
    custom_themes: wks_native::shell::appearance::CustomThemes,
    /// Where custom themes are saved; set when they are loaded at startup
    /// (tests leave it empty, so they never write the user's config).
    custom_themes_path: Option<std::path::PathBuf>,
    /// The active custom theme's resolved palette, cached.
    palette_override: Option<Palette>,
    /// Hex fields for the custom theme editor, built when Settings opens it.
    theme_editor: Option<theme_editor::ThemeEditor>,
    theme_error: String,
    controller: Controller,
    view: Arc<View>,
    composer: Entity<InputState>,
    composer_dock_bounds: gpui::Bounds<gpui::Pixels>,
    /// The room the composer's status tab took in the dock when it was
    /// last measured, and the room it takes in the frame being built: see
    /// [`Self::dock_height`].
    dock_notch_room: gpui::Pixels,
    frame_notch_room: gpui::Pixels,
    /// The same for a new thread's unechoed first messages, which wait in
    /// the dock until the transcript has rows and then follow them.
    dock_pending_room: gpui::Pixels,
    frame_pending_room: gpui::Pixels,
    /// The dock's cards region, whose scroll range is how much of its
    /// content (the pending section included) its height cap clips.
    dock_cards_scroll: gpui::ScrollHandle,
    /// The dock's composer layer, measured: the cards above it get the rest
    /// of the dock's share of the window.
    composer_layer_height: gpui::Pixels,
    /// The `/` menu's height inside that measurement: the menu's own
    /// measure from the same frame, or zero when it was shut. Subtracting
    /// this (not the menu's latest height) keeps the cards' budget from
    /// jumping for a frame when the menu opens or closes.
    composer_layer_menu: gpui::Pixels,
    /// The title capsule's measured width inside its border, without what
    /// its actions add: its notice island wraps inside it.
    title_base_width: gpui::Pixels,
    /// The same when last drawn with all the room it wants, and how wide its
    /// column was then.
    title_rest_width: (gpui::Pixels, gpui::Pixels),
    /// The title's words as last laid out, and what the resting capsule
    /// holds besides them. Together with the column they say how many tools
    /// and figures there is room for.
    title_text_width: gpui::Pixels,
    title_fixed_width: gpui::Pixels,
    /// The title island's drawn width last frame (notices included), so its
    /// centring nudge never carries it under the caption buttons.
    title_island_width: gpui::Pixels,
    /// Hover, focus and tap state behind the capsule's secondary actions.
    title_reveal: island::TitleReveal,
    /// How the capsule's notice island grows, settles and lets go.
    island_motion: island::IslandMotion,
    /// The next redraw for spinners and pulses on screen.
    loop_ticker: motion::Ticker,
    /// Which rows share a work card, for the view it was worked out from.
    groups: Groups,
    /// Which rows Simplified chat folds, likewise.
    folds: std::cell::RefCell<conversation::work::FoldsHeld>,
    /// Where a day and the unseen messages start.
    lines: conversation::lines::ChatLines,
    /// The marks at the chat's left edge, one per message sent.
    turn_rail: conversation::turn_rail::TurnRail,
    /// Work-card summaries, step previews and turn file lists, derived from
    /// rows that rarely change between the frames that draw them.
    work_summaries: memo::RowMemo<wks_native::conversation::tool_preview::WorkSummary>,
    step_previews: memo::RowMemo<wks_native::conversation::tool_preview::ToolPreview>,
    turn_file_lists: memo::RowMemo<wks_native::conversation::changed::ChangedFiles>,
    turn_files: conversation::turn_files::TurnFilesUi,
    /// The text each Markdown view last drew, shared rather than copied
    /// on every frame.
    markdown_sources: std::cell::RefCell<HashMap<String, SharedString>>,
    /// Each session's provider-native children for the sidebar, by the
    /// subagents inventory they were read from (replaced only on change).
    sidebar_children: std::cell::RefCell<HashMap<String, SidebarChildren>>,
    /// How the capsule's context hairline fills and its glow warms.
    gauge_motion: gauge::GaugeMotion,
    /// Prompt caches going cold: the re-render at the next expiry and the
    /// cold-cache notes closed.
    cache: cache::CacheUi,
    /// The hub's cleanup prompt: replies handled and the Undo on offer.
    cleanup: cleanup::CleanupUi,
    /// The overload warning: closed, asked about and being stopped.
    overload: overload::OverloadUi,
    header_bounds: gpui::Bounds<gpui::Pixels>,
    /// The conversation pane's width last frame: the tool rail floats only
    /// where it clears the chat column.
    chat_width: gpui::Pixels,
    /// The part of the window this chat was given, when it shares the window
    /// with other chats (see `chat_room.rs`): in window coordinates, with
    /// the chat's own docked terminal and without the panels docked beside
    /// or below it. `None` has the window to itself.
    chat_room: Option<gpui::Bounds<gpui::Pixels>>,
    tool_expansion: HashMap<String, bool>,
    turn_clocks: HashMap<String, TurnClock>,
    duration_labels: HashMap<u64, String>,
    /// What `duration_labels` was built from: the rows and the selected
    /// session's completed turns.
    duration_labels_key: Option<DurationLabelsKey>,
    new_session: bool,
    launch_details_open: bool,
    provider: Provider,
    /// The configured ACP agent's id while `provider` is [`Provider::Acp`];
    /// empty otherwise.
    acp_agent: String,
    /// Search field and path entry of the project chooser; the chosen
    /// directory itself is `projects.cwd`.
    project_query: Entity<InputState>,
    projects: projects::ProjectUi,
    project_list_scroll: gpui::UniformListScrollHandle,
    launch_error_scroll: gpui::ScrollHandle,
    /// The directory of the launch in flight, recorded as recently used on
    /// the hub once the launch is acknowledged.
    launched_cwd: String,
    label: Entity<InputState>,
    model: Entity<InputState>,
    model_picker: Entity<SelectState<SearchableVec<PickerItem>>>,
    model_picker_subscription: gpui::Subscription,
    model_choice: String,
    /// Reasoning effort for the next launch; empty = the model's default.
    effort: String,
    effort_picker: Entity<SelectState<SearchableVec<PickerItem>>>,
    effort_picker_subscription: gpui::Subscription,
    /// The model menu (New Agent's pill and the title's model chip).
    model_menu: launch::model_menu::ModelMenuUi,
    /// Levels/default/selection the effort menu was last built for.
    effort_key: String,
    context_window: Option<u64>,
    permission: Permission,
    catalog_models: Vec<ModelChoice>,
    prompt: Entity<InputState>,
    spawn_pending: bool,
    last_spawn_receipt: u64,
    /// The last handoff whose draft was moved (`carry_draft`).
    last_handoff_receipt: u64,
    spawn_error: String,
    focus: FocusHandle,
    /// Where keyboard focus goes back to when the file viewer closes.
    viewer_return: Option<FocusHandle>,
    /// This workspace's window, for viewer actions from a popped-out window.
    main_window: Option<gpui::AnyWindowHandle>,
    /// For a chat in a window of its own (`main_window` is that one): the
    /// app's main window.
    home_window: Option<gpui::AnyWindowHandle>,
    own_window_title: String,
    list: ListState,
    /// What is typed and not sent, shared with the window's other chats.
    unsent: sessions::unsent::Store,
    /// Action receipts not yet acted on, read once per view.
    receipts: ReceiptLog,
    local_notice: String,
    /// A paused session resumed from its composer, awaiting its receipt.
    resuming: Option<String>,
    /// The conversation the user last picked, until its content arrives
    /// (`perf::OPEN`).
    open_wait: (
        Option<wks_native::kernel::SessionId>,
        wks_native::shell::perf::Wait,
    ),
    /// This window's own launch opened its conversation ahead of the
    /// receipt (the controller showed the session under a proposed id): a
    /// refusal goes back to the New Agent form.
    launch_opened: bool,
    /// A launch shown ahead of its receipt, until this window has seen its
    /// answer: the id what was typed for it (and a terminal asked for on
    /// it) is held under, which may since have been taken off screen.
    launch_held: Option<(wks_native::kernel::SessionId, u64)>,
    /// This window's launch or resume, until its receipt (`perf::SPAWN`).
    spawn_wait: wks_native::shell::perf::Wait,
    follow: bool,
    demo: bool,
    requested_session: Option<String>,
    selection_requested: bool,
    _updates: Task<()>,
    /// Completed-turn histories to write, each a clock's own copy: one
    /// background writer takes them in order, so the window never waits on
    /// the disk and two saves of a file never cross.
    timing_saves: timing::SaveQueue,
    timing_wake: async_channel::Sender<()>,
    _timing_writer: Task<()>,
    /// Hands terminal output to its views as it arrives, at most once a
    /// frame, without a view republish.
    _terminal_wake: Task<()>,
    #[cfg(feature = "ui-tests")]
    rendered_rows: std::rc::Rc<std::cell::RefCell<std::collections::BTreeSet<usize>>>,
    /// How many opens this window recorded into `perf::OPEN`.
    #[cfg(feature = "ui-tests")]
    opens_timed: u64,
}

impl Workspace {
    pub fn new(
        controller: Controller,
        demo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(controller, demo, side_chat::Role::Window, window, cx)
    }

    fn build(
        controller: Controller,
        demo: bool,
        role: side_chat::Role,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let owns_window = matches!(role, side_chat::Role::Window);
        let fonts = typography::FontControls::new(window, cx);
        let composer = cx.new(|cx| {
            InputState::new(window, cx)
                .auto_grow(1, 4)
                .placeholder(sessions::suggestions::COMPOSER_PLACEHOLDER)
        });
        let project_query = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search projects or paste a folder path")
        });
        let label = cx.new(|cx| InputState::new(window, cx).placeholder("Optional session name"));
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("Exact model ID or alias"));
        let model_picker = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(model_items(&[])),
                Some(gpui_component::IndexPath::new(0)),
                window,
                cx,
            )
            .searchable(true)
        });
        let prompt = cx.new(|cx| {
            InputState::new(window, cx)
                .auto_grow(LAUNCH_PROMPT_ROWS, LAUNCH_PROMPT_ROWS)
                .placeholder("Describe the task, or leave this empty to start idle")
        });
        let project_path = cx
            .new(|cx| InputState::new(window, cx).placeholder("Absolute folder path on this hub"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search sessions…"));
        let linked = topology::federation::LinkedUi::new(window, cx);
        let settings_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search settings…"));
        let mut focus_watch = vec![cx.subscribe(
            &settings_search,
            |_, _, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    cx.notify();
                }
            },
        )];
        // The `#` and `@` menus follow what is typed.
        focus_watch.push(cx.subscribe_in(
            &composer,
            window,
            |this, _, event: &gpui_component::input::InputEvent, window, cx| {
                match event {
                    gpui_component::input::InputEvent::Change => {
                        this.follow_ref_token(cx);
                        this.follow_mention(cx);
                        this.follow_sent_draft(cx);
                        this.keep_drafts_soon(cx);
                        this.dismiss_suggestion_on_typing(cx);
                        // Typing into a paused session's composer that
                        // stayed focused through the pause asks too.
                        this.prewarm_on_typing(window, cx);
                    }
                    // Focusing a paused session's composer pre-warms it.
                    gpui_component::input::InputEvent::Focus => {
                        this.composer_in_use(cx);
                        this.extras.prewarm_asked = this
                            .view
                            .sessions
                            .selected
                            .as_ref()
                            .map(|id| id.to_string());
                        this.sync_prewarm();
                    }
                    _ => {}
                }
            },
        ));
        focus_watch.push(cx.subscribe(
            &prompt,
            |this, _, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.keep_drafts_soon(cx);
                }
            },
        ));
        focus_watch.push(
            cx.observe_in(&composer, window, |this, composer, window, cx| {
                // Runs after a change's own event, so that one still reads
                // where it began.
                let selection = composer.update(cx, |input, cx| {
                    gpui::EntityInputHandler::selected_text_range(input, true, window, cx)
                });
                this.extras.composer_from = selection.map_or(0, |s| s.range.start.min(s.range.end));
            }),
        );
        focus_watch.push(cx.subscribe(
            &search,
            |this, _, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.project_cursor = 0;
                    this.projects_scroll
                        .scroll_to_item(0, gpui::ScrollStrategy::Top);
                    this.sidebar_scroll
                        .scroll_to_item(0, gpui::ScrollStrategy::Top);
                    this.sidebar_list.scroll_to(ListOffset::default());
                    cx.notify();
                }
            },
        ));
        let model_picker_subscription = cx.subscribe_in(&model_picker, window, Self::on_model_pick);
        let effort_picker = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(launch::effort_items(&[])),
                Some(gpui_component::IndexPath::new(0)),
                window,
                cx,
            )
        });
        let effort_picker_subscription =
            cx.subscribe_in(&effort_picker, window, Self::on_effort_pick);
        focus_watch.push(cx.subscribe_in(
            &project_query,
            window,
            |this, _, event: &gpui_component::input::InputEvent, window, cx| match event {
                gpui_component::input::InputEvent::Change => {
                    this.projects.cursor = 0;
                    this.project_list_scroll
                        .scroll_to_item(0, gpui::ScrollStrategy::Top);
                    cx.notify();
                }
                gpui_component::input::InputEvent::PressEnter { secondary: false }
                    if this.new_session =>
                {
                    this.confirm_project_cursor(window, cx)
                }
                _ => {}
            },
        ));
        let extras = features::Extras::new(window, cx);
        let tools = session_tools::ToolsUi::new(window, cx);
        let pr = pull_request::PrUi::new(window, cx);
        let reviews = workspace::pr_inbox::ReviewsUi::new(window, cx);
        let session_refs = sessions::session_refs::SessionRefsUi::new(window, cx);
        // Enter in Session details' name field saves, like its button.
        focus_watch.push(cx.subscribe_in(
            &extras.name,
            window,
            |this, _, event: &gpui_component::input::InputEvent, _, cx| {
                if matches!(
                    event,
                    gpui_component::input::InputEvent::PressEnter { secondary: false }
                ) && this.screen == Screen::Session
                {
                    this.save_session_name(cx);
                }
            },
        ));
        if owns_window {
            // Quit is application-wide (including editor/terminal popouts), but
            // shares the main window's unsaved-document guard. Defer to avoid
            // borrowing a window already in the key-dispatch stack.
            let quitting = cx.entity().downgrade();
            let main = window.window_handle();
            App::on_action(cx, move |_: &Quit, cx| {
                let quitting = quitting.clone();
                cx.defer(move |cx| {
                    if let Some(workspace) = quitting.upgrade() {
                        let _ = main.update(cx, |_, window, cx| {
                            if workspace.update(cx, |ws, cx| ws.confirm_window_close(window, cx)) {
                                cx.quit();
                            }
                        });
                    }
                });
            });
        }
        let mut incoming = controller.views.clone();
        let updates = cx.spawn_in(window, async move |this, cx| {
            while incoming.changed().await.is_ok() {
                let view = incoming.borrow_and_update().clone();
                if this
                    .update_in(cx, |this, window, cx| this.update_view(view, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let (timing_saves, unsent) = match &role {
            side_chat::Role::Window => Default::default(),
            side_chat::Role::SideChat { saves, unsent, .. } => (saves.clone(), unsent.clone()),
        };
        let (timing_wake, timing_woken) = async_channel::bounded::<()>(1);
        let timing_queue = timing_saves.clone();
        let timing_writer = cx.spawn(async move |this, cx| {
            while timing_woken.recv().await.is_ok() {
                let queue = timing_queue.clone();
                let saved = cx
                    .background_executor()
                    .spawn(async move { queue.flush() })
                    .await;
                if let Err(error) = saved
                    && this
                        .update(cx, |this, cx| {
                            this.local_notice = format!("Could not save completed timing: {error}");
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
            }
        });
        // Follows the feed of the latest view, so a view published with a
        // feed of its own cannot leave this waiting on one nobody fills.
        let mut feeds = controller.views.clone();
        let terminal_wake = cx.spawn(async move |this, cx| {
            loop {
                let feed = feeds.borrow_and_update().sessions.terminal_feed.clone();
                let ready = std::pin::pin!(feed.ready());
                let changed = std::pin::pin!(feeds.changed());
                if let futures_util::future::Either::Right((Err(_), _)) =
                    futures_util::future::select(ready, changed).await
                {
                    break;
                }
                if this
                    .update(cx, |this, cx| this.drain_terminals(cx))
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
            }
        });
        let list = ListState::new(0, ListAlignment::Bottom, px(250.));
        list.set_scroll_handler(cx.listener(|this, event: &ListScrollEvent, _, cx| {
            this.follow = !event.is_scrolled;
            cx.notify();
        }));
        let focus = cx.focus_handle();
        focus_watch.push(cx.on_focus(&focus, window, |_, _, cx| cx.notify()));
        focus_watch.push(cx.on_blur(&focus, window, |_, _, cx| cx.notify()));
        // Coming back to the window counts as looking at the open session.
        focus_watch.push(cx.observe_window_activation(window, |this, window, cx| {
            this.mark_viewed_seen(window, cx);
            this.sync_chat_lines(window, cx);
            this.watch_away(window, cx);
            cx.notify()
        }));
        if owns_window {
            focus_watch.push(cx.observe_window_appearance(window, |this, window, cx| {
                this.follow_system(window, cx)
            }));
        }
        // A key aimed at something the file viewer covers (focus pulled
        // behind it) is dropped before any binding or text input sees it.
        let (this, handle) = (cx.entity().downgrade(), window.window_handle());
        focus_watch.push(cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != handle {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if this.sheet_has_keyboard(window, cx)
                    && this.viewer_modal(window)
                    && !this.viewer_has_focus(window, cx)
                {
                    this.hold_viewer_focus(window, cx);
                    cx.stop_propagation();
                } else if this.in_split() && split::steps_between_chats(&event.keystroke) {
                    // Out of a terminal or a page too.
                } else if this.terminal_keystroke(&event.keystroke, window, cx) {
                    // A focused terminal takes keys ahead of every binding.
                    cx.stop_propagation();
                } else if this.browser_keystroke(&event.keystroke, window, cx) {
                    // So does a focused page.
                    cx.stop_propagation();
                }
            });
        }));
        // The background writer does not outlive the app: a turn that ended
        // in the last view before quitting is written here, on the way out.
        focus_watch.push(cx.on_app_quit(|this, cx| {
            this.flush_turn_saves();
            this.save_kept_drafts(cx);
            std::future::ready(())
        }));
        let chat = cx.entity_id();
        focus_watch.push(cx.on_release(move |this, cx| {
            this.flush_turn_saves();
            if !this.owns_window() {
                this.stash_answers(cx);
                this.put_draft_away(cx);
                // The comments, quotes and files of a resume still out went
                // with its message.
                if let Some((id, sent)) = this.extras.resume_out.clone() {
                    this.comments_sent(&id, &sent.comments);
                }
                let mut unsent = this.unsent_mut();
                unsent.sent_drafts.retain(|_, sent| sent.by != Some(chat));
                if let Some((id, sent)) = unsent.leaving.remove(&chat) {
                    if let Some(quotes) = unsent.quotes.get_mut(&id) {
                        quotes.retain(|quote| !sent.quotes.contains(quote));
                    }
                    if let Some(files) = unsent.attachments.get_mut(&id) {
                        files.retain(|(_, path)| !sent.files.contains(path));
                    }
                }
            }
            this.save_kept_drafts(cx);
            // A popped-out file viewer or terminal never outlives its workspace.
            this.close_popout_window(cx);
            this.close_terminal_popout(cx);
            this.close_browser_popout(cx);
            if this.owns_window()
                && let Some(path) = &this.settings_path
                && let Err(error) = this.settings.save(path)
            {
                eprintln!("Could not save native settings: {error}");
            }
        }));
        // A chat opened beside another never takes the keyboard by itself.
        if owns_window {
            window.focus(&focus);
        }
        let model_menu = launch::model_menu::ModelMenuUi::new(window, cx);
        let queue = message_queue::QueueUi::new(window, cx);
        let omni = shell::palette::OmniUi::new(window, cx);
        let find = conversation::find::FindUi::new(window, cx);
        // Any change to the workspace redraws its main view.
        let this = cx.entity().downgrade();
        let main = cx.new(|_| MainView(this));
        let redraw = main.downgrade();
        if owns_window {
            let this = cx.entity();
            focus_watch.push(cx.observe_in(&this, window, |this, _, window, cx| {
                this.settle_panel(window, cx)
            }));
        }
        focus_watch.push(cx.observe_self(move |_, cx| {
            let _ = redraw.update(cx, |_, cx| cx.notify());
        }));
        Self {
            role,
            side_chats: Vec::new(),
            split: Default::default(),
            split_rows: Default::default(),
            panel: Default::default(),
            resting: false,
            on_screen: true,
            main,
            extras,
            tools,
            turn_changes: Default::default(),
            pr,
            pr_diff: Default::default(),
            session_refs,
            reviews,
            merges: Default::default(),
            tickets: Default::default(),
            refs: Default::default(),
            mentions: Default::default(),
            omni,
            find,
            explorer: Default::default(),
            review: Default::default(),
            terminal: Default::default(),
            shells: Default::default(),
            browser: Default::default(),
            boards: Default::default(),
            remote: Default::default(),
            linked,
            chat: transcript::ChatUi::default(),
            decision: Default::default(),
            links: Default::default(),
            child_ui: children::ChildUi::default(),
            tasks: background_tasks::TasksUi::default(),
            queue,
            async_questions: Default::default(),
            plan: Default::default(),
            ui_bus: Default::default(),
            screen: Screen::Conversation,
            settings: Settings::default(),
            fonts,
            settings_path: None,
            project_scope: "test".into(),
            settings_error: String::new(),
            project_filter: None,
            project_cursor: 0,
            project_path,
            search,
            settings_search,
            settings_section: Default::default(),
            settings_agents_tab: Default::default(),
            usage_open: false,
            usage_pane: Default::default(),
            smooth_scroll: Default::default(),
            navigation_selected: None,
            sidebar_collapsed: false,
            nav_menu: None,
            session_menu: None,
            menu_keys: Default::default(),
            row_focus: Default::default(),
            details_pending: None,
            sidebar_drag: None,
            layout: Default::default(),
            has_connected: false,
            sidebar_scroll: gpui::UniformListScrollHandle::new(),
            sidebar_list: ListState::new(0, ListAlignment::Top, px(200.)),
            sidebar_shape: Default::default(),
            triage: Default::default(),
            lookout: Default::default(),
            shared_sidebar: Default::default(),
            first_tidy: Default::default(),
            seen_sent: None,
            seen_failed: (0, None),
            projects_scroll: gpui::UniformListScrollHandle::new(),
            away_timer: None,
            away_sent: false,
            focus_watch,
            appearance: Appearance::default(),
            custom_themes: Default::default(),
            custom_themes_path: None,
            palette_override: None,
            theme_editor: None,
            theme_error: String::new(),
            controller,
            view: Arc::new(View::default()),
            composer,
            composer_dock_bounds: Default::default(),
            dock_notch_room: Default::default(),
            frame_notch_room: Default::default(),
            dock_pending_room: Default::default(),
            frame_pending_room: Default::default(),
            dock_cards_scroll: gpui::ScrollHandle::new(),
            composer_layer_height: Default::default(),
            composer_layer_menu: Default::default(),
            title_base_width: Default::default(),
            title_rest_width: Default::default(),
            title_text_width: Default::default(),
            title_fixed_width: Default::default(),
            title_island_width: Default::default(),
            title_reveal: island::TitleReveal::new(cx),
            island_motion: Default::default(),
            loop_ticker: Default::default(),
            groups: Default::default(),
            folds: Default::default(),
            lines: Default::default(),
            turn_rail: Default::default(),
            work_summaries: Default::default(),
            step_previews: Default::default(),
            turn_file_lists: Default::default(),
            turn_files: Default::default(),
            sidebar_children: Default::default(),
            markdown_sources: Default::default(),
            gauge_motion: Default::default(),
            cache: Default::default(),
            cleanup: Default::default(),
            overload: Default::default(),
            header_bounds: Default::default(),
            chat_width: Default::default(),
            chat_room: None,
            tool_expansion: HashMap::new(),
            turn_clocks: HashMap::new(),
            duration_labels: HashMap::new(),
            duration_labels_key: None,
            new_session: false,
            launch_details_open: false,
            provider: Provider::Claude,
            acp_agent: String::new(),
            project_query,
            projects: Default::default(),
            project_list_scroll: gpui::UniformListScrollHandle::new(),
            launch_error_scroll: gpui::ScrollHandle::new(),
            launched_cwd: String::new(),
            label,
            model,
            model_picker,
            model_picker_subscription,
            model_choice: String::new(),
            effort: String::new(),
            effort_picker,
            effort_picker_subscription,
            model_menu,
            effort_key: String::new(),
            context_window: None,
            permission: Permission::Ask,
            catalog_models: Vec::new(),
            prompt,
            spawn_pending: false,
            last_spawn_receipt: 0,
            last_handoff_receipt: 0,
            spawn_error: String::new(),
            focus,
            viewer_return: None,
            main_window: Some(window.window_handle()),
            home_window: None,
            own_window_title: String::new(),
            list,
            unsent,
            receipts: ReceiptLog::default(),
            local_notice: String::new(),
            resuming: None,
            open_wait: Default::default(),
            launch_opened: false,
            launch_held: None,
            spawn_wait: Default::default(),
            follow: true,
            demo,
            requested_session: None,
            selection_requested: false,
            _updates: updates,
            timing_saves,
            timing_wake,
            _timing_writer: timing_writer,
            _terminal_wake: terminal_wake,
            #[cfg(feature = "ui-tests")]
            rendered_rows: Default::default(),
            #[cfg(feature = "ui-tests")]
            opens_timed: 0,
        }
    }

    pub fn set_appearance(
        &mut self,
        appearance: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance = appearance;
        self.palette_override = None;
        configure_theme(appearance, Some(window), cx);
        self.apply_typography(cx);
        self.sync_board_theme(cx);
        cx.notify();
    }

    /// The palette everything is drawn with: the active custom theme's, or
    /// the built-in appearance's.
    pub(super) fn palette(&self) -> Palette {
        self.palette_override
            .unwrap_or_else(|| self.appearance.palette())
    }

    /// Whether the system asks for a dark appearance right now.
    fn system_is_dark(window: &Window) -> bool {
        matches!(
            window.appearance(),
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
        )
    }

    /// With Match system on, wear the theme kept for the system's current
    /// light or dark setting. Runs at startup and whenever the system
    /// changes its setting.
    pub fn follow_system(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings.match_system {
            return;
        }
        let wanted = if Self::system_is_dark(window) {
            self.settings.system_dark
        } else {
            self.settings.system_light
        };
        if self.custom_themes.active.is_some() || self.appearance != wanted {
            self.choose_theme(wanted, window, cx);
        }
    }

    fn choose_theme(
        &mut self,
        appearance: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // While matching the system, a pick is the theme for the setting
        // the system has now; the other one is kept.
        if self.settings.match_system {
            let slot = if Self::system_is_dark(window) {
                &mut self.settings.system_dark
            } else {
                &mut self.settings.system_light
            };
            if *slot != appearance {
                *slot = appearance;
                self.save_settings(cx);
            }
        }
        self.set_appearance(appearance, window, cx);
        if self.custom_themes.active.take().is_some() {
            self.save_custom_themes();
        }
        self.theme_error = match preference_path() {
            Some(path) => appearance
                .save(&path)
                .err()
                .map(|e| format!("Theme applied, but could not save: {e}"))
                .unwrap_or_default(),
            None => "Theme applied, but no settings directory is available.".into(),
        };
    }

    /// What was typed in the conversation of a launch the hub refused goes
    /// back to the New Agent form, after the first message it still holds.
    fn return_launch_draft(&mut self, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (typed, files) = self.launch_files(typed);
        self.hold_files(NEW_SESSION, &files);
        let typed = typed.trim_end();
        if typed.trim().is_empty() {
            return;
        }
        let prompt = self.prompt.read(cx).value().to_string();
        let prompt = if prompt.trim().is_empty() {
            typed.to_owned()
        } else {
            format!("{}\n{typed}", prompt.trim_end())
        };
        self.prompt
            .update(cx, |input, cx| input.set_value(prompt, window, cx));
    }

    /// This window's launches that went on in the background and have now
    /// ended. A message the hub did not take is the session's draft again;
    /// one whose session never started is back on the New session form with
    /// what was typed to it since, beside anything typed there meanwhile.
    fn settle_late_launches(&mut self, view: &View, window: &mut Window, cx: &mut Context<Self>) {
        for late in &view.launch.late {
            if !self.extras.background.remove(&late.number) {
                continue;
            }
            if late.unsent_message.is_none() && late.error.is_none() {
                continue;
            }
            self.extras.resumed.remove(&late.number);
            let id = late.session.as_str();
            let open = self.view.is_selected(id);
            let typed = if open {
                self.composer.read(cx).value().to_string()
            } else {
                self.unsent().drafts.get(id).cloned().unwrap_or_default()
            };
            let words = late.unsent_message.clone().unwrap_or_default();
            let (mut words, files) = self.launch_files(&words);
            let back = if late.error.is_some() {
                NEW_SESSION
            } else {
                id
            };
            self.hold_files(back, &files);
            if !typed.trim().is_empty() {
                if !words.is_empty() {
                    words.push('\n');
                }
                words.push_str(&typed);
            }
            let Some(error) = &late.error else {
                if open {
                    self.unsent_mut()
                        .drafts
                        .insert(id.to_owned(), words.clone());
                }
                self.set_draft_of(id, words, window, cx);
                continue;
            };
            self.unsent_mut().drafts.remove(id);
            if open {
                // Its row is gone: nothing is saved under the id it had.
                Arc::make_mut(&mut self.view).sessions.selected = None;
            }
            // The form as it was sent, unless it is being filled in again.
            let idle = !self.new_session
                && !self.spawn_pending
                && self.prompt.read(cx).value().trim().is_empty();
            self.return_launch_draft(&words, window, cx);
            if idle {
                self.seed_project(&late.cwd, cx);
                let label = late.label.clone();
                self.label
                    .update(cx, |input, cx| input.set_value(label, window, cx));
                self.spawn_error = error.clone();
                if open && self.screen == Screen::Conversation {
                    self.new_session = true;
                }
            }
            self.extras.notice = format!(
                "The new session could not start: {error}. Its task is back in New session."
            );
        }
    }

    /// Record a launch's folder as recently used. One connection writes the
    /// registry for the whole window, so its writes stay in order.
    fn touch_project(&mut self, path: String, window: &Window, cx: &mut Context<Self>) {
        let asked = path.clone();
        if self.tell_window(window, cx, move |this, window, cx| {
            this.touch_project(asked, window, cx)
        }) {
            return;
        }
        let _ = self.controller.command(Command::Request(
            wks_native::requests::ContextRequest::Workspace(
                wks_native::requests::WorkspaceRequest::TouchProject {
                    path,
                    at: timing::now_ms(),
                },
            ),
        ));
    }

    pub fn open_session(&mut self, session: Option<String>) {
        self.requested_session = session;
    }

    fn update_view(&mut self, mut view: Arc<View>, window: &mut Window, cx: &mut Context<Self>) {
        self.end_refused(&mut view);
        self.has_connected |= view.shell.connected;
        // A launch shown ahead of its receipt was confirmed, under the id
        // it was shown with or one the hub named instead. Nothing was read
        // for it while the hub might not know it; it is real now, so
        // everything a switch to a session reads is read as for a switch.
        // What was typed in its composer meanwhile is that session's draft,
        // and a terminal asked for meanwhile is that session's terminal:
        // both are held under the id shown and follow the launch wherever
        // it goes, whatever is selected by then. To an id proposed again,
        // or the id the hub chose; while it is out again with no id, they
        // wait under the one shown last; a refused launch hands what was
        // typed back to the form, after its first message.
        let mut launch_landed = false;
        let fresh_receipt = view
            .launch
            .spawn_receipt
            .as_ref()
            .filter(|receipt| receipt.number > self.last_spawn_receipt);
        if let Some((from, number)) = self.launch_held.clone() {
            // The same launch (its id proposed again) keeps its number; one
            // coalesced into the same view as this launch's receipt has
            // the next.
            let shown = view
                .launch
                .shown
                .as_ref()
                .filter(|_| view.launch.shown_number == number);
            let settled_unseen = view.launch.shown.is_some() || !view.launch.creating;
            let to = match fresh_receipt.filter(|receipt| receipt.number == number) {
                Some(receipt) if receipt.error.is_none() => receipt.session.clone().map(Some),
                Some(_) => Some(None),
                None => match shown {
                    Some(again) if *again != from => Some(Some(again.clone())),
                    Some(_) => None,
                    // Settled in a view this window did not see the receipt
                    // of (another launch is out now, or none is): under the
                    // id shown, if that is still listed.
                    None if view.sessions.selected.as_ref() == Some(&from)
                        || settled_unseen && view.sessions.roster.iter().any(|s| s.id == from) =>
                    {
                        Some(Some(from.clone()))
                    }
                    // Settled with no id to follow (its receipt was
                    // overwritten, and the hub named it otherwise): what was
                    // typed goes back to the form.
                    None if settled_unseen => Some(None),
                    // Out again with no id proposed: wait for its receipt.
                    None => None,
                },
            };
            if let Some(to) = to {
                let open = self.view.sessions.selected.as_ref() == Some(&from);
                let held = self.unsent_mut().drafts.remove(from.as_str());
                let typed = if open {
                    self.composer.read(cx).value().to_string()
                } else {
                    held.unwrap_or_default()
                };
                let again = to.as_ref().is_some_and(|id| shown == Some(id));
                match &to {
                    Some(id) => {
                        if typed.trim().is_empty() {
                            self.unsent_mut().drafts.remove(id.as_str());
                        } else {
                            self.unsent_mut().drafts.insert(id.to_string(), typed);
                        }
                        launch_landed = !again;
                    }
                    None => self.return_launch_draft(&typed, window, cx),
                }
                if self.terminal.deferred.as_ref() == Some(&from) {
                    self.terminal.deferred = to.clone();
                }
                // The composer shows the draft wherever it went; nothing
                // is saved under the id that was shown.
                if open {
                    Arc::make_mut(&mut self.view).sessions.selected = None;
                }
                self.launch_held = to.filter(|_| again).map(|id| (id, number));
            }
        }
        if self.launch_held.is_none() {
            self.launch_held = view
                .launch
                .shown
                .clone()
                .map(|id| (id, view.launch.shown_number));
        }
        let mut started = None;
        // This window's own launch opens its conversation as soon as the
        // controller shows the session, not at the receipt. Once: a user
        // who goes back to the form meanwhile stays there.
        if self.spawn_pending
            && self.new_session
            && !self.launch_opened
            && view.launch.shown.is_some()
            && view.sessions.selected == view.launch.shown
        {
            self.new_session = false;
            self.screen = Screen::Conversation;
            self.launch_opened = true;
            started = view.sessions.selected.clone();
        }
        self.receipts.advance(&view);
        self.note_rename_receipts(cx);
        let children_changed = self.sync_children(&view, cx);
        self.receive_chat_requests(&view, cx);
        self.sync_features(&view, window, cx);
        self.note_pending(&view);
        self.sync_message_action(&view, cx);
        self.sync_message_fork(&view, window, cx);
        self.sync_continued_outside(&view, window, cx);
        self.sync_turn_changes(&view, cx);
        self.sync_tasks(&view, cx);
        self.sync_explorer(&view, cx);
        self.arm_cache_clock(&view, cx);
        if self.owns_window() {
            self.sync_cleanup(&view, cx);
            self.sync_overload(&view);
        }
        if let Some(receipt) = &view.launch.spawn_receipt
            && receipt.number > self.last_spawn_receipt
        {
            self.last_spawn_receipt = receipt.number;
            let mut resume_restored = false;
            // A composer resume reports here, on the conversation it resumes,
            // not in the New Agent form; the draft is only cleared once it took.
            if let Some(resumed) = self.resuming.take() {
                let out = self.extras.resume_out.take();
                let sent = &out.map(|out| out.1).unwrap_or_default();
                // The hub took the resume but not its message: the draft
                // comes back the way a refusal returns it, ahead of anything
                // typed since, rather than replacing that.
                resume_restored =
                    receipt.error.is_none() && receipt.unsent_message.is_some() && !sent.is_empty();
                match &receipt.error {
                    // The provider has no conversation to resume: the
                    // session reads Ended, and the draft comes back.
                    Some(error) if kept::says_no_conversation(error) => {
                        self.no_conversation_found(&resumed, sent, window, cx);
                    }
                    Some(error) => {
                        self.extras.notice = format!("{}{error}", kept::RESUME_FAILED);
                        self.restore_sent_draft(&resumed, sent, window, cx);
                    }
                    None => {
                        if self.extras.notice.starts_with(kept::RESUME_FAILED) {
                            self.extras.notice.clear();
                        }
                        if resume_restored {
                            self.restore_sent_draft(&resumed, sent, window, cx);
                        } else {
                            // Held until the session shows the resume took: a
                            // provider that finds nothing to resume says so
                            // only once its CLI has started (`settle_resumes`).
                            self.let_sent_draft_go(&resumed, sent, window, cx);
                            let sent = sent.clone().cleared();
                            self.extras.resumed.insert(receipt.number, sent);
                        }
                    }
                }
            } else if self.spawn_pending
                && let Some((session, sent)) = self.extras.resume_out.take()
            {
                // A resume from the form (Session details › Resume session…):
                // settled the same way, its message the form's prompt. A
                // refused one leaves the prompt on the form.
                match &receipt.error {
                    Some(error) if kept::says_no_conversation(error) => {
                        self.mark_no_conversation(&session);
                    }
                    Some(_) => {}
                    // Also one with no first message: its CLI may find no
                    // conversation just the same.
                    None if receipt.unsent_message.is_none() => {
                        self.extras.resumed.insert(receipt.number, sent);
                    }
                    None => {}
                }
            }
            // Receipts reach every window on the connection. Only the window
            // whose own launch is pending records recency, and any receipt
            // retires its launched folder so a failed launch's path can never
            // ride along on another window's success.
            let launched = std::mem::take(&mut self.launched_cwd);
            let own_launch = std::mem::replace(&mut self.spawn_pending, false);
            if own_launch
                && let Some(id) = &receipt.session
                && (view.launch.setting_up.contains_key(id)
                    || view.launch.late.iter().any(|l| l.number == receipt.number))
            {
                self.extras.background.insert(receipt.number);
            }
            // Only the window that asked was waiting.
            self.spawn_wait.finish(&wks_native::shell::perf::SPAWN);
            self.spawn_error = receipt.error.clone().unwrap_or_default();
            // A refused launch that had opened its conversation is back on
            // the form it was sent from, which still holds what was typed.
            let was_opened = std::mem::take(&mut self.launch_opened);
            if was_opened && own_launch && receipt.error.is_some() {
                self.new_session = true;
            }
            if own_launch && !was_opened {
                started = receipt.session.clone();
            }
            // A refused launch is back on its form, where the first message
            // was hidden while it showed as a bubble: typing goes on there.
            if own_launch && receipt.error.is_some() && self.new_session {
                self.prompt.update(cx, |input, cx| input.focus(window, cx));
            }
            // A new failure is read from its first line, not where the last
            // one was left scrolled.
            self.launch_error_scroll.set_offset(gpui::Point::default());
            // This window's own new session: its first message is held like a
            // resume's, until it is known that the agent read it.
            if own_launch
                && receipt.session.is_some()
                && receipt.unsent_message.is_none()
                && !self.extras.resumed.contains_key(&receipt.number)
            {
                let message = self.launch_message(cx);
                if !message.trim().is_empty() {
                    let prompt = self.prompt.read(cx).value().to_string();
                    let sent = self.outgoing(NEW_SESSION, prompt, message).cleared();
                    self.extras.resumed.insert(receipt.number, sent);
                }
            }
            if let Some(id) = &receipt.session {
                // Like opening a project on the desktop: the hub's registry
                // records it as recently used. Best effort; never blocks.
                if own_launch {
                    self.ticket_started(&launched, window, cx);
                    self.drop_review_start(window, cx);
                }
                if own_launch && !self.demo && wks_native::launch::absolute_directory(&launched) {
                    self.touch_project(launched, window, cx);
                }
                self.new_session = false;
                self.screen = Screen::Conversation;
                if let Some(message) = receipt.unsent_message.as_ref().filter(|_| !resume_restored)
                {
                    let (message, files) = self.launch_files(message);
                    self.hold_files(id.as_str(), &files);
                    // Ahead of anything typed since in the conversation the
                    // launch opened early, as a refused resume returns it.
                    let message = match self
                        .unsent()
                        .drafts
                        .get(id.as_str())
                        .filter(|_| launch_landed)
                    {
                        Some(typed) => format!("{message}\n{typed}"),
                        None => message,
                    };
                    self.unsent_mut()
                        .drafts
                        .insert(id.to_string(), message.clone());
                    if self.view.is_selected(id.as_str()) {
                        self.composer
                            .update(cx, |input, cx| input.set_value(message.clone(), window, cx));
                    }
                }
                // Another launch leaves what waits on the form.
                if own_launch {
                    self.prompt
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.unsent_mut().attachments.remove(NEW_SESSION);
                    self.keep_drafts_soon(cx);
                }
                if self.has_keyboard(window, cx) {
                    self.composer
                        .update(cx, |input, cx| input.focus(window, cx));
                }
            }
        }
        self.settle_late_launches(&view, window, cx);
        self.carry_draft(&view, window, cx);
        if let Some(id) = &self.requested_session {
            if view.is_selected(id) {
                self.selection_requested = false;
            } else {
                let available = view.sessions.roster.iter().any(|session| &session.id == id);
                if !available {
                    self.selection_requested = false;
                }
                if !self.selection_requested && available {
                    self.selection_requested = self
                        .controller
                        .command(Command::Select(id.as_str().into()))
                        .is_ok();
                }
                // A requested target must never silently turn into a different
                // session, especially when an external harness drives input.
                self.local_notice = if view.shell.connected {
                    if available {
                        format!("Opening requested session {id}…")
                    } else {
                        format!("Requested session {id} is unavailable; controls are disabled.")
                    }
                } else {
                    view.shell.notice.clone()
                };
                self.view = Arc::new({
                    let mut next = (*self.view).clone();
                    next.shell.connected = false;
                    next.shell.ui_requests = view.shell.ui_requests.clone();
                    next.shell.ui_request_warning = view.shell.ui_request_warning.clone();
                    next
                });
                self.apply_ui_requests(window, cx);
                self.hold_viewer_focus(window, cx);
                self.receipts.hold();
                cx.notify();
                return;
            }
        }
        self.local_notice.clear();
        if self.view.sessions.selected != view.sessions.selected
            || self.view.sessions.child != view.sessions.child
        {
            self.tool_expansion.clear();
            self.links = Default::default();
            self.leave_unsent(cx);
            if self.beside_others() {
                // Those that go with the next message may be another chat's.
                self.sync_review_comments();
            }
            let draft = view
                .sessions
                .selected
                .as_ref()
                .and_then(|id| self.unsent().drafts.get(id.as_str()).cloned())
                .unwrap_or_default();
            // Unchanged (a launch that landed with what was typed in its
            // composer), it is left as it is: the caret stays put.
            if self.composer.read(cx).value().as_ref() != draft.as_str() {
                // The caret was in the other session's text.
                self.extras.composer_from = 0;
                self.composer
                    .update(cx, |input, cx| input.set_value(draft, window, cx));
            }
            self.list.reset(view.conversation.transcript.rows.len());
            self.chat.restored = false;
            self.chat.wanted.clear();
            self.forget_asked_turn();
            self.follow = true;
        } else {
            // Following can still leave a row offset behind (the tail was
            // reached by layout, or the window was inactive when rows came),
            // and splicing over that row drops it to the range's start. Keep
            // it unless the list really sits at the end.
            let anchor = if self.follow {
                let top = self.list.logical_scroll_top();
                (top.item_ix < self.view.conversation.transcript.rows.len()).then_some(top)
            } else {
                Some(self.scroll_anchor())
            };
            let old = &self.view.conversation.transcript.rows;
            let new = &view.conversation.transcript.rows;
            let first = old
                .iter()
                .zip(new)
                .position(|(a, b)| !Arc::ptr_eq(a, b) && !a.same_content(b))
                .unwrap_or(old.len().min(new.len()));
            // Invalidate only changed measurements. Retain the scroll anchor
            // while reading history; bottom alignment follows when at the tail.
            // Revisions restart after a reconnect/reselection. Row identities
            // and count remain authoritative even if two revisions collide.
            let changed = first < old.len() || first < new.len();
            if changed || children_changed {
                let restored = anchor.map(|anchor| scroll::remap_anchor(anchor, old, new));
                let first = if children_changed { 0 } else { first };
                self.list.splice(first..old.len(), new.len() - first);
                if let Some(anchor) = restored {
                    self.list.scroll_to(anchor);
                }
            }
            if changed
                && self.follow
                && window.is_window_active()
                && self.screen == Screen::Conversation
            {
                self.list.scroll_to(ListOffset {
                    item_ix: new.len(),
                    offset_in_item: px(0.),
                });
            }
            // Sends the hub has not echoed are drawn under the last row, so
            // the rows above have not changed and nothing else moves the
            // list: a new one would grow the last row below the composer
            // until its echo landed. A send is the reader's own act, so it
            // lands on the latest message even from history; a change of
            // status re-measures the last row and keeps the tail if followed.
            let unechoed = |v: &View| {
                v.sessions
                    .pending_messages
                    .iter()
                    .filter(|p| Some(&p.session) == v.sessions.selected.as_ref())
                    .map(|p| (p.number, conversation::transcript::pending_status(p)))
                    .collect::<Vec<_>>()
            };
            let (before, after) = (unechoed(&self.view), unechoed(&view));
            // The card the agent waits on is drawn there too.
            let asked = conversation::decisions::pending_key(&self.view)
                != conversation::decisions::pending_key(&view);
            if (before != after || asked) && !new.is_empty() && view.sessions.child.is_none() {
                let sent = after
                    .iter()
                    .any(|(n, _)| !before.iter().any(|(m, _)| m == n));
                if !changed {
                    self.list.splice(new.len() - 1..new.len(), 1);
                }
                if sent {
                    self.lines.sent = true;
                    self.follow = true;
                    self.chat.restored = true;
                }
                // The user's own send lands on it wherever they were; a
                // status change keeps the tail only as the follow above
                // does: in the active window, on the conversation.
                if sent
                    || (self.follow
                        && window.is_window_active()
                        && self.screen == Screen::Conversation)
                {
                    self.list.scroll_to(ListOffset {
                        item_ix: new.len(),
                        offset_in_item: px(0.),
                    });
                }
            }
        }
        let fresh = self.receipts.fresh.clone();
        // The answers' own receipt first: another control's, settling in the
        // same read, says nothing about them.
        if let Some((signature, answers)) = self.extras.answer_submission.clone() {
            let ours = fresh.iter().find(|receipt| {
                matches!(&receipt.action, Action::Answers(sent, _) if *sent == answers)
                    && view.is_selected(receipt.session.as_str())
            });
            if let Some(receipt) = ours {
                let same_question = signature == self.extras.question_signature;
                self.extras.answers_sent = receipt.error.is_none() && same_question;
                if self.extras.answers_sent {
                    self.forget_secret_answers(window, cx);
                }
                // An MCP link opens only now that its Open answer was
                // accepted, once per card, and exactly as validated.
                if let Some((card, url)) = self.tools.open_after.take()
                    && self.extras.answers_sent
                    && card == self.extras.question_signature
                    && self.tools.opened.as_ref() != Some(&card)
                    && wks_native::sessions::elicitation::web_url(&url)
                {
                    self.tools.opened = Some(card);
                    cx.open_url(&url);
                }
                self.extras.answer_error = same_question.then(|| receipt.error.clone()).flatten();
                self.extras.answer_submission = None;
            } else if !view.shell.busy
                && fresh
                    .iter()
                    .any(|receipt| receipt.action.sent_text().is_none())
            {
                // Another control won admission before our queued command;
                // the controller is idle, so permit an explicit retry. (A
                // send never holds the controller: its answer says nothing
                // about ours.)
                self.extras.answer_submission = None;
            }
        }
        for receipt in &fresh {
            self.note_model_receipt(receipt);
            self.note_decision_receipt(receipt);
            self.note_unopened_refusal(&view, receipt);
            if receipt.error.is_none()
                && matches!(receipt.action, Action::Stop)
                && let Some(clock) = self.turn_clocks.get_mut(receipt.session.as_str())
            {
                clock.interrupt();
            }
            if receipt.error.is_none()
                // A send settles its own draft (`sync_attachments`).
                && let Action::Answer(sent, _) = &receipt.action
            {
                // Not a resting chat's: its text is the store's.
                if view.is_selected(receipt.session.as_str()) && !self.resting {
                    if self.composer.read(cx).value().as_ref() == sent
                        || self.attachment_text(
                            receipt.session.as_str(),
                            self.composer.read(cx).value().as_ref(),
                        ) == *sent
                    {
                        self.composer
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                } else if self
                    .unsent()
                    .drafts
                    .get(receipt.session.as_str())
                    .map(String::as_str)
                    == Some(sent)
                {
                    self.unsent_mut().drafts.remove(receipt.session.as_str());
                    let words = (sent.clone(), String::new());
                    self.unsent_changed(receipt.session.as_str(), Some(words), window, cx);
                }
            }
        }
        if self.navigation_selected.as_ref() == view.sessions.selected.as_ref()
            || self
                .navigation_selected
                .as_ref()
                .is_some_and(|id| !view.sessions.roster.iter().any(|s| &s.id == id))
        {
            self.navigation_selected = None;
        }
        let reconnected = !self.view.shell.connected && view.shell.connected;
        // Derived from the rows: rebuilt only when they changed. Revisions
        // restart on reselection and reconnects, so the count and last row
        // key take part too.
        let rows_changed = rows_signature(&self.view) != rows_signature(&view);
        if !view.conversation.loading && rows_changed && !self.tool_expansion.is_empty() {
            let identities = view
                .conversation
                .transcript
                .rows
                .iter()
                .filter(|r| r.tool.is_some())
                .map(|r| tools::identity(r))
                .collect::<std::collections::HashSet<_>>();
            self.tool_expansion
                .retain(|key, _| identities.contains(key));
        }
        let now = timing::now_ms();
        if !view.shell.connected {
            for clock in self.turn_clocks.values_mut() {
                clock.update(&Session::default(), None, false, now);
            }
        }
        if let Some(id) = &view.sessions.selected
            && !self.turn_clocks.contains_key(id.as_str())
        {
            if self.turn_clocks.len() >= 128
                && let Some(old) = self.turn_clocks.keys().next().cloned()
            {
                self.turn_clocks.remove(&old);
            }
            // The clock starts empty and its saved history joins it when
            // read: opening a conversation never waits on the disk.
            self.turn_clocks
                .insert(id.to_string(), TurnClock::default());
            self.load_turn_history(id.as_str(), cx);
        }
        for session in view.sessions.roster.iter() {
            let keeps = self.turn_clocks.contains_key(session.id.as_str())
                && self.keeps_turns_of(session.id.as_str(), &view, cx);
            if let Some(clock) = self.turn_clocks.get_mut(session.id.as_str()) {
                let previous_end = clock.completed.back().map(|turn| turn.ended_ms);
                // A viewed child's rows are not the parent's turns.
                let transcript = (!view.conversation.loading
                    && view.sessions.child.is_none()
                    && view.is_selected(session.id.as_str()))
                .then_some(&view.conversation.transcript);
                clock.update(session, transcript, view.shell.connected, now);
                if keeps
                    && previous_end != clock.completed.back().map(|turn| turn.ended_ms)
                    && let Some(path) = &self.settings_path
                {
                    // Written by the background writer; a failure comes
                    // back as a notice.
                    self.timing_saves.push(
                        timing::history_path(path, &self.project_scope, session.id.as_str()),
                        clock.clone(),
                    );
                    // Full means the writer is already due to wake.
                    let _ = self.timing_wake.try_send(());
                }
            }
        }
        self.sync_duration_labels(&view);
        self.sync_projects(&view);
        let default_before = self.default_provider();
        self.view = view;
        self.follow_queued(window, cx);
        if let Some(id) = started {
            self.list_started(&id, window, cx);
        }
        // Which CLIs are installed was read after New session opened: the
        // default nobody picked moves with it, a pick on the form stays.
        let default_provider = self.default_provider();
        if default_provider != default_before
            && self.provider == default_before
            && self.model_choice.is_empty()
            && !self.spawn_pending
        {
            self.choose_provider(default_provider, window, cx);
        }
        // A mark sent on a connection that went down may never have reached
        // the hub: whatever is looked at now is marked again.
        if reconnected {
            self.seen_sent = None;
            self.seen_failed.1 = None;
            if self.owns_window() {
                self.sync_board_theme(cx);
            }
        }
        self.retry_failed_seen();
        // First: a turn of the session looked at is seen before anything
        // below reads what needs you.
        self.mark_viewed_seen(window, cx);
        self.note_conversation_read();
        self.settle_resumes(window, cx);
        if self.owns_window() {
            self.sync_shared_sidebar(reconnected, cx);
            self.drop_shared_names(cx);
            self.sync_triage(cx);
            self.sync_lookout(cx);
            self.sync_first_tidy(cx);
        }
        self.open_pending_details(window, cx);
        self.sync_earlier(cx);
        if self.owns_window() {
            self.sync_linked(window, cx);
            self.sync_moving(cx);
        }
        // Again, for a session the steps above opened.
        self.mark_viewed_seen(window, cx);
        self.resume_summary_handoff(window, cx);
        if self.owns_window() {
            self.lift_child_clears(cx);
        }
        self.ensure_project_icons(cx);
        self.resume_explorer(cx);
        self.sync_terminals(window, cx);
        // A send that was taken, a session that is gone.
        self.keep_drafts_soon(cx);
        self.sync_browser(window, cx);
        self.sync_review(window, cx);
        self.sync_worktree_start(cx);
        self.sync_worktrees(cx);
        self.sync_merged(window, cx);
        self.finish_pr_action(window, cx);
        if self.owns_window() {
            self.hand_off_update(window, cx);
            self.show_asked_board(window, cx);
        }
        self.sync_split(window, cx);
        self.sync_last_chat(cx);
        self.land_on_latest();
        self.sync_chat_lines(window, cx);
        self.sync_find(cx);
        if self.open_wait.1.pending() {
            let settled = !self.view.conversation.loading
                && self.open_wait.0.as_ref() == self.view.sessions.selected.as_ref();
            // Only content ends the wait. A connection that dropped, or a
            // read that failed, settles the view with nothing to show: that
            // is not an open, and is not timed as one.
            if !self.view.shell.connected
                || (settled
                    && self
                        .view
                        .shell
                        .notice
                        .starts_with("Conversation unavailable:"))
            {
                self.open_wait.1.cancel();
            } else if settled {
                self.open_wait.1.finish(&wks_native::shell::perf::OPEN);
                #[cfg(feature = "ui-tests")]
                {
                    self.opens_timed += 1;
                }
            }
        }
        if self.new_session || matches!(self.screen, Screen::Model | Screen::Handoff) {
            self.sync_models(window, cx);
            if reconnected {
                self.load_models(true, cx);
            }
        }
        if self.screen == Screen::Settings && !self.new_session {
            self.sync_title_picker(window, cx);
            if reconnected {
                self.load_titles(cx);
                self.load_terminal_shell(cx);
                self.load_provider_clis(cx);
                self.read_board_design(cx);
            }
        }
        // Project names and icons appear beside every session, so the shared
        // registry is read on every (re)connection, not only on Projects.
        if reconnected {
            // What the open Usage window asked for went with the connection.
            if self.usage_open && self.usage_pane.history {
                self.refresh_usage_window(cx);
            }
            self.load_projects(cx);
            if self.new_session {
                self.refresh_project_inspection(cx);
            }
        }
        self.watch_servers(window, cx);
        self.watch_review(window, cx);
        // So are changes made elsewhere: another client, or another window.
        let changes = self.view.shell.config_changes;
        if self.projects.config_changes != changes && !self.view.loading("projects") {
            self.projects.config_changes = changes;
            self.load_projects(cx);
        }
        self.apply_ui_requests(window, cx);
        self.hold_viewer_focus(window, cx);
        self.sync_prewarm();
        cx.notify();
    }

    /// The "Took 1m 12s" labels under the selected conversation's replies,
    /// rebuilt only when its rows or its completed turns changed.
    fn sync_duration_labels(&mut self, view: &View) {
        let turns = view
            .sessions
            .selected
            .as_ref()
            .and_then(|id| self.turn_clocks.get(id.as_str()))
            .map(|clock| {
                (
                    clock.completed.len(),
                    clock.completed.back().map(|t| t.ended_ms),
                )
            });
        let labels_key = (rows_signature(view), turns);
        if self.duration_labels_key.as_ref() != Some(&labels_key) {
            self.duration_labels_key = Some(labels_key);
            self.duration_labels = view
                .sessions
                .selected
                .as_ref()
                .filter(|_| view.sessions.child.is_none())
                .and_then(|id| self.turn_clocks.get(id.as_str()))
                .map(|clock| clock.message_labels(&view.conversation.transcript))
                .unwrap_or_default();
        }
    }

    /// Read `session`'s saved turn history off the UI thread and fold it
    /// into its clock when it arrives (unless the clock was dropped since).
    /// Write the finished turns still queued for the background writer,
    /// now: the window (or the app) is going away.
    fn flush_turn_saves(&self) {
        if let Err(error) = self.timing_saves.flush() {
            eprintln!("Could not save completed timing: {error}");
        }
    }

    fn load_turn_history(&mut self, session: &str, cx: &mut Context<Self>) {
        let Some(settings) = &self.settings_path else {
            return;
        };
        let path = timing::history_path(settings, &self.project_scope, session);
        let session = session.to_owned();
        let read = cx
            .background_executor()
            .spawn(async move { TurnClock::load(&path) });
        cx.spawn(async move |this, cx| {
            let saved = match read.await {
                Ok(saved) => saved.completed,
                Err(error) => {
                    eprintln!("Could not load native timing history: {error}");
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                if this
                    .turn_clocks
                    .get_mut(&session)
                    .is_some_and(|clock| clock.adopt_history(saved))
                {
                    let view = this.view.clone();
                    this.sync_duration_labels(&view);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The hub refused the finished-turn mark this window sent: it is no
    /// longer taken as sent, so the turn reads Finished again until
    /// [`Self::mark_viewed_seen`] asks once more, at most
    /// [`MAX_SEEN_RETRIES`] times for one mark (a hub that keeps refusing
    /// is not asked on every update).
    fn retry_failed_seen(&mut self) {
        let slot = &self.view.sessions.mark_seen;
        if slot.failure().is_none() || slot.number == self.seen_failed.0 {
            return;
        }
        self.seen_failed.0 = slot.number;
        let Some(wks_native::requests::SessionsRequest::MarkSeen { session }) = &slot.request
        else {
            return;
        };
        let Some(sent) = self.seen_sent.clone().filter(|(id, _)| id == session) else {
            return;
        };
        let tries = match &self.seen_failed.1 {
            Some((mark, tries)) if *mark == sent => tries + 1,
            _ => 1,
        };
        self.seen_failed.1 = Some((sent, tries));
        if tries <= MAX_SEEN_RETRIES {
            self.seen_sent = None;
        }
    }

    /// The open conversation on a focused window is being looked at: clear
    /// its finished-turn mark on the hub, once per finished turn.
    fn mark_viewed_seen(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.on_screen {
            return;
        }
        if !window.is_window_active() || self.new_session || self.screen != Screen::Conversation {
            return;
        }
        let Some(id) = self.view.sessions.selected.clone() else {
            return;
        };
        let Some(at) = self.view.sessions.unseen_since(id.as_str()) else {
            return;
        };
        // What finished there may not be on screen.
        if self.away_notice().is_some() {
            return;
        }
        if self.seen_sent.as_ref() == Some(&(id.to_string(), at)) {
            return;
        }
        self.seen_sent = Some((id.to_string(), at));
        self.command(
            Command::Request(wks_native::requests::ContextRequest::Sessions(
                wks_native::requests::SessionsRequest::MarkSeen {
                    session: id.to_string(),
                },
            )),
            cx,
        );
    }

    /// Back in the window: attached. In the background for [`AWAY_AFTER`]:
    /// away, which closes the connection to a hub that sleeps when idle
    /// (every reply on an open socket keeps that host awake).
    fn watch_away(&mut self, window: &Window, cx: &mut Context<Self>) {
        // The window tells its side chats' connections with its own.
        if !self.owns_window() {
            return;
        }
        if window.is_window_active() {
            self.away_timer = None;
            // Only a return from away reconnects: every other activation
            // (an alert, a click back from another app) sends nothing.
            if std::mem::take(&mut self.away_sent) {
                self.command(Command::Away(false), cx);
            }
            return;
        }
        if self.away_timer.is_some() {
            return;
        }
        // Away means no window of the app is active: working in a popped-out
        // terminal or file preview deactivates this window but still needs
        // the bus.
        self.away_timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AWAY_AFTER).await;
                let away = this.update(cx, |this, cx| {
                    if cx.active_window().is_some() {
                        return false;
                    }
                    this.away_timer = None;
                    this.away_sent = true;
                    this.command(Command::Away(true), cx);
                    true
                });
                if away.unwrap_or(true) {
                    return;
                }
            }
        }));
    }

    /// Have this connection open `id`, wherever its chat is drawn.
    /// `false` when it was not told.
    fn select_session(
        &mut self,
        id: wks_native::kernel::SessionId,
        cx: &mut Context<Self>,
    ) -> bool {
        let told = self.controller.command(Command::Select(id.clone()));
        cx.notify();
        match told {
            Ok(()) => self.navigation_selected = Some(id),
            Err(error) => {
                self.local_notice = error.to_string();
                return false;
            }
        }
        true
    }

    fn command(&mut self, command: Command, cx: &mut Context<Self>) {
        self.told(command, cx);
    }

    /// `false` when the connection did not take it.
    fn told(&mut self, command: Command, cx: &mut Context<Self>) -> bool {
        let command = if matches!(command, Command::Refresh) && self.view.shell.power_paused {
            Command::ResumePowerPause(self.view.shell.power_pause_generation)
        } else {
            command
        };
        if let Command::Select(id) = &command
            && self
                .requested_session
                .as_ref()
                .is_some_and(|target| target != id)
        {
            self.local_notice =
                "This window is pinned by --session. Open another window to browse sessions."
                    .into();
            cx.notify();
            return false;
        }
        if matches!(command, Command::Select(_) | Command::OpenRecent(_)) {
            // A chat beside the window's stays with its session.
            if let side_chat::Role::SideChat { owner, .. } = &self.role {
                let owner = owner.clone();
                cx.defer(move |cx| {
                    let _ = owner.update(cx, |owner, cx| owner.command(command, cx));
                });
                return true;
            }
            let to = match &command {
                Command::Select(id) => id.to_string(),
                Command::OpenRecent(session) => session.id.to_string(),
                _ => String::new(),
            };
            // One in a window of its own is there.
            if self.raise_chat_window(&to, cx) {
                return true;
            }
            self.split.last_raised = None;
            self.leave_split_for_one(cx);
        }
        let selection = match &command {
            Command::Select(id) => Some(id.clone()),
            _ => None,
        };
        let opened = match &command {
            Command::Select(id) => Some(id.clone()),
            Command::OpenRecent(session) => Some(session.id.clone()),
            _ => None,
        };
        let picked = selection.is_some();
        let told = self.controller.command(command);
        let went = told.is_ok();
        match told {
            Ok(()) => {
                if let Some(id) = selection {
                    self.navigation_selected = Some(id.clone());
                }
                // Picking the conversation already open waits on nothing,
                // and neither does a pick the controller will not act on
                // (it ignores a session it has no row for).
                let listed = |id: &wks_native::kernel::SessionId| {
                    !picked || self.view.sessions.roster.iter().any(|s| &s.id == id)
                };
                if let Some(id) =
                    opened.filter(|id| !self.view.is_selected(id.as_str()) && listed(id))
                {
                    self.open_wait.1.begin();
                    self.open_wait.0 = Some(id);
                }
                self.local_notice.clear();
            }
            Err(error) => self.local_notice = error.to_string(),
        }
        cx.notify();
        went
    }

    fn send(&mut self, _: &SendMessage, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(Submit::Send, window, cx);
    }

    /// Ctrl/Cmd+Enter (with Enter sending) or Ctrl/Cmd+Shift+Enter: while the
    /// agent works, it reads the message now; otherwise an ordinary send.
    fn send_now(&mut self, _: &SendNow, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(Submit::Now, window, cx);
    }

    /// Tab in the empty composer takes the suggested prompt. With a draft
    /// while the agent works it puts the draft on the hub's queue; otherwise
    /// Tab keeps its usual job in the composer.
    fn queue_message(&mut self, _: &QueueMessage, window: &mut Window, cx: &mut Context<Self>) {
        // An open IME composition keeps its Tab, as it keeps its Enter.
        let composing = self
            .composer
            .update(cx, |input, cx| {
                gpui::EntityInputHandler::marked_text_range(input, window, cx)
            })
            .is_some_and(|range| !range.is_empty());
        if !composing && self.accept_suggestion(window, cx) {
            return;
        }
        if composing || !self.composer_busy() || self.composer.read(cx).value().trim().is_empty() {
            cx.propagate();
            return;
        }
        self.submit(Submit::Queue, window, cx);
    }

    /// The composer cannot take a message now: an action holds the app
    /// (`shell.busy`), or the selected session's own send still waits for
    /// the hub's answer (its draft is still in the composer). Another
    /// session's send never holds it.
    pub(super) fn composer_held(&self) -> bool {
        self.view.shell.busy
            || self.view.sessions.selected.as_ref().is_some_and(|id| {
                self.view.sessions.sending_to(id) || self.sent_elsewhere(id.as_str())
            })
    }

    /// The selected agent is mid-turn, waiting on a decision, or about to
    /// start a turn for a message still in flight: a message now steers it.
    pub(super) fn composer_busy(&self) -> bool {
        self.view.shell.connected
            && self.selected_session().is_some_and(|s| {
                s.busy()
                    || self
                        .view
                        .sessions
                        .pending_messages
                        .iter()
                        // One not confirmed waits on nothing running.
                        .any(|p| p.session == s.id && !p.unconfirmed)
            })
    }

    fn submit(&mut self, kind: Submit, window: &mut Window, cx: &mut Context<Self>) {
        // Never submit a draft the open viewer covers.
        if self.viewer_modal(window) {
            return;
        }
        if self.new_session {
            // Send now is Ctrl/Cmd+Enter where Enter sends: both start it.
            if kind != Submit::Queue {
                self.create(window, cx);
            }
            return;
        }
        if self.screen == Screen::Projects {
            if self
                .project_path
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            {
                self.add_project(window, cx);
            }
            return;
        }
        // A launch shown ahead of its receipt has no agent yet: the draft
        // stays in the composer until there is one to send it to.
        if self.view.launching_selected() {
            return;
        }
        if self.screen != Screen::Conversation
            || self
                .navigation_selected
                .as_ref()
                .is_some_and(|id| Some(id) != self.view.sessions.selected.as_ref())
        {
            return;
        }
        let draft = self.composer.read(cx).value().to_string();
        let Some(id) = self.view.sessions.selected.clone() else {
            return;
        };
        let text = self.attachment_text(id.as_str(), &draft);
        if text.trim().is_empty()
            || self.composer_held()
            || !self.view.shell.connected
            || self.uploading()
        {
            return;
        }
        if let Some(problem) = self
            .away_notice()
            .map(|away| format!("{away}. Your message is still here."))
            .or_else(|| self.comments_too_long(id.as_str(), &text))
        {
            self.extras.notice = problem;
            cx.notify();
            return;
        }
        // Its resume is still on the way to the hub (the row already reads
        // Starting): the next message waits for the agent to be up.
        if self.resuming.as_deref() == Some(id.as_str()) {
            return;
        }
        // A session the app's closing paused picks back up from here: the
        // message resumes it rather than being refused as sent to an ended one.
        if let Some(session) = self
            .selected_session()
            .filter(|s| self.resumable(s))
            .cloned()
        {
            // One launch at a time: while another (a resume, or a new
            // session starting) is on its way, this one is not sent, and
            // the user is told why; the draft stays where it is.
            if kind != Submit::Queue && (self.resuming.is_some() || self.view.launch.creating) {
                self.extras.notice = if self.view.launch.resuming.as_ref() == Some(&id) {
                    RESUME_BUSY
                } else {
                    LAUNCH_BUSY
                }
                .into();
                cx.notify();
            } else if kind != Submit::Queue {
                // A resume carries text alone: images go as path markers.
                let text = self.attachment_text_with(id.as_str(), &draft, &[]);
                let sent = self.outgoing(id.as_str(), draft.clone(), text).cleared();
                self.resume_with(&session, sent, cx);
                if self.resuming.as_deref() == Some(id.as_str()) {
                    // The message shows as the user's bubble from here on;
                    // a refusal puts the draft back.
                    self.unsent_mut().drafts.remove(id.as_str());
                    self.composer
                        .update(cx, |input, cx| input.set_value("", window, cx));
                } else {
                    self.unsent_mut().drafts.insert(id.to_string(), draft);
                }
                self.user_sent_to(id.as_str(), cx);
            }
            return;
        }
        // Stopped with nothing to resume: say why, and keep the draft.
        // Any other stopped session's message goes to the hub, which routes
        // it, resumes a session stopped for idleness, or refuses it as ended
        // (then a plain resumable session resumes from here:
        // `resume_after_refusal`). A refused send keeps its draft.
        let nothing = self
            .selected_session()
            .filter(|s| self.nothing_to_resume(s))
            .map(|s| self.why_nothing_to_resume(s));
        if let Some(why) = nothing {
            self.extras.notice = why.into();
            cx.notify();
            return;
        }
        // The hub resumes a paused manager or Lookout conversation itself,
        // or the one that took its place.
        if kind == Submit::Queue && self.selected_session().is_some_and(|s| self.hub_resumes(s)) {
            return;
        }
        if kind != Submit::Queue && self.plan_waits() {
            self.keep_planning_with_draft(id.as_str(), draft, cx);
            return;
        }
        let images = self.attachment_images(id.as_str());
        if kind == Submit::Queue && !images.is_empty() {
            // The hub queue replays text only; an image has to go now.
            self.extras.notice = "Images can't be queued. Send them now (steer or send now), or remove them to queue the text.".into();
            cx.notify();
            return;
        }
        let now = kind == Submit::Now && self.composer_busy();
        let action = match kind {
            Submit::Queue => Action::Queue(wks_native::sessions::message_queue::Op::Add(text)),
            _ if !images.is_empty() => Action::SendImages { text, images, now },
            _ if now => Action::SendNow(text),
            Submit::Send | Submit::Now => Action::Send(text),
        };
        let message = action.draft_text().unwrap_or_default().to_owned();
        let sent = self.outgoing(id.as_str(), draft, message);
        self.note_sent(id.as_str(), sent, cx);
        if !self.acted(action, cx) {
            self.take_sent(id.as_str());
        }
        // Writing to a lineage set aside or marked done brings it back.
        self.user_sent_to(id.as_str(), cx);
    }

    /// Enter in the composer when Enter sends. An IME composition keeps the
    /// key (it commits the composition), and so does any state where the
    /// draft cannot be sent: nothing is inserted, nothing is lost.
    fn composer_enter(&mut self, _: &ComposerEnter, window: &mut Window, cx: &mut Context<Self>) {
        // New Agent's first message is the composer until there is a chat.
        let input = if self.new_session {
            &self.prompt
        } else {
            &self.composer
        };
        let composing = input
            .update(cx, |input, cx| {
                gpui::EntityInputHandler::marked_text_range(input, window, cx)
            })
            .is_some_and(|range| !range.is_empty());
        if composing || !self.settings.enter_sends {
            cx.propagate();
            return;
        }
        self.send(&SendMessage, window, cx);
    }

    fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        self.acted(action, cx);
    }

    /// `false` when it did not go, and no answer will come.
    fn acted(&mut self, action: Action, cx: &mut Context<Self>) -> bool {
        // A linked machine's Lookout is only read here, and nothing reaches a
        // machine that is away: say why (a shortcut can still ask).
        if !matches!(action, Action::McpStatus)
            && let Some(notice) = self
                .selected_session()
                .and_then(Session::read_only_notice)
                .or_else(|| self.away_notice())
        {
            self.extras.notice = notice;
            cx.notify();
            return false;
        }
        match self.view.sessions.selected.clone() {
            Some(session) => self.told(Command::Act { session, action }, cx),
            None => false,
        }
    }

    fn show_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_window(window, cx, |this, window, cx| {
            this.show_new_session(window, cx)
        }) {
            return;
        }
        let resumed = self.extras.resume.take().is_some();
        self.extras.return_launch = false;
        if self.demo {
            return;
        }
        // --session protects automatic startup/refresh selection. An explicit
        // New session action is the user's decision to leave that pinned view.
        if self.requested_session.take().is_some() {
            self.selection_requested = false;
            self.navigation_selected = None;
            self.local_notice.clear();
            self.command(Command::Refresh, cx);
        }
        let fresh = !self.new_session;
        if fresh {
            self.launch_details_open = false;
            self.extras.profiles.launch = None;
            if self.view.shell.connected && !self.view.loading("hub-settings") {
                self.command(
                    Command::Request(wks_native::requests::ContextRequest::Shell(
                        wks_native::requests::ShellRequest::HubSettings { set: None },
                    )),
                    cx,
                );
            }
            // The default launch profile rides fresh Claude launches.
            if self.view.shell.connected
                && !self.demo
                && !self.view.loading("claude-profiles")
                && self
                    .view
                    .may_call(wks_native::kernel::methods::PROFILES_LIST)
            {
                self.command(
                    Command::Request(wks_native::requests::ContextRequest::Shell(
                        wks_native::requests::ShellRequest::ClaudeProfiles { change: None },
                    )),
                    cx,
                );
            }
            self.choose_provider(self.default_provider(), window, cx);
            self.permission = self.settings.default_access(&self.provider);
            self.model_choice.clear();
            self.context_window = None;
            self.effort.clear();
            self.model
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.reset_model_picker(window, cx);
            self.reconcile_effort(window, cx);
            self.spawn_error.clear();
            self.drop_ticket_start(window, cx);
            self.drop_review_start(window, cx);
            self.projects.notice.clear();
            self.projects.fallback = None;
            self.project_query
                .update(cx, |input, cx| input.set_value("", window, cx));
            // A resumed conversation's name and task are not this agent's.
            // A plain draft the user typed earlier is kept.
            if resumed {
                self.label
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.prompt
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.unsent_mut().attachments.remove(NEW_SESSION);
                self.move_uploads(NEW_SESSION, None);
            }
            // Start where the user is looking: the filtered project, else the
            // open conversation's project, else the last choice. A worktree
            // is some other agent's checkout: its repository stands for it,
            // and with that unknown the user chooses.
            let path = self
                .filter_folder()
                .or_else(|| self.selected_project())
                .or_else(|| self.repository_of(&self.projects.cwd))
                .unwrap_or_default();
            if !self.seed_project(&path, cx) {
                self.refresh_project_inspection(cx);
            }
        } else if let Some(path) = self.filter_folder() {
            self.seed_project(&path, cx);
        }
        self.new_session = true;
        self.screen = Screen::Conversation;
        self.reset_worktree_start(cx);
        self.load_projects(cx);
        self.watch_launch_targets(cx);
        if self.projects.picker_open {
            self.project_query
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.prompt.update(cx, |input, cx| input.focus(window, cx));
        }
        self.sync_models(window, cx);
        self.load_models(false, cx);
        cx.notify();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.demo
            || self.requested_session.is_some()
            || self.spawn_pending
            || self.view.launch.creating
            || self.extras.queue_sent
            || self.uploading()
            || !self.view.shell.connected
        {
            return;
        }
        // A peer, Best fit or "Queue if busy" goes through the work queue;
        // This machine without it keeps the direct spawn below unchanged.
        if let Some(refusal) = self.review_refusal() {
            self.spawn_error = refusal.into();
            cx.notify();
            return;
        }
        if let Some(host) = self.queued_launch() {
            self.submit_queued(host, window, cx);
            return;
        }
        self.adopt_typed_project(window, cx);
        self.spawn_error.clear();
        if self.projects.cwd.is_empty() {
            self.spawn_error = "Choose a project folder first.".into();
            self.open_project_picker(window, cx);
            return;
        }
        let request = NewSession {
            provider: self.provider.clone(),
            cwd: self.projects.cwd.clone(),
            label: self.label.read(cx).value().to_string(),
            model: if self.model_choice == "__custom" {
                self.model.read(cx).value().to_string()
            } else {
                self.model_choice.clone()
            },
            context_window: self.context_window,
            permission: self.launch_access(),
            effort: self.effort.clone(),
            message: self.launch_message(cx),
            resume_session_id: self.extras.resume.clone(),
            acp_agent: self.acp_agent.clone(),
            worktree: self.worktree_requested(),
            worktree_base: self.worktree_base(),
            profile_id: self.launch_profile_id(),
            account_from: None,
            continues_from: None,
            references: self.launch_references(),
            review: self.launch_review(),
        };
        if self.model_choice == "__custom" && request.model.trim().is_empty() {
            self.spawn_error = "Enter a custom model or choose Provider default.".into();
            self.model.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return;
        }
        let cwd = request.cwd.clone();
        // A resume from here is settled like the composer's, its prompt the
        // draft it took (`settle_resumes`).
        let resume = request.resume_session_id.clone().map(|id| {
            let prompt = self.prompt.read(cx).value().to_string();
            let sent = self.outgoing(NEW_SESSION, prompt, request.message.clone());
            (id, sent.cleared())
        });
        match request
            .params()
            .and_then(|_| self.controller.command(Command::Create(request)))
        {
            Ok(()) => {
                if resume.is_some() {
                    self.extras.resume_out = resume;
                }
                self.spawn_pending = true;
                self.launched_cwd = cwd;
                self.spawn_wait.begin();
            }
            Err(error) => self.spawn_error = error.to_string(),
        }
        cx.notify();
    }

    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.screen == Screen::Settings && !self.new_session {
            self.step_settings_section(step, cx);
            return;
        }
        if self.screen == Screen::Recent && !self.new_session {
            self.move_recent_cursor(step, cx);
            return;
        }
        if self.new_session || !matches!(self.screen, Screen::Conversation | Screen::Projects) {
            return;
        }
        if self.screen == Screen::Projects {
            let len = self.project_rows(cx).len();
            if len > 0 {
                self.project_cursor =
                    (self.project_cursor as isize + step).rem_euclid(len as isize) as usize;
                self.projects_scroll
                    .scroll_to_item(self.project_cursor, gpui::ScrollStrategy::Center);
                cx.notify();
            }
            return;
        }
        let rows = self.visible_sessions(cx);
        // In the Triage view the Lookout row is the first stop, above the
        // first listed session.
        let lookout = usize::from(self.lookout_key_stop(cx));
        let stops = rows.len() + lookout;
        if stops == 0 {
            return;
        }
        let selected = self.session_in_use();
        let current = if lookout == 1 && self.lookout_active() {
            Some(0)
        } else {
            rows.iter()
                .position(|&ix| Some(self.view.sessions.roster[ix].id.as_str()) == selected)
                .map(|ix| ix + lookout)
        };
        let stop = current
            .map(|ix| (ix as isize + step).rem_euclid(stops as isize) as usize)
            .unwrap_or(if step < 0 {
                stops - 1
            } else {
                lookout.min(stops - 1)
            });
        if stop < lookout {
            self.click_lookout(cx);
            return;
        }
        // One in a window of its own is passed over.
        let count = rows.len() as isize;
        let from = (stop - lookout) as isize;
        let index = (0..count)
            .map(|n| (from + n * step.signum()).rem_euclid(count) as usize)
            .find(|&index| {
                let session = &self.view.sessions.roster[rows[index]];
                self.chat_in_window(session.id.as_str()).is_none()
            });
        let Some(index) = index else {
            return;
        };
        self.reveal_sidebar_session(index, cx);
        self.command(
            Command::Select(self.view.sessions.roster[rows[index]].id.clone()),
            cx,
        );
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        enabled: bool,
    ) -> Stateful<Div> {
        let id = id.into();
        let primary = matches!(
            id.as_ref(),
            "send" | "create-session" | "new-session" | "welcome-new"
        );
        self.button_style(id, label, enabled, primary)
    }

    fn primary_button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        enabled: bool,
    ) -> Stateful<Div> {
        self.button_style(id, label, enabled, true)
    }

    fn button_style(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        enabled: bool,
        primary: bool,
    ) -> Stateful<Div> {
        let p = self.palette();
        // Every text button shares one minimum height (a long hub-provided
        // label may still wrap) so mixed rows of actions line up.
        chrome::interactive_control(div().id(id.into()), p, enabled)
            .min_h(px(control::HEIGHT))
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .justify_center()
            .font_weight(FontWeight::MEDIUM)
            .rounded(px(p.control_radius))
            .text_color(rgb(if enabled { p.text } else { p.disabled }))
            .text_size(px(scale::META))
            // A secondary button is tonal at rest — a faint wash of the text
            // color, so it reads as a control on any surface and in every
            // theme — and the 2px edge stays free for the focus ring.
            .bg(if primary {
                rgb(if enabled { p.primary } else { p.selected }).into()
            } else {
                chrome::tonal(p, if enabled { alpha::REST } else { alpha::FAINT })
            })
            .when(primary, |d| {
                d.text_color(rgb(if enabled { p.on_primary } else { p.disabled }))
            })
            .when(enabled, |d| {
                d.hover_text_style(move |s| {
                    if primary {
                        s.bg(rgb(p.primary_hover)).text_color(rgb(p.on_primary))
                    } else {
                        s.bg(chrome::tonal(p, alpha::HOVER)).text_color(rgb(p.text))
                    }
                })
                .active_text_style(move |s| {
                    if primary {
                        s.bg(rgb(p.primary_pressed)).text_color(rgb(p.on_primary))
                    } else {
                        s.bg(chrome::tonal(p, alpha::PRESSED))
                            .text_color(rgb(p.text))
                    }
                })
            })
            .child(label.into())
    }
}

/// New Agent's first message: the rows it rests at, and the most it grows to.
const LAUNCH_PROMPT_ROWS: usize = 3;
const LAUNCH_PROMPT_MAX_ROWS: usize = 12;

impl Workspace {
    /// Input's auto-grow minimum belongs to its text element. Adjust that row
    /// budget itself, so caret scrolling and painting use the real viewport
    /// instead of overflowing an externally capped outer box.
    fn fit_composer_rows(&self, window: &Window, cx: &mut Context<Self>) {
        // A panel docked below takes its height from the conversation; a
        // tall window's conversation has room for a longer draft.
        let below = px(self.dock_below_height(window));
        let height = match self.chat_room {
            // Measured without the panel already.
            Some(room) => room.size.height,
            None => window.viewport_size().height - below,
        };
        let share = if unzoom(height) < 300. { 0.10 } else { 0.14 };
        let most = if self.portrait(window) { 8. } else { 4. };
        let rows = (f32::from(height) * share / (f32::from(window.rem_size()) * 1.25))
            .floor()
            .clamp(1., most) as usize;
        self.composer
            .update(cx, |input, cx| input.set_auto_grow_rows(1, rows, cx));
        // New Agent's first message starts taller and has the page to grow
        // into: up to a third of the window, the rest scrolls inside it.
        let height = window.viewport_size().height - below;
        let most =
            (f32::from(height) * 0.33 / (f32::from(window.rem_size()) * 1.25)).floor() as usize;
        self.prompt.update(cx, |input, cx| {
            input.set_auto_grow_rows(
                LAUNCH_PROMPT_ROWS,
                most.clamp(LAUNCH_PROMPT_ROWS, LAUNCH_PROMPT_MAX_ROWS),
                cx,
            )
        });
    }
}

/// The window's content apart from the docked terminal: sidebar, the open
/// screen and docked panels.
///
/// GPUI redraws a view's ancestors with it, and the workspace is the root, so
/// a terminal drawn inside this content would rebuild, lay out and repaint
/// all of it for every character a shell prints. As a view of its own the
/// content can be reused while only the terminal changes: the workspace
/// draws the terminal beside it, over the place the panel keeps for it
/// (see `Workspace::render_terminal_overlay`).
pub(crate) struct MainView(gpui::WeakEntity<Workspace>);

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0
            .update(cx, |workspace, cx| workspace.render_main(window, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

impl Workspace {
    fn render_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let _timer = wks_native::shell::perf::RENDER.time();
        if !self.owns_window() {
            self.loop_ticker
                .arm(window, cx, |this| &mut this.loop_ticker);
            self.fit_composer_rows(window, cx);
            self.sync_suggestion(window, cx);
            self.settle_model_menu();
            return self.render_side_chat(window, cx);
        }
        motion::reduce_loops(self.settings.reduce_motion);
        self.loop_ticker
            .arm(window, cx, |this| &mut this.loop_ticker);
        self.track_orientation(window);
        self.settle_peek(window, cx);
        self.fit_composer_rows(window, cx);
        self.sync_suggestion(window, cx);
        self.settle_model_menu();
        let portrait = self.portrait(window);
        let (narrow, compact) = self.window_fit(window);
        // Inset so the panel floats with the same rounding as cards and the composer.
        let sidebar = div()
            .h_full()
            .flex_shrink_0()
            .py_2()
            .pl_2()
            .child(self.render_sidebar(narrow, compact, window, cx));
        let content = if self.new_session {
            self.render_new_session(window, cx).into_any_element()
        } else {
            match self.screen {
                Screen::Changes => self.render_review(window, cx).into_any_element(),
                Screen::Recent
                | Screen::Jobs
                | Screen::Hosts
                | Screen::Servers
                | Screen::History
                | Screen::Session
                | Screen::Setup
                | Screen::Model
                | Screen::Handoff
                | Screen::PullRequest
                | Screen::PullRequests
                | Screen::Tickets => self.render_feature(window, cx).into_any_element(),
                Screen::Projects => self.render_projects(window, cx).into_any_element(),
                Screen::Settings => self.render_settings(window, cx).into_any_element(),
                Screen::DesignSystem => self.render_design_system(window, cx).into_any_element(),
                Screen::Conversation => {
                    if let Some(split) = self.render_split(window, cx) {
                        split
                    } else if let Some(note) = self.render_chat_elsewhere(cx) {
                        note.into_any_element()
                    } else {
                        let (narrow, compact) = self.chat_fit(window);
                        self.render_conversation(narrow, compact, window, cx)
                            .into_any_element()
                    }
                }
            }
        };
        let content = match self.split_showing() {
            // Over its own chat alone, there.
            true => content,
            false => self.render_browser_in_place(window, cx).unwrap_or(content),
        };
        let docked = match self.side_with_panel() {
            Some(chat) => self.render_side_panel(&chat, window, cx),
            None => self.render_docked(window, cx),
        };
        let flyout = self.render_rail_flyout(window, cx);
        let main = div()
            .relative()
            .size_full()
            .flex()
            .child(sidebar)
            .children(flyout);
        let diagnosis = self.render_diagnosis(window, cx);
        let moving = self.render_moving(cx);
        let omni = self.render_omni_palette(window, cx);
        if portrait {
            // Panels dock below the conversation, which keeps the width.
            main.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(div().flex_1().min_h_0().flex().child(content))
                    .children(docked),
            )
        } else {
            main.child(content).children(docked)
        }
        .children(diagnosis)
        .children(moving)
        .children(omni)
        .into_any_element()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.owns_window() {
            self.settle_split(window, cx);
        }
        self.settle_own_window(window);
        self.hold_closing_focus(window, cx);
        self.hold_move_focus(window, cx);
        // A menu gives the keyboard back before what lies over the chat looks.
        self.hold_menu_focus(window, cx);
        self.hold_cover_focus(window, cx);
        self.follow_row_focus(window, cx);
        self.follow_browser(window, cx);
        self.sync_chat_lines(window, cx);
        self.sync_marks(cx);
        let terminal = self.render_terminal_overlay(window, cx);
        let browser = match self.side_with_panel() {
            Some(chat) => chat
                .read(cx)
                .render_browser_overlay(self.terminal.origin, cx),
            // The window draws what is docked there.
            None if !self.owns_window() && !self.in_own_window() && self.dock(window).is_some() => {
                None
            }
            None => self.render_browser_overlay(self.terminal.origin, cx),
        };
        let main = gpui::AnyView::from(self.main.clone());
        // Reused only while the docked terminal or browser is what redraws, and nothing
        // else drawn here (the modal viewer) is a view whose changes the
        // content may show. Otherwise it is rebuilt with every redraw of the
        // workspace, as it always was.
        let beside = self.render_beside(window, cx);
        let over = terminal.is_some() || browser.is_some() || !beside.is_empty();
        let main = if over && !self.viewer_modal(window) {
            main.cached(gpui::StyleRefinement::default().size_full())
        } else {
            main
        };
        self.shell(window, cx)
            .child(chrome::measure(
                cx.entity().downgrade(),
                |this: &mut Self, bounds, _| {
                    let moved = this.terminal.origin != bounds.origin;
                    this.terminal.origin = bounds.origin;
                    moved
                },
            ))
            .child(main)
            .children(beside)
            .children(terminal)
            .children(browser)
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests;
