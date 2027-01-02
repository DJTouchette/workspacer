//! Settings: a category rail beside grouped cards, with a search box that
//! filters every preference across categories by title, description and
//! keywords. The rail and the search box stay put; only the cards scroll.
//!
//! To add a preference, push one [`Entry`] in `settings_entries` and list its
//! id where it belongs in [`SettingsSection::groups`].
use super::*;
use chrome::ControlTextStyle;
use gpui::AnyElement;
use gpui_component::{Disableable, switch::Switch};
use wks_native::requests::ShellRequest;
use wks_native::sessions::session::AlertKind;
use wks_native::shell::hub_settings::GitServer;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum AgentsTab {
    #[default]
    General,
    Claude,
    Codex,
    Antigravity,
}

impl AgentsTab {
    pub(in crate::ui) const ALL: [Self; 4] =
        [Self::General, Self::Claude, Self::Codex, Self::Antigravity];

    pub(in crate::ui) fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub(in crate::ui) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    pub(in crate::ui) fn provider(self) -> Option<Provider> {
        match self {
            Self::General => None,
            Self::Claude => Some(Provider::Claude),
            Self::Codex => Some(Provider::Codex),
            Self::Antigravity => Some(Provider::Antigravity),
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::General => "",
            Self::Claude => "Anthropic Claude Code CLI · Defaults for new Claude sessions.",
            Self::Codex => "OpenAI Codex CLI · Defaults for new Codex sessions.",
            Self::Antigravity => "Antigravity CLI · Defaults for new Antigravity sessions.",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum SettingsSection {
    #[default]
    General,
    Appearance,
    Themes,
    Chat,
    Keyboard,
    Providers,
    Assistant,
    Background,
    Integrations,
    Remote,
    About,
}

/// Where a group's preferences are kept, shown beside its heading.
const DEVICE: Option<&str> = Some("This device");
const HUB: Option<&str> = Some("Hub settings");
const HUB_OWNER: Option<&str> = Some("Hub settings · owner only");

/// One titled card of related preferences inside a category.
struct SettingsGroup {
    heading: &'static str,
    scope: Option<&'static str>,
    /// Entry ids in display order. An id with no entry right now (a custom
    /// theme's editor while none is active) is skipped.
    ids: &'static [&'static str],
}

const fn group(
    heading: &'static str,
    scope: Option<&'static str>,
    ids: &'static [&'static str],
) -> SettingsGroup {
    SettingsGroup {
        heading,
        scope,
        ids,
    }
}

impl SettingsSection {
    pub(in crate::ui) const ALL: [Self; 11] = [
        Self::General,
        Self::Appearance,
        Self::Themes,
        Self::Chat,
        Self::Keyboard,
        Self::Providers,
        Self::Assistant,
        Self::Background,
        Self::Integrations,
        Self::Remote,
        Self::About,
    ];

    pub(in crate::ui) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Themes => "Custom themes",
            Self::Chat => "Chat",
            Self::Keyboard => "Keyboard",
            Self::Providers => "Providers",
            Self::Assistant => "Assistant",
            Self::Background => "Background",
            Self::Integrations => "Integrations",
            Self::Remote => "Remote",
            Self::About => "About",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::General => "The window, its layout, alerts and terminals.",
            Self::Appearance => "Theme, fonts, size and motion.",
            Self::Themes => "Make a palette your own: every color, the corners, live.",
            Self::Chat => "How conversations and tool calls read.",
            Self::Keyboard => "Move around your workspace at your own pace.",
            Self::Providers => {
                "Defaults for new sessions, per-provider options, and shared hub policy."
            }
            Self::Assistant => {
                "The assistant at the top of the sidebar: its name, memory and skills."
            }
            Self::Background => "What the hub does on its own.",
            Self::Integrations => {
                "Issue trackers, pull requests, the browser and the pages agents make."
            }
            Self::Remote => "Reach this machine from your phone, and link other machines.",
            Self::About => "Version and updates.",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Settings2,
            Self::Appearance => IconName::Sun,
            Self::Themes => IconName::Palette,
            Self::Chat => IconName::Inbox,
            Self::Keyboard => IconName::SquareTerminal,
            Self::Providers => IconName::Bot,
            Self::Assistant => IconName::CircleUser,
            Self::Background => IconName::Calendar,
            Self::Integrations => IconName::ExternalLink,
            Self::Remote => IconName::Globe,
            Self::About => IconName::Info,
        }
    }

    /// The rail heading this category starts, if any. `Some("")` is a break
    /// without words.
    fn rail_heading(self) -> Option<&'static str> {
        match self {
            Self::General => Some("THIS APP"),
            Self::Providers => Some("AGENTS"),
            Self::Integrations => Some("CONNECTIONS"),
            Self::About => Some(""),
            _ => None,
        }
    }

    /// How the category's entries are grouped and ordered. An entry missing
    /// here still shows, in a last card of its own. Providers lays itself out
    /// in tabs (`render_agents_section`).
    fn groups(self) -> &'static [SettingsGroup] {
        const GENERAL: &[SettingsGroup] = &[
            group(
                "WINDOW & ALERTS",
                DEVICE,
                &[
                    "notifications",
                    "alert-events",
                    "alert-sound",
                    "keep-running",
                ],
            ),
            group(
                "LAYOUT",
                DEVICE,
                &["window-layout", "side-by-side", "tool-rail"],
            ),
            group("TERMINAL", HUB_OWNER, &["terminal-shell"]),
        ];
        const APPEARANCE: &[SettingsGroup] = &[
            group("COLOR", DEVICE, &["theme", "match-system"]),
            group(
                "TEXT & SIZE",
                DEVICE,
                &[
                    "interface-size",
                    "text-size",
                    "interface-font",
                    "code-font",
                    "preview",
                    "reset-typography",
                ],
            ),
            group("MOTION", DEVICE, &["reduce-motion"]),
        ];
        const THEMES: &[SettingsGroup] = &[
            group(
                "LIBRARY",
                DEVICE,
                &[
                    "custom-themes",
                    "custom-theme-name",
                    "custom-theme-corners",
                    "custom-theme-actions",
                ],
            ),
            group(
                "PALETTE",
                DEVICE,
                &["custom-theme-contrast", "custom-theme-colors"],
            ),
            group("REFERENCE", None, &["design-system"]),
        ];
        const CHAT: &[SettingsGroup] = &[
            group("DISPLAY", DEVICE, &["simple-chat", "clock"]),
            group("COMPOSER", HUB, &["prompt-suggestions"]),
        ];
        const KEYBOARD: &[SettingsGroup] = &[
            group("INPUT", DEVICE, &["send-key", "vim"]),
            group("REFERENCE", None, &["shortcuts"]),
        ];
        const ASSISTANT: &[SettingsGroup] = &[
            group("IDENTITY", HUB, &["assistant-name", "assistant-folder"]),
            group(
                "MEMORY & SKILLS",
                HUB,
                &[
                    "running-summaries",
                    "assistant-fresh-after-idle",
                    "assistant-skills",
                ],
            ),
        ];
        const BACKGROUND: &[SettingsGroup] = &[
            group(
                "SESSIONS",
                HUB,
                &[
                    "idle-pause",
                    "keep-awake",
                    "prewarm-resume",
                    "artifact-cleanup",
                ],
            ),
            group(
                "SAVED CHATS",
                HUB_OWNER,
                &[
                    "saved-chats",
                    "keep-chats",
                    "keep-tool-output",
                    "chat-expiry",
                    "back-up-chats",
                    "import-chats",
                ],
            ),
            group("USAGE & STARTUP", HUB, &["keep-warm", "startup-checks"]),
        ];
        const INTEGRATIONS: &[SettingsGroup] = &[
            group(
                "ISSUE TRACKER",
                HUB_OWNER,
                &[
                    "jira-tickets",
                    "github-issues",
                    "gitlab-server",
                    "gitea-server",
                    "ticket-updates",
                ],
            ),
            group("CODE REVIEW", HUB_OWNER, &["pull-requests"]),
            group(
                "BROWSER",
                HUB_OWNER,
                &["browser-recording", "browser-path", "browser-sites"],
            ),
            group(
                "BOARDS",
                HUB_OWNER,
                &["board-design", "board-files", "board-pages"],
            ),
        ];
        const REMOTE: &[SettingsGroup] = &[
            group("SHARING", None, &["tailscale"]),
            group(
                "PHONES & BROWSERS",
                None,
                &["pair-phone", "paired-devices", "phone-notifications"],
            ),
            group("OTHER MACHINES", None, &["linked-machines"]),
        ];
        const ABOUT: &[SettingsGroup] = &[
            group("UPDATES", None, &["updates"]),
            group("DATA", None, &["electron-import"]),
        ];
        match self {
            Self::General => GENERAL,
            Self::Appearance => APPEARANCE,
            Self::Themes => THEMES,
            Self::Chat => CHAT,
            Self::Keyboard => KEYBOARD,
            Self::Providers => &[],
            Self::Assistant => ASSISTANT,
            Self::Background => BACKGROUND,
            Self::Integrations => INTEGRATIONS,
            Self::Remote => REMOTE,
            Self::About => ABOUT,
        }
    }
}

/// Every whitespace-separated term must appear in one of the haystacks,
/// case-insensitively; an empty query matches everything.
pub(in crate::ui) fn settings_match(query: &str, haystacks: &[&str]) -> bool {
    let haystacks: Vec<String> = haystacks.iter().map(|h| h.to_lowercase()).collect();
    query
        .split_whitespace()
        .map(str::to_lowercase)
        .all(|term| haystacks.iter().any(|h| h.contains(&term)))
}

enum Layout {
    /// Title and description left, control right.
    Row,
    /// Title and description left, control right, with a status line below.
    RowWithFooter(AnyElement),
    /// Title and description above a full-width control.
    Block,
}

struct Entry {
    section: SettingsSection,
    id: &'static str,
    title: &'static str,
    description: &'static str,
    keywords: &'static str,
    layout: Layout,
    control: AnyElement,
}

impl Entry {
    fn new(
        section: SettingsSection,
        id: &'static str,
        title: &'static str,
        description: &'static str,
        keywords: &'static str,
        layout: Layout,
        control: impl IntoElement,
    ) -> Self {
        Self {
            section,
            id,
            title,
            description,
            keywords,
            layout,
            control: control.into_any_element(),
        }
    }

    fn matches(&self, query: &str) -> bool {
        settings_match(
            query,
            &[
                self.title,
                self.description,
                self.keywords,
                self.section.label(),
            ],
        )
    }
}

/// A setting as the palette lists it.
#[derive(Clone)]
pub(in crate::ui) struct SettingHit {
    pub section: SettingsSection,
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub keywords: &'static str,
}

impl Workspace {
    /// Every setting this app offers now, for the palette's search.
    pub(in crate::ui) fn setting_hits(&self, cx: &mut Context<Self>) -> Vec<SettingHit> {
        self.settings_entries(true, cx)
            .into_iter()
            .map(|entry| SettingHit {
                section: entry.section,
                id: entry.id,
                title: entry.title,
                description: entry.description,
                keywords: entry.keywords,
            })
            .collect()
    }

    /// Settings, narrowed to the one named `title`.
    pub(in crate::ui) fn open_setting(
        &mut self,
        section: SettingsSection,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ask_window(window, cx, move |this, window, cx| {
            this.open_setting(section, title, window, cx)
        }) {
            return;
        }
        self.enter_settings_section(section, cx);
        self.show_screen(Screen::Settings, window, cx);
        self.settings_search
            .update(cx, |input, cx| input.set_value(title, window, cx));
    }

    /// Pill-group choice used for small enumerations (text size, agent).
    pub(in crate::ui) fn segmented<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: Vec<(T, String)>,
        selected: T,
        on_pick: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        self.segmented_enabled(id, options, selected, true, on_pick, cx)
    }

    /// `segmented` that can be disabled as a whole (while a request runs).
    /// Every option shares one height and centers its label.
    /// Options that don't fit the space wrap instead of running out of it.
    pub(in crate::ui) fn segmented_enabled<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: Vec<(T, String)>,
        selected: T,
        enabled: bool,
        on_pick: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        div()
            .flex_shrink_0()
            .max_w_full()
            .flex()
            .flex_wrap()
            .gap_1()
            .p(px(3.))
            .rounded(px(radius::SEGMENTED_GROUP))
            .bg(rgb(p.base))
            .border_1()
            .border_color(rgb(p.border))
            .children(options.into_iter().enumerate().map(|(ix, (value, label))| {
                let active = value == selected;
                let on_pick = on_pick.clone();
                chrome::interactive_control(div().id((id, ix)), p, enabled)
                    .debug_selector(move || format!("{id}-{ix}"))
                    .h(px(control::HEIGHT_SM))
                    .min_w(px(44.))
                    .max_w_full()
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .text_size(px(scale::META))
                    .line_height(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(match (enabled, active) {
                        (false, _) => p.disabled,
                        (true, true) => p.text,
                        (true, false) => p.muted,
                    }))
                    .when(active, |d| d.bg(rgb(p.selected)))
                    .child(div().min_w_0().truncate().child(label))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .hover(move |s| s.text_color(rgb(p.text)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_pick(this, value.clone(), window, cx)
                            }))
                    })
            }))
    }

    fn settings_entries(&self, include_agents: bool, cx: &mut Context<Self>) -> Vec<Entry> {
        use SettingsSection as S;
        let p = self.palette();
        let mut entries = Vec::new();

        let themes = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                // Eight palettes: equal tiles that wrap rather than one row
                // squeezed to unreadable previews in a narrow window.
                div()
                    .debug_selector(|| "theme-picker".into())
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(Appearance::ALL.into_iter().map(|appearance| {
                        let active =
                            self.custom_themes.active.is_none() && self.appearance == appearance;
                        theme_editor::theme_tile(
                            appearance.label().into(),
                            appearance.label().into(),
                            appearance.palette(),
                            active,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_theme(appearance, window, cx)
                        }))
                        .into_any_element()
                    }))
                    .children(self.custom_theme_tiles(cx)),
            )
            .when(self.settings.match_system, |d| {
                d.child(
                    div()
                        .debug_selector(|| "theme-system-pair".into())
                        .text_size(px(scale::META))
                        .text_color(rgb(p.muted))
                        .child(format!(
                            "System light: {} · System dark: {}",
                            self.settings.system_light.label(),
                            self.settings.system_dark.label()
                        )),
                )
            })
            .when(!self.theme_error.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.warning))
                        .child(self.theme_error.clone()),
                )
            });
        entries.push(Entry::new(
            S::Appearance,
            "theme",
            "Theme",
            "Dark, Light, Nord, or Omarchy's Tokyo Night, Catppuccin Mocha and Latte, Gruvbox and Everforest. Press t in Normal mode to cycle.",
            "palette color colour dark light nord mode omarchy tokyo night catppuccin mocha latte gruvbox everforest",
            Layout::Block,
            themes,
        ));
        entries.push(Entry::new(
            S::Appearance,
            "match-system",
            "Match system",
            "Follow the system's light or dark setting. The theme you pick while the system is light is kept for light, and the one you pick while it is dark for dark. Choosing one of your own themes turns this off.",
            "system automatic auto follow os light dark mode appearance day night sunset scheme",
            Layout::Row,
            Switch::new("settings-match-system")
                .checked(self.settings.match_system)
                .tooltip("Match system")
                .on_click(cx.listener(|this, checked, window, cx| {
                    this.settings.match_system = *checked;
                    if *checked {
                        // Start from what is worn now, for the setting the
                        // system has now.
                        let worn = this.appearance;
                        if Self::system_is_dark(window) {
                            this.settings.system_dark = worn;
                        } else {
                            this.settings.system_light = worn;
                        }
                    }
                    this.save_settings(cx);
                    this.follow_system(window, cx);
                    cx.notify();
                })),
        ));

        let custom_tiles = div()
            .debug_selector(|| "custom-theme-picker".into())
            .flex()
            .flex_wrap()
            .gap_2()
            .children(self.custom_theme_tiles(cx));
        entries.push(Entry::new(
            S::Themes,
            "custom-themes",
            "Your themes",
            if self.custom_themes.active.is_some() {
                "Changes apply as you type and are saved on this device. New theme starts from the one in use."
            } else {
                "New theme copies the palette in use; then change any color below. Saved on this device."
            },
            "custom theme palette color colour create new make own personal editor",
            Layout::Block,
            custom_tiles,
        ));
        if let Some(name) = self.render_theme_name() {
            entries.push(Entry::new(
                S::Themes,
                "custom-theme-name",
                "Name",
                "Shown on its tile in Appearance.",
                "custom theme name rename title",
                Layout::Row,
                name,
            ));
        }
        if let Some(corners) = self.render_theme_corners(cx) {
            entries.push(Entry::new(
                S::Themes,
                "custom-theme-corners",
                "Corners",
                "Controls, cards and the composer round together: Crisp, Soft (the default) or Round.",
                "custom theme corners radius rounded square sharp round shape",
                Layout::Row,
                corners,
            ));
        }
        if let Some(colors) = self.render_theme_colors(cx) {
            entries.push(Entry::new(
                S::Themes,
                "custom-theme-colors",
                "Colors",
                "Type a hex value (#rrggbb; Selection takes #rrggbbaa). A dot marks a color you changed; the arrow restores the base theme's.",
                "custom theme colors colour hex palette accent background text surface border status code",
                Layout::Block,
                colors,
            ));
        }
        if let Some(report) = self.render_theme_contrast() {
            entries.push(Entry::new(
                S::Themes,
                "custom-theme-contrast",
                "Readability",
                "The same contrast floors every built-in theme is tested against.",
                "custom theme contrast readability accessibility wcag legible",
                Layout::Block,
                report,
            ));
        }
        if let Some(actions) = self.render_theme_actions(cx) {
            entries.push(Entry::new(
                S::Themes,
                "custom-theme-actions",
                "Manage",
                "Duplicate to try a variation. Deleting returns you to the built-in it started from.",
                "custom theme duplicate copy delete remove",
                Layout::Row,
                actions,
            ));
        }

        entries.push(Entry::new(
            S::Themes,
            "design-system",
            "Design system",
            "Every color, type size, control and status tone in the current theme, side by side. Normal mode: g y.",
            "design system gallery tokens components style guide preview palette swatches",
            Layout::Row,
            self.button("open-design-system", "Open gallery", true)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.show_screen(Screen::DesignSystem, window, cx)
                })),
        ));
        entries.push(Entry::new(
            S::Appearance,
            "interface-size",
            "Interface size",
            "Scales the whole app on top of your display's scaling. Ctrl/Cmd + and − step it; Ctrl/Cmd 0 resets.",
            "zoom scale dpi size bigger smaller tiny huge display resolution",
            Layout::Block,
            div().flex().child(self.segmented(
                "interface-size",
                wks_native::shell::navigation::INTERFACE_SCALES
                    .into_iter()
                    .map(|pct| (pct, format!("{pct}%")))
                    .collect(),
                self.settings.interface_scale,
                |this, pct, window, cx| this.set_interface_scale(pct, window, cx),
                cx,
            )),
        ));
        entries.push(Entry::new(
            S::General,
            "window-layout",
            "Window layout",
            "Tall suits a portrait monitor: panels open below the conversation and the sidebar starts as its rail. Auto picks it whenever the window is taller than it is wide.",
            "layout portrait vertical monitor tall wide landscape orientation rotate rail sidebar dock below",
            Layout::Row,
            self.segmented(
                "window-layout",
                wks_native::shell::navigation::WindowLayout::ALL
                    .into_iter()
                    .map(|layout| (layout, layout.label().to_owned()))
                    .collect(),
                self.settings.window_layout,
                |this, layout, window, cx| {
                    this.settings.window_layout = layout;
                    this.save_settings(cx);
                    window.refresh();
                },
                cx,
            ),
        ));
        entries.push(Entry::new(
            S::Assistant,
            "assistant-name",
            "Assistant name",
            "What the assistant at the top of the sidebar is called, everywhere you read it. Every client of this hub uses it.",
            "assistant name rename lookout juno companion triage helper",
            Layout::Block,
            self.render_assistant_name(cx),
        ));
        entries.push(Entry::new(
            S::Assistant,
            "running-summaries",
            "Running summaries",
            "The hub keeps a short summary of each thread as it goes, using the summary model's tokens. Off, the assistant reads threads directly when you ask.",
            "running summaries summary model tokens cost assistant lookout juno lineage catch up",
            Layout::Row,
            self.render_running_summaries(cx),
        ));
        entries.push(Entry::new(
            S::Assistant,
            "assistant-folder",
            "Assistant folder",
            "The folder the assistant runs in, kept apart from your projects so no project's instructions, skills or tools reach it.",
            "assistant folder directory cwd working lookout juno home workspacer",
            Layout::Block,
            self.render_assistant_folder(cx),
        ));
        entries.push(Entry::new(
            S::Assistant,
            "assistant-fresh-after-idle",
            "Fresh conversation after",
            "When you come back to the assistant after this long, it starts a fresh conversation. Your preferences, its promises and a recap carry over; anything it did not note does not.",
            "assistant fresh conversation reset idle hours new lookout juno memory recap",
            Layout::Row,
            self.render_assistant_idle(cx),
        ));
        entries.push(Entry::new(
            S::Assistant,
            "assistant-skills",
            "Skills",
            "Recipes for tasks you repeat. The assistant saves one when you ask, or when you ask for the same kind of thing again, and every new session gets them from its next start.",
            "skills skill recipe saved repeat assistant lookout juno habits delete remove",
            Layout::Block,
            self.render_user_skills(cx),
        ));
        entries.push(Entry::new(
            S::Appearance,
            "reduce-motion",
            "Reduce motion",
            "The title capsule reveals its actions and grows around notices at once, without springing into shape. Fades stay.",
            "motion animation animate spring bounce reduce reduced accessibility island",
            Layout::Row,
            Switch::new("settings-reduce-motion")
                .checked(self.settings.reduce_motion)
                .tooltip("Reduce motion")
                .on_click(cx.listener(|this, checked, _, cx| {
                    this.settings.reduce_motion = *checked;
                    this.save_settings(cx);
                })),
        ));
        entries.push(Entry::new(
            S::General,
            "side-by-side",
            "Chats side by side",
            "Up to three chats in one window, where they fit. Ctrl-click a session (⌘-click on a Mac), or choose Open beside in its menu. The sidebar keeps each split. Off, a session always opens by itself, and splits stay for when this is on again.",
            "split side by side beside two chats columns panes tabs tile layout window",
            Layout::Row,
            Switch::new("settings-side-by-side")
                .checked(self.settings.side_by_side)
                .tooltip("Chats side by side")
                .on_click(cx.listener(|this, checked, window, cx| {
                    this.settings.side_by_side = *checked;
                    this.save_settings(cx);
                    this.sync_split(window, cx);
                })),
        ));
        entries.push(Entry::new(
            S::General,
            "tool-rail",
            "Floating tool rail",
            "On wide windows, the session's tools (changes, files, terminal, history, details, model, continue with) float at the chat's right edge instead of showing when you hover the title, along with the task list, line counts, pull request and background tasks. Narrow windows always keep them in the title.",
            "tools toolbar rail floating actions title capsule pill buttons right side",
            Layout::Row,
            Switch::new("settings-tool-rail")
                .checked(self.settings.tool_rail)
                .tooltip("Floating tool rail")
                .on_click(cx.listener(|this, checked, _, cx| {
                    this.settings.tool_rail = *checked;
                    this.save_settings(cx);
                })),
        ));
        entries.push(Entry::new(
            S::Appearance,
            "interface-font",
            "Interface font",
            "Used for the app and conversation text.",
            "font family typeface ui sans",
            Layout::Block,
            Select::new(&self.fonts.interface).w_full(),
        ));
        entries.push(Entry::new(
            S::Appearance,
            "code-font",
            "Code font",
            "Used for code, commands and paths.",
            "font family typeface monospace mono",
            Layout::Block,
            Select::new(&self.fonts.code).w_full(),
        ));
        entries.push(Entry::new(
            S::Appearance,
            "text-size",
            "Conversation text size",
            "Body size for messages; headings scale with it.",
            "font size zoom scale bigger smaller reading",
            Layout::Row,
            self.segmented(
                "text-size",
                [13u8, 15, 17, 19]
                    .into_iter()
                    .map(|size| (size, format!("{size}")))
                    .collect(),
                self.settings.text_size,
                |this, size, window, cx| {
                    this.settings.text_size = size;
                    this.apply_typography(cx);
                    this.save_settings(cx);
                    window.refresh();
                },
                cx,
            ),
        ));
        entries.push(Entry::new(
            S::Appearance,
            "preview",
            "Preview",
            "How your fonts read together.",
            "sample example",
            Layout::Block,
            div()
                .p_3()
                .rounded(px(p.control_radius))
                .bg(rgb(p.chat))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .font_family(self.fonts.resolved(
                            &self.settings.interface_font,
                            "Inter",
                            cx,
                        ))
                        .text_size(px(self.settings.text_size as f32))
                        .child("The quick brown fox jumps over the lazy dog."),
                )
                .child(
                    div()
                        .font_family(self.fonts.resolved(
                            &self.settings.code_font,
                            "JetBrains Mono",
                            cx,
                        ))
                        .text_size(px((self.settings.text_size as f32 - 2.).max(12.)))
                        .text_color(rgb(p.accent))
                        .child("const workspace = await connect();"),
                ),
        ));
        entries.push(Entry::new(
            S::Appearance,
            "reset-typography",
            "Reset typography",
            "Inter, JetBrains Mono and 15 px.",
            "default restore fonts",
            Layout::Row,
            self.quiet_button("reset-fonts", "Reset", IconName::Undo2, true)
                .on_click(cx.listener(|this, _, window, cx| {
                    let defaults = Settings::default();
                    this.settings.interface_font = defaults.interface_font;
                    this.settings.code_font = defaults.code_font;
                    this.settings.text_size = defaults.text_size;
                    this.fonts.sync(&this.settings, window, cx);
                    this.apply_typography(cx);
                    this.save_settings(cx);
                    window.refresh();
                })),
        ));

        entries.push(Entry::new(
            S::General,
            "keep-running",
            "Keep running when closed",
            if self.extras.hub_service {
                "Minimize to the taskbar or Dock. The hub is a service and runs either way."
            } else {
                "Minimize to the taskbar or Dock. Use Quit to stop the local backend."
            },
            "background tray minimize close quit",
            Layout::Row,
            Switch::new("settings-background")
                .checked(self.settings.keep_running)
                .tooltip("Keep running when closed")
                .on_click(cx.listener(|this, checked, _, cx| this.set_keep_running(*checked, cx))),
        ));
        entries.push(Entry::new(
            S::General,
            "notifications",
            "Notifications",
            "Completion, approval, question and pull request alerts while this window is inactive.",
            "alerts notify desktop approval question done pull request ci merged",
            Layout::Row,
            Switch::new("settings-notifications")
                .checked(self.settings.notifications)
                .tooltip("Notifications")
                .on_click(cx.listener(|this, checked, _, cx| {
                    this.settings.notifications = *checked;
                    this.save_settings(cx);
                })),
        ));
        entries.push(Entry::new(
            S::General,
            "alert-events",
            "What alerts",
            "On this device. Mute one session from its details.",
            "alerts notifications events approvals questions finished failures limits pull requests messages mute muted session unmute",
            Layout::Block,
            self.render_alert_events(cx),
        ));
        entries.push(Entry::new(
            S::General,
            "alert-sound",
            "Alert sound",
            "Play the system's notification sound with an alert, where the desktop has one.",
            "alerts notifications sound silent quiet",
            Layout::Row,
            Switch::new("settings-alert-sound")
                .checked(self.settings.alert_sound)
                .disabled(!self.settings.notifications)
                .tooltip("Alert sound")
                .on_click(cx.listener(|this, checked, _, cx| {
                    this.settings.alert_sound = *checked;
                    this.save_settings(cx);
                })),
        ));
        entries.push(Entry::new(
            S::General,
            "terminal-shell",
            "Default terminal shell",
            "What a session's terminal starts. Shells are the ones installed on the hub's machine.",
            "terminal shell console bash zsh fish powershell pwsh cmd command prompt wsl git bash default",
            Layout::Block,
            self.render_terminal_shell(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "jira-tickets",
            "Issue tracker (Jira)",
            "Connect Jira for the Tickets page, `#` ticket search in the composer, and clickable ticket keys in chat.",
            "jira tickets issues tracker atlassian site email token file jql projects hash #",
            Layout::Block,
            self.render_jira_settings(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "github-issues",
            "GitHub Issues",
            "Show the issues of the repositories you list as tickets.",
            "github tickets issues tracker enterprise site projects repositories gh",
            Layout::Block,
            self.render_git_server(GitServer::Github, cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "gitlab-server",
            "GitLab",
            "Sign in to GitLab for merge requests, and show its issues as tickets.",
            "gitlab tickets issues tracker merge pull requests site token file projects gitServers",
            Layout::Block,
            self.render_git_server(GitServer::Gitlab, cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "gitea-server",
            "Gitea",
            "Sign in to Gitea for pull requests, and show its issues as tickets.",
            "gitea forgejo tickets issues tracker pull requests site token file projects gitServers",
            Layout::Block,
            self.render_git_server(GitServer::Gitea, cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "ticket-updates",
            "Ticket updates",
            "How agents hear about the tickets you attach to their sessions. Mute one ticket in Session details.",
            "jira ticket updates notify agent comments status description mute watch",
            Layout::Block,
            self.render_ticket_update_settings(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "pull-requests",
            "Pull requests",
            "How the hub follows the pull requests sessions work on.",
            "pull request pr github azure devops link branch notify agent review comments ci checks merge",
            Layout::Block,
            self.render_pull_request_settings(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "browser-recording",
            "Record agent runs",
            "Keep what agents do in the built-in browser, to play back from the browser pane. Recordings stay on the hub's machine.",
            "browser recording replay video agent run keep days delete chromium",
            Layout::Block,
            self.render_browser_recording(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "browser-path",
            "Chromium",
            "The browser the hub runs, without a window. Leave blank to use the one it finds.",
            "browser chromium chrome brave edge path binary program install",
            Layout::Block,
            self.render_browser_path(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "browser-sites",
            "Sites",
            "Which sites agents may open in the built-in browser. Pages on this machine need no answer.",
            "browser sites allowed blocked permission always allow all approve ask every remove",
            Layout::Block,
            self.render_browser_sites(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "board-design",
            "Board design",
            "Agents make pages for you: screenshots, reports, comparisons, plans. They wear your theme.",
            "boards pages html report screenshots gallery design font width spacing theme look",
            Layout::Block,
            self.render_board_design(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "board-files",
            "Your own styles and rules",
            "A stylesheet laid over the design, and rules every agent follows when it makes a page.",
            "boards css stylesheet custom rules guidelines instructions edit file",
            Layout::Block,
            self.render_board_files(cx),
        ));
        entries.push(Entry::new(
            S::Integrations,
            "board-pages",
            "All boards",
            "Every page agents made: open, rename, keep or delete them. One nobody opened or updated for a while expires, unless you keep it. They stay on the hub's machine.",
            "boards list all pages open delete rename keep expire storage",
            Layout::Block,
            self.render_board_pages(cx),
        ));
        entries.push(Entry::new(
            S::Remote,
            "tailscale",
            "Tailscale HTTPS",
            "Serve Workspacer to devices on your tailnet with Tailscale Serve. Nothing is exposed to the public internet.",
            "remote phone mobile share tailscale serve https tailnet network",
            Layout::Block,
            self.render_remote_sharing(cx),
        ));
        entries.push(Entry::new(
            S::Remote,
            "pair-phone",
            "Pair a phone",
            "A pairing link works once, for ten minutes. Choose the least access you need.",
            "remote phone mobile pair qr code token scope link",
            Layout::Block,
            self.render_phone_pairing(cx),
        ));
        entries.push(Entry::new(
            S::Remote,
            "paired-devices",
            "Paired devices",
            "Phones and browsers paired with this machine, and older long-lived links.",
            "remote phone devices tokens revoke pairing",
            Layout::Block,
            self.render_paired_devices(cx),
        ));
        entries.push(Entry::new(
            S::Remote,
            "linked-machines",
            "Linked machines",
            "Other machines' hubs this hub links to. Their sessions appear in the sidebar, labelled with the machine.",
            "remote federation peers linked machines hosts hub token peers.json",
            Layout::Block,
            self.render_linked_machines(cx),
        ));
        entries.push(Entry::new(
            S::Remote,
            "phone-notifications",
            "Phone notifications",
            "Phones that turned notifications on, how each push service is delivering, and a test notification for each.",
            "remote phone mobile push notifications devices test delivery apple google fcm",
            Layout::Block,
            self.render_push_devices(cx),
        ));

        if include_agents {
            entries.extend(self.agents_search_entries(cx));
        }

        entries.push(Entry::new(
            S::Background,
            "keep-warm",
            "Keep usage windows warm",
            "Claude and Codex subscriptions meter usage in 5-hour windows that start with the first message. When a window has lapsed, the hub sends one tiny turn so a fresh one is already running; it never sends one while a window is active. Runs on the hub that owns the sessions.",
            "keep warm keepwarm usage window 5 hour five rate limit subscription ping heartbeat claude codex schedule daily interval",
            Layout::Block,
            self.render_keep_warm(cx),
        ));
        entries.push(Entry::new(
            S::Background,
            "artifact-cleanup",
            "Clean up session worktrees",
            "Reclaims disk from build and dependency output in stopped sessions' worktrees. A worktree with a running session is skipped.",
            "artifact cleanup worktree disk space node_modules target build dist delete reclaim prune cleanup-agents",
            Layout::Block,
            self.render_artifact_cleanup(cx),
        ));
        entries.push(Entry::new(
            S::Background,
            "idle-pause",
            "Pause quiet sessions after",
            "A Claude or Codex session nothing happens in stops its process to free memory, and continues with your next message. A cloud server that sleeps may pause it sooner.",
            "idle pause shutdown minutes sleep stop quiet sessions memory never off idleShutdownMinutes",
            Layout::Block,
            self.render_idle_pause(cx),
        ));
        entries.extend(self.saved_chats_entries(cx));
        entries.push(Entry::new(
            S::Background,
            "keep-awake",
            "Keep the computer awake while agents work",
            "The hub's computer does not go to sleep while an agent, a background task or a job works, and may again a minute after the last one stops. Waiting for you does not count. The screen still turns off and locks. Don't rely on it with a laptop's lid closed: most go to sleep anyway. Linux needs systemd 257 or later.",
            "keep awake stay awake sleep suspend standby hibernate inhibit caffeinate caffeine power battery laptop lid overnight",
            Layout::Row,
            self.render_keep_awake(cx),
        ));
        entries.push(Entry::new(
            S::Background,
            "prewarm-resume",
            "Pre-warm paused sessions",
            "Opening a paused Claude session starts its CLI on the hub before you send, so the first reply comes sooner. Nothing is sent until you do; switching away stops it. Skipped when a SessionStart hook is configured.",
            "pre-warm prewarm preload resume paused claude cli start faster first message boot",
            Layout::Row,
            self.render_prewarm_resume(cx),
        ));
        entries.push(Entry::new(
            S::Chat,
            "prompt-suggestions",
            "Suggest the next prompt",
            "After a turn, Claude suggests what you might send next, in the empty composer: Tab uses it, typing dismisses it, and it is never sent by itself. Each one is a short extra request on the session's own model and counts toward your usage. For Claude sessions you start; applies to sessions started or resumed after you change it.",
            "prompt suggestions suggested next follow-up autocomplete ghost text tab composer claude predict",
            Layout::Row,
            self.render_prompt_suggestions(cx),
        ));
        entries.push(Entry::new(
            S::Background,
            "startup-checks",
            "At startup",
            "Reading usage fills the usage gauges before any session runs. The provider check sends one disposable turn to the assistant's provider, so a broken sign-in shows before you need it.",
            "startup boot usage poll gauges provider check login sign in assistant juno",
            Layout::Block,
            self.render_startup_checks(cx),
        ));
        entries.push(Entry::new(
            S::Chat,
            "simple-chat",
            "Simplified chat",
            "Show how long each reply took, as \"Worked for 4 min\", in place of the turn's tool calls, thinking and progress notes. Click the line to see them. Replies, questions and anything you denied stay in view. Shared with every device on this hub.",
            "simplified simple mode minimal compact quiet clean chat transcript hide tools thinking steps focus one card per turn group merge collapse work",
            Layout::Row,
            self.render_simple_chat(cx),
        ));
        entries.push(Entry::new(
            S::Chat,
            "clock",
            "12-hour clock",
            "Show AM / PM instead of a 24-hour clock.",
            "time timestamp am pm format",
            Layout::Row,
            Switch::new("settings-clock")
                .checked(self.settings.twelve_hour_clock)
                .tooltip("12-hour clock")
                .on_click(cx.listener(|this, checked, _, cx| {
                    this.settings.twelve_hour_clock = *checked;
                    this.remeasure_chat();
                    this.save_settings(cx);
                })),
        ));

        entries.push(Entry::new(
            S::Keyboard,
            "vim",
            "Vim navigation",
            "Normal mode for navigation, Insert mode for typing. Press v to toggle.",
            "vim keys modal normal insert hjkl",
            Layout::Row,
            Switch::new("toggle-vim")
                .checked(self.settings.vim_navigation)
                .tooltip("Vim navigation")
                .on_click(cx.listener(|this, checked, window, cx| {
                    this.settings.vim_navigation = *checked;
                    window.focus(&this.focus);
                    this.save_settings(cx);
                })),
        ));
        entries.push(Entry::new(
            S::Keyboard,
            "send-key",
            "Send messages with",
            "The composer's send key. The other combination adds a new line.",
            "enter send submit newline shift ctrl cmd composer keyboard shortcut",
            Layout::Row,
            self.segmented(
                "send-key",
                vec![
                    (
                        false,
                        if cfg!(target_os = "macos") {
                            "⌘ Enter".into()
                        } else {
                            "Ctrl Enter".into()
                        },
                    ),
                    (true, "Enter".into()),
                ],
                self.settings.enter_sends,
                |this, enter_sends, _, cx| {
                    this.settings.enter_sends = enter_sends;
                    this.save_settings(cx);
                },
                cx,
            ),
        ));
        entries.push(Entry::new(
            S::Keyboard,
            "shortcuts",
            "Shortcuts",
            "Vim shortcuts apply in Normal mode. Text fields keep ordinary editing keys.",
            "keys keybindings hotkeys shortcuts reference",
            Layout::Block,
            div().flex().flex_col().gap_2().children(
                [
                    (
                        "Esc",
                        "Leave a text field; press again to return to the conversation",
                    ),
                    (
                        "j / k",
                        "Next / previous session, project or settings category",
                    ),
                    ("gg / G", "First / last session or project"),
                    (
                        "i",
                        "Compose, edit the new-session form, or add a project path",
                    ),
                    ("/", "Filter sessions and projects, or search settings"),
                    ("g p / h", "Projects"),
                    ("Enter / l", "Open the selected project"),
                    ("g h / g d", "Session history / changes"),
                    ("g a / g e / g m", "Provider setup / session / model"),
                    ("g j", "Jobs"),
                    ("g i", "Tickets"),
                    ("g r", "Pull requests"),
                    ("g s", "Settings"),
                    ("g c", "Conversation"),
                    (
                        "Ctrl/Cmd J",
                        "Next session waiting on you (g n in Normal mode)",
                    ),
                    (
                        "y / x",
                        "Allow once / deny the request on screen, while you are not typing",
                    ),
                    ("r", "Quote the selected chat text in your reply"),
                    ("n", "New session in the selected project"),
                    (
                        "t / v / a",
                        "Settings: cycle theme / toggle Vim / switch default provider",
                    ),
                    ("Ctrl U / D", "Scroll conversation up / down"),
                    ("Ctrl/Cmd ,", "Settings (also when Vim navigation is off)"),
                    ("Ctrl/Cmd P", "Projects (also when Vim navigation is off)"),
                    (
                        "Ctrl/Cmd Enter",
                        "Send message, create session, or save a project path",
                    ),
                    (
                        "Enter / Shift Enter",
                        "With Send messages with Enter: send / new line in the composer",
                    ),
                    ("Ctrl/Cmd L", "Focus the editor"),
                    (
                        "Ctrl/Cmd \\",
                        "Open a session beside this chat (Ctrl \\ in a terminal or web page goes there)",
                    ),
                    (
                        "Ctrl Alt ← / →",
                        "The chat on the left / right (above / below in a tall window)",
                    ),
                    (
                        "Ctrl W, then H J K L / Q",
                        "In Normal mode: move between chats side by side / close this one",
                    ),
                    (
                        "Ctrl/Cmd Shift B",
                        "Show or hide the browser (g b in Normal mode)",
                    ),
                    (
                        "Ctrl/Cmd + / − / 0",
                        "Larger / smaller / default interface size",
                    ),
                ]
                .into_iter()
                .map(|(keys, label)| {
                    div()
                        .flex()
                        .gap_3()
                        .items_start()
                        .child(keycap(keys, p).w(px(120.)).flex_shrink_0())
                        .child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                }),
            ),
        ));

        entries.push(Entry::new(
            S::About,
            "updates",
            "Updates",
            "Follows the channel this build came from: nightly builds track the rolling nightly, stable builds the latest release.",
            "version release upgrade check download changelog nightly stable install",
            Layout::Block,
            self.render_update_card(cx),
        ));
        if self.extras.electron_import.is_some() {
            entries.push(Entry::new(
                S::About,
                "electron-import",
                "Import from the Electron app",
                "Copies the Electron app's settings, sessions, jobs, library and usage history into this app. The Electron app's own data is left untouched.",
                "import electron migrate desktop old app sessions settings history restore",
                Layout::Block,
                self.render_electron_import(cx),
            ));
        }
        entries
    }

    fn render_electron_import(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let imported = self
            .extras
            .electron_import
            .as_ref()
            .is_some_and(|(_, imported)| *imported);
        let requested = self.extras.electron_import_requested;
        let (status, tone) = if !self.extras.electron_import_error.is_empty() {
            (
                self.extras.electron_import_error.clone(),
                chrome::Tone::Error,
            )
        } else if requested {
            (
                "The import runs the next time Workspacer starts. What this app holds now is moved to a backup folder beside its data first."
                    .to_owned(),
                chrome::Tone::Warning,
            )
        } else if imported {
            (
                "Already imported once. Importing again replaces this app's sessions and settings with the Electron app's current ones."
                    .to_owned(),
                chrome::Tone::Info,
            )
        } else {
            (
                "This app started with its own data, so the Electron app's was not imported."
                    .to_owned(),
                chrome::Tone::Info,
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                chrome::notice_line(status, tone, p)
                    .debug_selector(|| "electron-import-status".into()),
            )
            .child(
                div().flex().child(
                    self.button(
                        "electron-import",
                        if requested {
                            "Cancel import"
                        } else {
                            "Import at next start"
                        },
                        true,
                    )
                    .debug_selector(|| "electron-import-button".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.request_electron_import(!requested, cx)
                    })),
                ),
            )
    }

    fn child_access_parts(&self, cx: &mut Context<Self>) -> (Div, Div) {
        let p = self.palette();
        let state = self.view.shell.child_access.status();
        let pending = state.is_some_and(|s| s.loading);
        let can_write = self.view.shell.connected && !self.demo && !pending;
        let current = self.extras.child_access;
        let error = state
            .filter(|s| !s.loading)
            .and_then(|s| s.error.map(str::to_owned));
        let (status, tone) = match (current, &error) {
            (_, Some(error)) => (
                format!("Couldn't reach the hub's setting: {error}"),
                chrome::Tone::Error,
            ),
            (None, None) if pending || self.view.shell.connected => {
                ("Reading the hub's setting…".to_owned(), chrome::Tone::Loading)
            }
            (None, None) => (
                "Connect to a hub to change this.".to_owned(),
                chrome::Tone::Info,
            ),
            (Some((true, _)), None) => (
                "On: new child sessions skip provider approval prompts.".to_owned(),
                chrome::Tone::Warning,
            ),
            (Some((false, true)), None) => (
                "Off. Fleet Manager workers still start with full access (the hub's Fleet setting).".to_owned(),
                chrome::Tone::Info,
            ),
            (Some((false, false)), None) => (
                "Off: child sessions ask before edits and commands, as their provider does.".to_owned(),
                chrome::Tone::Info,
            ),
        };
        let switch = div()
            .debug_selector(|| "child-access-switch".into())
            .flex_shrink_0()
            .child(
                Switch::new("settings-child-access")
                    .checked(current.is_some_and(|(on, _)| on))
                    .disabled(!can_write || current.is_none())
                    .tooltip("Child sessions start with full access")
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.request(
                            ShellRequest::ChildAccess {
                                set: Some(*checked),
                            },
                            cx,
                        );
                    })),
            );
        (switch, chrome::notice_line(status, tone, p))
    }

    fn job_access_parts(&self, cx: &mut Context<Self>) -> (Div, Div) {
        let p = self.palette();
        let state = self.view.shell.job_access.status();
        let pending = state.is_some_and(|s| s.loading);
        let can_write = self.view.shell.connected && !self.demo && !pending;
        let current = self.extras.job_access;
        let error = state
            .filter(|s| !s.loading)
            .and_then(|s| s.error.map(str::to_owned));
        let (status, tone) = match (current, &error) {
            (_, Some(error)) => (
                format!("Couldn't reach the hub's setting: {error}"),
                chrome::Tone::Error,
            ),
            (None, None) if pending || self.view.shell.connected => (
                "Reading the hub's setting…".to_owned(),
                chrome::Tone::Loading,
            ),
            (None, None) => (
                "Connect to a hub to change this.".to_owned(),
                chrome::Tone::Info,
            ),
            (Some(true), None) => (
                "On: sessions started by jobs skip provider approval prompts.".to_owned(),
                chrome::Tone::Warning,
            ),
            (Some(false), None) => (
                "Off: job sessions use the job's permission mode, or the provider default."
                    .to_owned(),
                chrome::Tone::Info,
            ),
        };
        let switch = div()
            .debug_selector(|| "job-access-switch".into())
            .flex_shrink_0()
            .child(
                Switch::new("settings-job-access")
                    .checked(current == Some(true))
                    .disabled(!can_write || current.is_none())
                    .tooltip("Jobs start sessions with full access")
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.request(
                            ShellRequest::JobAccess {
                                set: Some(*checked),
                            },
                            cx,
                        );
                    })),
            );
        (switch, chrome::notice_line(status, tone, p))
    }

    fn external_mcp_parts(&self, cx: &mut Context<Self>) -> (Div, Div) {
        let p = self.palette();
        let state = self.view.shell.external_mcp.status();
        let pending = state.is_some_and(|s| s.loading);
        let can_write = self.view.shell.connected && !self.demo && !pending;
        let current = self.extras.external_mcp;
        let error = state
            .filter(|s| !s.loading)
            .and_then(|s| s.error.map(str::to_owned));
        let (status, tone) = match (current, &error) {
            (_, Some(error)) => (
                format!("Couldn't reach the hub's setting: {error}"),
                chrome::Tone::Error,
            ),
            (None, None) if pending || self.view.shell.connected => (
                "Reading the hub's setting…".to_owned(),
                chrome::Tone::Loading,
            ),
            (None, None) => (
                "Connect to a hub to change this.".to_owned(),
                chrome::Tone::Info,
            ),
            (Some(true), None) => (
                "On: new Claude sessions load only workspacer and MCP library servers.".to_owned(),
                chrome::Tone::Warning,
            ),
            (Some(false), None) => (
                "Off: new Claude sessions load every MCP server Claude is configured with."
                    .to_owned(),
                chrome::Tone::Info,
            ),
        };
        let switch = div()
            .debug_selector(|| "external-mcp-switch".into())
            .flex_shrink_0()
            .child(
                Switch::new("settings-external-mcp")
                    .checked(current == Some(true))
                    .disabled(!can_write || current.is_none())
                    .tooltip("Skip external MCP servers in new sessions")
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.request(
                            ShellRequest::ExternalMcp {
                                set: Some(*checked),
                            },
                            cx,
                        );
                    })),
            );
        (switch, chrome::notice_line(status, tone, p))
    }

    /// The `agents.ignoreExternalMcp` switch and its status line; shown on the
    /// Session page's MCP card where there is no settings row heading above it.
    pub(in crate::ui) fn render_external_mcp(&self, cx: &mut Context<Self>) -> Div {
        let (switch, notice) = self.external_mcp_parts(cx);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex().items_center().gap_3().child(switch).child(
                    div()
                        .text_size(px(scale::META))
                        .child("Skip external MCP servers in new sessions"),
                ),
            )
            .child(notice)
    }

    pub(in crate::ui) fn select_agents_tab(
        &mut self,
        tab: AgentsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_agents_tab == tab {
            return;
        }
        self.settings_agents_tab = tab;
        if tab.provider().is_some() {
            self.extras.title_harness = tab.id().to_owned();
            self.sync_title_picker(window, cx);
            self.load_title_models(false, cx);
        } else {
            self.sync_title_picker(window, cx);
        }
        window.focus(&self.focus);
        cx.notify();
    }

    fn render_access_control(
        &self,
        provider: Provider,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let selected = self.settings.default_access(&provider);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                self.segmented(
                    id,
                    Permission::choices(&provider)
                        .iter()
                        .copied()
                        .map(|access| (access, access.label().to_owned()))
                        .collect(),
                    selected,
                    move |this, access, _, cx| {
                        this.settings.set_default_access(&provider, access);
                        this.save_settings(cx);
                    },
                    cx,
                ),
            )
            .child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(if selected == Permission::FullAccess {
                        p.warning
                    } else {
                        p.muted
                    }))
                    .child(selected.description()),
            )
    }

    fn default_agent_entry(&self, cx: &mut Context<Self>) -> Entry {
        Entry::new(
            SettingsSection::Providers,
            "default-agent",
            "Default provider",
            "Provider for new sessions. Press a in Normal mode to switch.",
            "provider agent claude codex antigravity agy new session",
            Layout::Row,
            self.segmented(
                "default-agent",
                vec![
                    (Provider::Claude, "Claude".into()),
                    (Provider::Codex, "Codex".into()),
                    (Provider::Antigravity, "Antigravity".into()),
                ],
                self.default_provider(),
                |this, provider, _, cx| {
                    this.settings.choose_default_provider(provider);
                    this.save_settings(cx);
                },
                cx,
            ),
        )
    }

    fn agent_setup_entry(&self, cx: &mut Context<Self>) -> Entry {
        Entry::new(
            SettingsSection::Providers,
            "agent-setup",
            "Provider setup",
            "Install the provider CLIs on your workspace host and sign in to them.",
            "install claude codex providers agents login connect",
            Layout::Row,
            self.quiet_button("settings-setup", "Set up", IconName::ArrowRight, true)
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_feature(Screen::Setup, window, cx)),
                ),
        )
    }

    fn child_access_entry(&self, cx: &mut Context<Self>) -> Entry {
        let (switch, notice) = self.child_access_parts(cx);
        Entry::new(
            SettingsSection::Providers,
            "child-access",
            "Child sessions start with full access",
            "Sessions started by your agents (via the spawn skill or tools) skip provider approval prompts. Workspacer's approval gate and existing sessions are unchanged.",
            "child subagent spawn worker full access bypass permissions yolo approvals prompts",
            Layout::RowWithFooter(notice.into_any_element()),
            switch,
        )
    }

    fn job_access_entry(&self, cx: &mut Context<Self>) -> Entry {
        let (switch, notice) = self.job_access_parts(cx);
        Entry::new(
            SettingsSection::Providers,
            "job-access",
            "Jobs start sessions with full access",
            "Sessions launched by scheduled jobs skip provider approval prompts, overriding each job's own permission mode from the next run.",
            "jobs scheduled cron trigger spawn full access bypass permissions yolo approvals prompts",
            Layout::RowWithFooter(notice.into_any_element()),
            switch,
        )
    }

    /// Full access for a Fleet Manager and its workers. Nothing starts a
    /// Fleet Manager any more, so it is shown only where an earlier version
    /// left it on, to be turned off.
    fn fleet_access_entry(&self, cx: &mut Context<Self>) -> Option<Entry> {
        if self.hub_bool(|s| s.fleet_full_access) != Some(true) {
            return None;
        }
        let (switch, note) = self.fleet_access_parts(cx);
        Some(Entry::new(
            SettingsSection::Providers,
            "fleet-access",
            "Fleet workers start with full access",
            "Left on by an earlier version. Workers of a Fleet Manager skip provider approval prompts, regardless of the child-session setting. This row goes once it is off.",
            "fleet manager worker dispatch full access bypass permissions yolo approvals prompts",
            match note {
                Some(note) => Layout::RowWithFooter(note.into_any_element()),
                None => Layout::Row,
            },
            switch,
        ))
    }

    /// The memory agents share, and the notes in it.
    fn project_memory_entries(&self, cx: &mut Context<Self>) -> Vec<Entry> {
        vec![
            Entry::new(
                SettingsSection::Providers,
                "shared-memory",
                "Share notes between agents",
                "New Claude and Codex sessions save what they learn about you and about a project where the next one finds it, whichever provider it runs on. Notes about you are read in every project. While this is on, those sessions do not use Claude's or Codex's own memory; what is already in it stays there. Not in terminals.",
                "memory memories notes remember shared provider claude codex project learn preferences",
                Layout::Row,
                self.render_shared_memory(cx),
            ),
            Entry::new(
                SettingsSection::Providers,
                "project-notes",
                "Saved notes",
                "What agents have saved about you and about each project. New sessions start with the newest. A note that looks like it holds a password or key is refused.",
                "memory memories notes remember shared delete forget project",
                Layout::Block,
                self.render_project_notes(cx),
            ),
        ]
    }

    fn external_mcp_entry(&self, cx: &mut Context<Self>) -> Entry {
        let (switch, notice) = self.external_mcp_parts(cx);
        Entry::new(
            SettingsSection::Providers,
            "external-mcp",
            "Skip external MCP servers",
            "New Claude sessions ignore MCP servers from .mcp.json and Claude project/user settings, loading only workspacer and MCP library servers.",
            "mcp servers failed disable ignore skip strict .mcp.json external tools claude",
            Layout::RowWithFooter(notice.into_any_element()),
            switch,
        )
    }

    /// A harness tab's binary path and version/update entries.
    fn binary_entries(&self, provider: Provider, cx: &mut Context<Self>) -> Vec<Entry> {
        use SettingsSection as S;
        let (id, path_id, update_id, path_desc) = match provider {
            Provider::Claude => (
                "claude",
                "claude-binary-path",
                "claude-update",
                "Where the `claude` CLI is installed, if auto-detection misses it. Every Claude session the hub starts uses it. (Hub setting)",
            ),
            Provider::Codex => (
                "codex",
                "codex-binary-path",
                "codex-update",
                "Where the `codex` CLI is installed, if auto-detection misses it. Every Codex session the hub starts uses it. (Hub setting)",
            ),
            Provider::Antigravity => (
                "antigravity",
                "antigravity-binary-path",
                "antigravity-update",
                "Where the `agy` CLI is installed, if auto-detection misses it. Every Antigravity session the hub starts uses it. (Hub setting)",
            ),
            _ => return Vec::new(),
        };
        vec![
            Entry::new(
                S::Providers,
                path_id,
                "Binary path",
                path_desc,
                "binary path executable location which cli override custom install detect auto not found claude codex antigravity agy",
                Layout::Block,
                self.render_binary_path(id, cx),
            ),
            Entry::new(
                S::Providers,
                update_id,
                "Version & updates",
                "Runs this install's own updater when you click Update; never on its own.",
                "update upgrade version latest npm brew homebrew install cli claude codex antigravity agy",
                Layout::RowWithFooter(
                    self.render_provider_cli_update_status(id, cx)
                        .into_any_element(),
                ),
                self.render_provider_cli_update_button(id, cx),
            ),
        ]
    }

    /// Flat list of every Agents preference used only during Settings search
    /// so entries from every tab remain discoverable and counted in the rail.
    fn launch_profiles_entry(&self, cx: &mut Context<Self>) -> Entry {
        Entry::new(
            SettingsSection::Providers,
            "launch-profiles",
            "Claude launch profiles",
            "Options new Claude sessions start with: Code Mode and other experimental switches, a fallback model, extra directories, tool rules, environment variables, settings and any other CLI flag. New sessions use the default profile.",
            "launch profile profiles claude code mode experimental repl agent teams flags arguments args cli env environment variables settings fallback model add-dir allowed disallowed tools system prompt chrome safe mode debug config dir",
            Layout::Block,
            self.render_launch_profiles(cx),
        )
    }

    /// A switch for each kind of alert, and the muted sessions.
    fn render_alert_events(&self, cx: &mut Context<Self>) -> Div {
        let on = self.settings.notifications;
        let row = |label: SharedString, control: AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(div().min_w_0().truncate().child(label))
                .child(control)
        };
        let kinds = AlertKind::ALL.into_iter().enumerate().map(|(at, kind)| {
            let switch = Switch::new(("alert-kind", at))
                .checked(on && !self.settings.alerts_off.contains(&kind))
                .disabled(!on)
                .tooltip(kind.label())
                .on_click(cx.listener(move |this, checked, _, cx| {
                    if *checked {
                        this.settings.alerts_off.remove(&kind);
                    } else {
                        this.settings.alerts_off.insert(kind);
                    }
                    this.save_settings(cx);
                }));
            let switch = div()
                .debug_selector(move || format!("alert-kind-{at}"))
                .child(switch);
            row(kind.label().into(), switch.into_any_element())
        });
        let muted = self.view.sessions.roster.iter();
        let muted = muted.filter(|s| self.muted(s.id.as_str())).map(|s| {
            let id = s.id.to_string();
            let named = format!("unmute-{id}");
            let unmute = self
                .button(SharedString::from(named.clone()), "Unmute", true)
                .debug_selector(move || named)
                .on_click(cx.listener(move |this, _, _, cx| this.set_muted(&id, false, cx)));
            let label = format!("Muted: {}", self.session_title(s));
            row(label.into(), unmute.into_any_element())
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(scale::BODY))
            .children(kinds)
            .children(muted)
    }

    /// How long chats are kept and their backups, once the hub has said how
    /// it stands: an older one has no such settings.
    fn saved_chats_entries(&self, cx: &mut Context<Self>) -> Vec<Entry> {
        use crate::ui::shell::saved_chats::Row;
        const ROWS: [(Row, &str, &str, &str, &str); 6] = [
            (
                Row::Status,
                "saved-chats",
                "On this hub",
                "Every chat is saved on the hub's computer. These settings are this hub's own: linked machines keep theirs.",
                "saved chats database how many status history storage linked machines",
            ),
            (
                Row::Keep,
                "keep-chats",
                "Keep chats",
                "Chats stay forever unless you choose a number of days here. Age counts from the last time a chat was used. Open, running, resting and pinned chats, and those with unsent messages on the hub's computer, are never deleted.",
                "keep chats retention expire expiry delete old conversations forever days history",
            ),
            (
                Row::ToolOutput,
                "keep-tool-output",
                "Keep tool output",
                "90 days is the starting value. After that, results, command output and long inputs are removed from a chat. Everything said, tool names, diffs, plans and boards stay. This never deletes a chat: those stay forever unless you choose a number of days above.",
                "keep tool output results command retention trim disk space days forever 90",
            ),
            (
                Row::Expiry,
                "chat-expiry",
                "When a chat expires",
                "Applies once Keep chats has a number of days. The backup folder is on the hub's computer. Nothing is deleted if the backup can't be written and checked.",
                "expire delete back up backup first folder retention chats",
            ),
            (
                Row::Backup,
                "back-up-chats",
                "Back up now",
                "Writes the chats of every provider into one file, in a folder on the hub's computer. Saved notes and your assistant's memory go into a second file there.",
                "backup back up export save chats copy file folder notes memory assistant",
            ),
            (
                Row::Import,
                "import-chats",
                "Import a backup",
                "Adds the chats of a backup that are not here yet, or its notes if you choose the file with the notes. The file must be on the hub's computer.",
                "import restore backup chats merge file",
            ),
        ];
        ROWS.into_iter()
            .filter(|(row, ..)| self.saved_chats_shows(*row))
            .map(|(row, id, title, description, keywords)| {
                Entry::new(
                    SettingsSection::Background,
                    id,
                    title,
                    description,
                    keywords,
                    Layout::Block,
                    self.render_saved_chats(row, cx),
                )
            })
            .collect()
    }

    fn acp_agents_entry(&self, cx: &mut Context<Self>) -> Entry {
        Entry::new(
            SettingsSection::Providers,
            "acp-agents",
            "Your own agents",
            "Any coding agent that speaks the Agent Client Protocol (ACP). Each one shows in the model menu of a new session.",
            "acp agent client protocol gemini custom own add remove command arguments environment env test acp.agents",
            Layout::Block,
            self.render_acp_agents(cx),
        )
    }

    fn agents_search_entries(&self, cx: &mut Context<Self>) -> Vec<Entry> {
        use SettingsSection as S;
        let mut entries = vec![self.default_agent_entry(cx), self.agent_setup_entry(cx)];
        entries.push(self.launch_profiles_entry(cx));
        entries.push(self.acp_agents_entry(cx));
        for (provider, title, description, id) in [
            (
                Provider::Claude,
                "Claude access mode",
                "Default permission mode for new Claude sessions. Override per session.",
                "claude-access",
            ),
            (
                Provider::Codex,
                "Codex access mode",
                "Default permission mode for new Codex sessions. Override per session.",
                "codex-access",
            ),
            (
                Provider::Antigravity,
                "Antigravity access mode",
                "Default permission mode for new Antigravity sessions. Override per session.",
                "antigravity-access",
            ),
        ] {
            entries.push(Entry::new(
                S::Providers,
                id,
                title,
                description,
                "permission approval access bypass full yolo ask auto plan read only own folder workspace sandbox claude codex antigravity agy",
                Layout::Block,
                self.render_access_control(provider, id, cx),
            ));
        }
        entries.push(Entry::new(
            S::Providers,
            "auto-title",
            "Name sessions automatically",
            "After a session's first answer, the hub names it from what you asked. Names you type are never replaced.",
            "title name rename automatic auto session label haiku",
            Layout::Row,
            self.render_titles_switch(cx),
        ));
        entries.push(Entry::new(
            S::Providers,
            "title-model",
            "Title model",
            "Which provider and model write automatic session titles. Keep it cheap: a title is a few words.",
            "title name automatic provider model haiku mini cheap claude codex antigravity",
            Layout::Block,
            self.render_title_model(cx),
        ));
        for provider in [Provider::Claude, Provider::Codex, Provider::Antigravity] {
            entries.extend(self.binary_entries(provider, cx));
        }
        entries.push(self.child_access_entry(cx));
        entries.push(self.job_access_entry(cx));
        entries.push(self.external_mcp_entry(cx));
        entries.extend(self.project_memory_entries(cx));
        entries.extend(self.fleet_access_entry(cx));
        entries.push(Entry::new(
            S::Providers,
            "manager-provider",
            "Assistant provider",
            "What Juno starts on. An installed agent takes over from Claude where Claude Code is missing. Automatic titles and Diagnose use the same provider, unless they have their own; a custom agent only runs Juno.",
            "assistant juno lookout provider claude codex antigravity copilot opencode pi acp custom agent harness",
            Layout::Block,
            self.render_manager_provider(cx),
        ));
        entries.push(Entry::new(
            S::Providers,
            "diagnose",
            "Diagnose errors",
            "Sends a masked view of an error or task log to one disposable turn with no tools. When Workspacer is at fault, you can open a pre-filled GitHub issue.",
            "diagnose diagnosis error explain debug troubleshoot ai model harness sonnet haiku opus claude codex issue bug report github",
            Layout::Block,
            self.render_diagnose_settings(cx),
        ));
        entries
    }

    /// A category's entries as titled cards, in the order `groups` gives.
    /// `prefix` names the category too, for search results.
    fn settings_groups(
        &self,
        section: SettingsSection,
        mut entries: Vec<Entry>,
        prefix: bool,
    ) -> Vec<Div> {
        let title = |heading: &str| match (prefix, heading) {
            (false, heading) => heading.to_owned(),
            (true, "") => section.label().to_uppercase(),
            (true, heading) => format!("{} · {heading}", section.label().to_uppercase()),
        };
        let mut cards = Vec::new();
        for group in section.groups() {
            let rows: Vec<Entry> = group
                .ids
                .iter()
                .filter_map(|id| {
                    let ix = entries.iter().position(|e| e.id == *id)?;
                    Some(entries.remove(ix))
                })
                .collect();
            if !rows.is_empty() {
                cards.push(self.settings_group(title(group.heading), group.scope, rows));
            }
        }
        if !entries.is_empty() {
            let heading = if prefix { "" } else { "OTHER" };
            cards.push(self.settings_group(title(heading), None, entries));
        }
        cards
    }

    /// Entries no group of their category lists.
    #[cfg(test)]
    pub(in crate::ui) fn ungrouped_settings(&self, cx: &mut Context<Self>) -> Vec<&'static str> {
        self.settings_entries(false, cx)
            .iter()
            .filter(|e| !e.section.groups().iter().any(|g| g.ids.contains(&e.id)))
            .map(|e| e.id)
            .collect()
    }

    fn settings_group(
        &self,
        heading: impl Into<SharedString>,
        scope: Option<&'static str>,
        entries: Vec<Entry>,
    ) -> Div {
        let p = self.palette();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_1()
                    .child(overline(heading, p))
                    .when_some(scope, |d, scope| {
                        d.child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(scope),
                        )
                    }),
            )
            .child(self.settings_card(entries))
    }

    fn render_agents_tab_bar(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        div().debug_selector(|| "agents-tabs".into()).flex().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .p(px(3.))
                .rounded(px(radius::SEGMENTED_GROUP))
                .bg(rgb(p.base))
                .border_1()
                .border_color(rgb(p.border))
                .children(AgentsTab::ALL.into_iter().enumerate().map(|(ix, tab)| {
                    let active = self.settings_agents_tab == tab;
                    let is_default = tab.provider().as_ref() == Some(&self.default_provider());
                    let icon = match tab.provider() {
                        Some(provider) => chrome::provider_glyph(&provider, icon_size::LG, p),
                        None => Icon::new(IconName::Settings2)
                            .size(px(icon_size::MD))
                            .text_color(rgb(if active { p.accent } else { p.muted }))
                            .into_any_element(),
                    };
                    chrome::interactive_control(div().id(("agents-tab", ix)), p, true)
                        .debug_selector(move || format!("agents-tab-{}", tab.id()))
                        .h(px(control::HEIGHT))
                        .px_3()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(scale::BODY))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(rgb(if active { p.text } else { p.muted }))
                        .when(active, |d| d.bg(rgb(p.selected)))
                        .hover_text_style(move |s| s.text_color(rgb(p.text)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_agents_tab(tab, window, cx);
                        }))
                        .child(icon)
                        .child(tab.label())
                        .when(is_default, |d| {
                            d.child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(chrome::tonal(p, alpha::SUBTLE))
                                    .text_size(px(scale::OVERLINE))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.accent))
                                    .child("Default"),
                            )
                        })
                })),
        )
    }

    fn render_harness_header(
        &self,
        tab: AgentsTab,
        provider: Provider,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let is_default = self.default_provider() == provider;
        let id = tab.id();
        chrome::card(p)
            .debug_selector(move || format!("agents-harness-header-{id}"))
            .px_4()
            .py_3()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .child(chrome::provider_mark(&provider, 36., p))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(scale::HEADING))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(tab.label()),
                            )
                            .child(
                                div()
                                    .text_size(px(scale::META))
                                    .text_color(rgb(p.muted))
                                    .child(tab.subtitle()),
                            ),
                    ),
            )
            .child(if is_default {
                div()
                    .debug_selector(move || format!("agents-default-badge-{id}"))
                    .flex_shrink_0()
                    .px_3()
                    .py_1()
                    .rounded_full()
                    .bg(chrome::tonal(p, alpha::SUBTLE))
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(scale::META))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.accent))
                    .child(
                        Icon::new(IconName::Check)
                            .size(px(icon_size::SM))
                            .text_color(rgb(p.accent)),
                    )
                    .child("Default provider")
                    .into_any_element()
            } else {
                self.button(
                    SharedString::from(format!("set-default-{id}")),
                    "Set as default",
                    true,
                )
                .debug_selector(move || format!("set-default-{id}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings.choose_default_provider(provider.clone());
                    this.save_settings(cx);
                    cx.notify();
                }))
                .into_any_element()
            })
    }

    fn render_agents_section(&self, cx: &mut Context<Self>) -> Div {
        use SettingsSection as S;
        let tab = self.settings_agents_tab;
        let mut body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.render_agents_tab_bar(cx));
        match tab {
            AgentsTab::General => {
                body = body
                    .child(self.settings_group(
                        "DEFAULTS",
                        Some("This device"),
                        vec![self.default_agent_entry(cx), self.agent_setup_entry(cx)],
                    ))
                    .child(self.settings_group(
                        "MORE AGENTS",
                        HUB_OWNER,
                        vec![self.acp_agents_entry(cx)],
                    ))
                    .child(self.settings_group(
                        "SESSION NAMING & DIAGNOSTICS",
                        Some("Hub settings"),
                        vec![
                            Entry::new(
                                S::Providers,
                                "auto-title",
                                "Name sessions automatically",
                                "After a session's first answer, the hub names it from what you asked. Names you type are never replaced.",
                                "title name rename automatic auto session label haiku",
                                Layout::Row,
                                self.render_titles_switch(cx),
                            ),
                            Entry::new(
                                S::Providers,
                                "title-model",
                                "Title provider",
                                "Which provider writes automatic session names. Pick each provider's model in its tab above.",
                                "title name automatic provider model haiku mini cheap claude codex antigravity",
                                Layout::Block,
                                self.render_general_title_harness(cx),
                            ),
                            Entry::new(
                                S::Providers,
                                "diagnose",
                                "Diagnose errors",
                                "Sends a masked view of an error or task log to one disposable turn with no tools. When Workspacer is at fault, you can open a pre-filled GitHub issue.",
                                "diagnose diagnosis error explain debug troubleshoot ai model harness sonnet haiku opus claude codex issue bug report github",
                                Layout::Block,
                                self.render_diagnose_provider(cx),
                            ),
                        ],
                    ))
                    .child(self.settings_group(
                        "SHARED MEMORY",
                        Some("Hub settings"),
                        self.project_memory_entries(cx),
                    ))
                    .child(self.settings_group(
                        "ASSISTANT & AUTOMATION",
                        Some("Hub settings"),
                        [
                            Some(self.child_access_entry(cx)),
                            Some(self.job_access_entry(cx)),
                            self.fleet_access_entry(cx),
                            Some(Entry::new(
                                S::Providers,
                                "manager-provider",
                                "Assistant provider",
                                "What Juno starts on. An installed agent takes over from Claude where Claude Code is missing. Automatic titles and Diagnose use the same provider, unless they have their own; a custom agent only runs Juno.",
                                "assistant juno lookout provider claude codex antigravity copilot opencode pi acp custom agent harness",
                                Layout::Block,
                                self.render_manager_provider(cx),
                            )),
                        ]
                        .into_iter()
                        .flatten()
                        .collect(),
                    ));
            }
            AgentsTab::Claude | AgentsTab::Codex | AgentsTab::Antigravity => {
                let provider = tab.provider().unwrap();
                let (access_id, title_id, access_desc, title_desc) = match tab {
                    AgentsTab::Claude => (
                        "claude-access",
                        "claude-title-model",
                        "Default permission mode for new Claude sessions. Override per session when launching. (This device)",
                        "Claude model used when naming sessions automatically. Keep it cheap — a title is a few words. (Hub setting)",
                    ),
                    AgentsTab::Codex => (
                        "codex-access",
                        "codex-title-model",
                        "Default permission mode for new Codex sessions. Override per session when launching. (This device)",
                        "Codex model used when naming sessions automatically. Keep it cheap — a title is a few words. (Hub setting)",
                    ),
                    AgentsTab::Antigravity => (
                        "antigravity-access",
                        "antigravity-title-model",
                        "Default permission mode for new Antigravity sessions. Override per session when launching. (This device)",
                        "Antigravity model used when naming sessions automatically. Keep it cheap — a title is a few words. (Hub setting)",
                    ),
                    AgentsTab::General => unreachable!(),
                };
                body = body
                    .child(self.render_harness_header(tab, provider.clone(), cx))
                    .child(self.settings_group(
                        "SESSIONS",
                        None,
                        vec![
                            Entry::new(
                                S::Providers,
                                access_id,
                                "Default access mode",
                                access_desc,
                                "permission approval access bypass full yolo ask auto plan read only own folder workspace sandbox",
                                Layout::Block,
                                self.render_access_control(provider.clone(), access_id, cx),
                            ),
                            Entry::new(
                                S::Providers,
                                title_id,
                                "Title model",
                                title_desc,
                                "title name automatic provider model haiku mini cheap",
                                Layout::Block,
                                self.render_harness_title_model(tab.id()),
                            ),
                        ],
                    ))
                    .child(self.settings_group(
                        "BINARY",
                        Some("Hub settings"),
                        self.binary_entries(provider, cx),
                    ));
                if tab == AgentsTab::Claude {
                    body = body.child(self.settings_group(
                        "LAUNCH PROFILES",
                        Some("Hub settings"),
                        vec![self.launch_profiles_entry(cx)],
                    ));
                    body = body.child(self.settings_group(
                        "CLAUDE OPTIONS",
                        Some("Hub settings"),
                        vec![
                            self.external_mcp_entry(cx),
                            Entry::new(
                                S::Providers,
                                "diagnose-claude-model",
                                "Diagnose model",
                                "Claude model used when Diagnose explains an error.",
                                "diagnose diagnosis error model sonnet haiku opus claude",
                                Layout::Block,
                                self.render_diagnose_claude_model(cx),
                            ),
                        ],
                    ));
                }
            }
        }
        body
    }

    fn render_entry(&self, entry: Entry, first: bool) -> Div {
        let p = self.palette();
        let id = entry.id;
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(scale::LABEL))
                    .font_weight(FontWeight::MEDIUM)
                    .child(entry.title),
            )
            .child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(entry.description),
            );
        div()
            .debug_selector(move || format!("setting-{id}"))
            .px_4()
            .py_3()
            .when(!first, |d| d.border_t_1().border_color(rgb(p.border)))
            .map(|d| match entry.layout {
                // A control too wide to leave the words a readable measure
                // drops below them.
                Layout::Row => d
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_4()
                    .gap_y_3()
                    .child(text.min_w(px(180.)))
                    .child(entry.control),
                Layout::RowWithFooter(footer) => d
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(text)
                            .child(entry.control),
                    )
                    .child(footer),
                Layout::Block => d.flex().flex_col().gap_3().child(text).child(entry.control),
            })
    }

    fn settings_card(&self, entries: Vec<Entry>) -> Div {
        let p = self.palette();
        div()
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .overflow_hidden()
            .children(
                entries
                    .into_iter()
                    .enumerate()
                    .map(|(ix, e)| self.render_entry(e, ix == 0)),
            )
    }

    pub(in crate::ui) fn render_settings(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let short = window.viewport_size().height < px(620.);
        // Beside a wide sidebar the category rail shrinks to icons, so the
        // preferences themselves keep a readable measure.
        let viewport = unzoom(window.viewport_size().width);
        let sidebar = if self.sidebar_collapsed {
            56.
        } else {
            wks_native::shell::navigation::sidebar_width(self.settings.sidebar_width, viewport)
        };
        let tight = viewport - sidebar < 820.;
        let query = self.settings_search.read(cx).value().trim().to_owned();
        let searching = !query.is_empty();
        let entries = self.settings_entries(searching, cx);
        let counts: Vec<usize> = SettingsSection::ALL
            .iter()
            .map(|section| {
                entries
                    .iter()
                    .filter(|e| e.section == *section && e.matches(&query))
                    .count()
            })
            .collect();
        let rail = div()
            .debug_selector(|| "settings-rail".into())
            .w(px(if tight { 40. } else { 200. }))
            .flex_shrink_0()
            .id("settings-rail")
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .pb_4()
            .children(
                SettingsSection::ALL
                    .into_iter()
                    .zip(counts.iter().copied())
                    .flat_map(|(section, count)| {
                        let heading = section.rail_heading().and_then(|heading| {
                            let first = section == SettingsSection::ALL[0];
                            if tight || short || heading.is_empty() {
                                // No room for words: a rule still parts the groups.
                                (!first).then(|| {
                                    div()
                                        .flex_shrink_0()
                                        .my(px(if short { 1. } else { 6. }))
                                        .mx(px(if tight { 8. } else { 12. }))
                                        .h(px(1.))
                                        .bg(rgb(p.border))
                                })
                            } else {
                                Some(
                                    overline(heading, p)
                                        .flex_shrink_0()
                                        .px_3()
                                        .pb_1()
                                        .when(!first, |d| d.pt_3()),
                                )
                            }
                        });
                        let active = !searching && self.settings_section == section;
                        let dimmed = searching && count == 0;
                        let label = section.label();
                        let row = chrome::interactive_control(div().id(section.label()), p, true)
                            .debug_selector(move || format!("settings-nav-{}", section.label()))
                            .flex_shrink_0()
                            .h(px(if short { 30. } else { 34. }))
                            .map(|d| if tight { d.justify_center() } else { d.px_3() })
                            .when(tight, |d| {
                                d.tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(label).build(window, cx)
                                })
                            })
                            .rounded(px(p.control_radius))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(scale::BODY))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(rgb(if active {
                                p.text
                            } else if dimmed {
                                p.disabled
                            } else {
                                p.muted
                            }))
                            .when(active, |d| d.bg(rgb(p.selected)))
                            .hover(move |s| s.bg(rgb(p.selected)).text_color(rgb(p.text)))
                            .child(
                                Icon::new(section.icon())
                                    .size(px(icon_size::LG))
                                    .text_color(rgb(if active {
                                        p.accent
                                    } else if dimmed {
                                        p.disabled
                                    } else {
                                        p.muted
                                    })),
                            )
                            .when(!tight, |d| d.child(div().flex_1().child(section.label())))
                            .when(!tight && searching && count > 0, |d| {
                                d.child(
                                    div()
                                        .px(px(6.))
                                        .rounded_full()
                                        .bg(gpui::Hsla::from(rgb(p.accent)).opacity(0.15))
                                        .text_size(px(scale::CAPTION))
                                        .text_color(rgb(p.accent))
                                        .child(count.to_string()),
                                )
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.enter_settings_section(section, cx);
                                this.settings_search
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                // Keep Normal-mode keys (j / k, /) live after a click.
                                window.focus(&this.focus);
                                cx.notify();
                            }));
                        heading
                            .map(IntoElement::into_any_element)
                            .into_iter()
                            .chain([row.into_any_element()])
                    }),
            );
        let search = div()
            .debug_selector(|| "settings-search".into())
            .h(px(40.))
            .px_3()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .flex()
            .items_center()
            .gap_2()
            .child(
                Icon::new(IconName::Search)
                    .size(px(icon_size::LG))
                    .text_color(rgb(p.muted)),
            )
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.settings_search).appearance(false)),
            )
            .child(keycap("/", p));
        let mut content = div().w_full().flex().flex_col().gap_4();
        if searching {
            let mut any = false;
            let mut entries = entries;
            for section in SettingsSection::ALL {
                let (hits, rest): (Vec<Entry>, Vec<Entry>) = entries
                    .into_iter()
                    .partition(|e| e.section == section && e.matches(&query));
                entries = rest;
                if hits.is_empty() {
                    continue;
                }
                any = true;
                content = content.children(self.settings_groups(section, hits, true));
            }
            if !any {
                content = content.child(
                    div()
                        .debug_selector(|| "settings-no-results".into())
                        .py_10()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(IconName::Search)
                                .size(px(icon_size::HERO))
                                .text_color(rgb(p.disabled)),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!("No settings match “{query}”")),
                        )
                        .child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child("Try a broader word, like “font”, “theme” or “keys”."),
                        ),
                );
            }
        } else {
            let section = self.settings_section;
            content = content
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(scale::SUBTITLE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(section.label()),
                        )
                        .child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(section.description()),
                        ),
                )
                .map(|d| {
                    if section == SettingsSection::Providers {
                        d.child(self.render_agents_section(cx))
                    } else {
                        let entries = entries
                            .into_iter()
                            .filter(|e| e.section == section)
                            .collect();
                        d.children(self.settings_groups(section, entries, false))
                    }
                });
        }
        let title = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(overline("MAKE IT YOURS", p))
            .child(
                div()
                    .debug_selector(|| "page-title".into())
                    .text_size(px(if short {
                        chrome::scale::TITLE_SHORT
                    } else {
                        chrome::scale::TITLE
                    }))
                    .font_weight(FontWeight::BOLD)
                    .child("Settings"),
            );
        let header = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_5()
            .map(|d| {
                if tight {
                    d.child(title).child(search)
                } else {
                    d.child(
                        div()
                            .flex()
                            .items_end()
                            .gap_4()
                            .child(title.w(px(200.)))
                            .child(div().flex_1().min_w_0().child(search)),
                    )
                }
            })
            .when(!self.settings_error.is_empty(), |d| {
                d.child(chrome::notice_line(
                    self.settings_error.clone(),
                    chrome::Tone::Error,
                    p,
                ))
            })
            .when(!self.extras.notice.is_empty(), |d| {
                let tone = chrome::notice_tone(&self.extras.notice);
                d.child(
                    chrome::notice_line(self.extras.notice.clone(), tone, p)
                        .debug_selector(|| "settings-notice".into()),
                )
            });
        // Each page scrolls on its own id, so opening one starts at its top.
        let page: SharedString = if searching {
            "settings-results".into()
        } else if self.settings_section == SettingsSection::Providers {
            format!("settings-Providers-{}", self.settings_agents_tab.id()).into()
        } else {
            format!("settings-{}", self.settings_section.label()).into()
        };
        self.page_fixed(
            "settings-view",
            920.,
            short,
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap_5()
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .gap(px(if tight { 12. } else { 16. }))
                        .child(rail)
                        .child(
                            div()
                                .id(page)
                                .debug_selector(|| "settings-page".into())
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .overflow_y_scroll()
                                .child(content.pb(px(if short { 16. } else { 32. }))),
                        ),
                ),
        )
    }

    /// j / k in Normal mode step through categories.
    pub(in crate::ui) fn step_settings_section(&mut self, step: isize, cx: &mut Context<Self>) {
        let all = SettingsSection::ALL;
        let ix = all
            .iter()
            .position(|s| *s == self.settings_section)
            .unwrap_or(0) as isize;
        self.enter_settings_section(all[(ix + step).rem_euclid(all.len() as isize) as usize], cx);
        cx.notify();
    }

    /// Remote reads live Tailscale state and the phone-notification devices
    /// each time it is opened.
    pub(in crate::ui) fn enter_settings_section(
        &mut self,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) {
        if section == SettingsSection::Remote && self.settings_section != section {
            self.remote.drives_full_access = false;
            self.refresh_remote(cx);
            self.refresh_peer_config(cx);
            self.refresh_push_devices(cx);
        }
        if self.settings_section != section {
            self.drop_saved_chats_question();
        }
        self.settings_section = section;
    }
}

#[cfg(test)]
mod tests {
    use super::settings_match;

    #[test]
    fn every_term_must_match_some_field() {
        let fields = [
            "Code font",
            "Used for code, commands and paths.",
            "monospace",
        ];
        assert!(settings_match("", &fields));
        assert!(settings_match("FONT", &fields));
        assert!(settings_match("mono font", &fields));
        assert!(!settings_match("mono theme", &fields));
        assert!(settings_match("  paths  ", &fields));
    }
}
