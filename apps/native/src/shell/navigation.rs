//! Client-local settings and exact-path project grouping. No hub mutations.
use crate::{
    kernel::{CodexAccess, ProjectPath, Provider},
    launch::LaunchProvider,
    sessions::session::Session,
    shell::appearance::preference_path,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// How the main window lays itself out. Auto follows the window's shape, so
/// a window on a portrait monitor (or any tall window) gets the tall layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowLayout {
    #[default]
    Auto,
    Landscape,
    Portrait,
}
impl WindowLayout {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Landscape, Self::Portrait];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Landscape => "Wide",
            Self::Portrait => "Tall",
        }
    }
    /// The tall layout for a window of this size: Auto picks it once the
    /// window is clearly taller than it is wide.
    pub fn portrait(self, width: f32, height: f32) -> bool {
        match self {
            Self::Auto => height > width * 1.15,
            Self::Landscape => false,
            Self::Portrait => true,
        }
    }
}

/// How the sidebar presents sessions. Status is a live board of what each
/// session is doing; Triage adds the user's own pins and Later/Done marks
/// (hub-shared state, `sessionTriage`). The choice is the hub's too (`sidebar`);
/// this device keeps a copy for while it is offline and for older hubs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarView {
    #[default]
    Status,
    Triage,
}
/// Any value but `"triage"` reads as Status, so a value this build does not
/// know never fails loading the whole settings file.
impl<'de> Deserialize<'de> for SidebarView {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("triage") => Self::Triage,
            _ => Self::Status,
        })
    }
}
impl SidebarView {
    pub const ALL: [Self; 2] = [Self::Status, Self::Triage];
    pub fn label(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Triage => "Triage",
        }
    }
}

/// The tall layout's share of the window given to a panel docked below the
/// conversation (file viewer, background tasks).
pub const PORTRAIT_DOCK_SHARE: f32 = 0.45;
pub fn portrait_dock_share(share: f32) -> f32 {
    if share.is_finite() {
        share.clamp(0.2, 0.75)
    } else {
        PORTRAIT_DOCK_SHARE
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Device-local typography; empty families select the platform default.
    pub interface_font: String,
    pub code_font: String,
    pub text_size: u8,
    pub twelve_hour_clock: bool,
    /// Simplified chat: a turn's work is one closed line in the chat. The
    /// hub's `ui.simpleChat` as last read, or this device's own where the hub
    /// has none or may not be written. On unless switched off. Its older keys
    /// (`simple_chat`, `merge_turn_tools`) are not read: every save wrote
    /// them, so an "off" there does not say that anyone chose it.
    pub simplified_chat: bool,
    /// Chats side by side (`shell::splits`). Not offered in Settings while
    /// it is being built, nor written while off: an "off" in the file is to
    /// mean that someone chose it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub side_by_side: bool,
    /// Interface size in percent, on top of the OS display scale.
    pub interface_scale: u16,
    pub sidebar_width: f32,
    /// Wide or tall layout, or follow the window's shape.
    pub window_layout: WindowLayout,
    /// Share of a tall window's height for the panel docked below the chat.
    pub portrait_dock_share: f32,
    /// Status board or Triage list.
    pub sidebar_view: SidebarView,
    /// The Triage view's one-time "move week-old idle sessions to Done"
    /// offer was answered (moved, or Not now): it is not offered again. The
    /// hub shares the answer (`sidebar`).
    pub first_tidy_decided: bool,
    pub vim_navigation: bool,
    /// Composer submit key: Enter sends and Shift+Enter adds a line, instead
    /// of the default Ctrl/Cmd+Enter to send and Enter for a new line.
    pub enter_sends: bool,
    pub keep_running: bool,
    pub notifications: bool,
    /// Alerts switched off one kind at a time, while `notifications` is on.
    pub alerts_off: BTreeSet<crate::sessions::session::AlertKind>,
    /// Alerts play the system's notification sound.
    pub alert_sound: bool,
    /// Sessions that raise no alert on this device, by hub identity.
    pub muted: BTreeMap<String, BTreeSet<String>>,
    /// Review shows its right-hand panel (changed files, tree, commits).
    pub review_panel: bool,
    /// Chrome changes shape at once instead of on springs (the title
    /// island's reveal and notices); fades stay.
    pub reduce_motion: bool,
    /// Wide windows float the session's tools at the chat's right edge
    /// instead of revealing them in the title capsule.
    pub tool_rail: bool,
    /// Follow the system's light or dark setting: `system_light` while it is
    /// light and `system_dark` while it is dark.
    pub match_system: bool,
    pub system_light: crate::shell::appearance::Appearance,
    pub system_dark: crate::shell::appearance::Appearance,
    /// Client-local session organization, scoped by hub identity.
    pub names: BTreeMap<String, BTreeMap<String, String>>,
    pub archived: BTreeMap<String, Vec<String>>,
    /// Finished children cleared from the sidebar, by hub identity, for a hub
    /// too old to keep them itself (`sidebar`); handed over once it can.
    pub cleared_children:
        BTreeMap<String, BTreeMap<String, crate::sessions::child_agents::ClearMark>>,
    /// Legacy: sessions this device once tracked as open, by hub identity.
    /// The hub's shared open set (`sessionOpen`) replaced it; native neither
    /// reads nor changes it. It is still loaded and saved back untouched so
    /// a hub can seed its open set from it once (see
    /// `services/hub-rs/src/services/kept_sessions.rs`).
    pub kept_open: BTreeMap<String, BTreeMap<String, i64>>,
    /// The provider a new session starts with; always one native launches
    /// ([`crate::launch::LAUNCH_PROVIDERS`]).
    pub default_provider: Provider,
    /// The user picked [`Self::default_provider`] themselves. While they have
    /// not, new sessions start with a provider that is installed (see
    /// [`Self::provider_for_new`]).
    pub default_provider_chosen: bool,
    pub default_claude_access: crate::launch::Permission,
    /// Read it with [`Self::default_access`], set it with
    /// [`Self::set_default_access`]: a sandboxed level is saved beside it.
    pub default_codex_access: crate::launch::Permission,
    /// The sandboxed level new Codex sessions start at (`read-only`,
    /// `workspace`), while [`Self::default_codex_access`] says `ask`. A build
    /// without these levels skips a setting it does not know, so it starts
    /// Codex asking. A level this build does not know reads as Read only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_codex_sandbox: Option<CodexAccess>,
    pub default_antigravity_access: crate::launch::Permission,
    /// Bookmarks are scoped to the hub endpoint so remote paths do not cross hosts.
    pub projects: BTreeMap<String, Vec<String>>,
    /// Projects whose new agents start in an isolated git worktree, by hub
    /// identity: the New session form's switch, remembered per project.
    pub isolated_worktrees: BTreeMap<String, BTreeSet<String>>,
    /// The folder work on each tracker project's tickets last started in, by hub
    /// identity and project key.
    pub ticket_projects: BTreeMap<String, BTreeMap<String, String>>,
    /// The tracker project a ticket was last created in, by hub identity.
    pub ticket_create_project: BTreeMap<String, String>,
    /// "Start work" also moves the ticket to its in-progress status.
    pub ticket_start_moves: bool,
    /// Models starred in the model menu, in the order starred: the menu's
    /// Favorites tab lists them first, and Ctrl/Cmd+1…9 picks them.
    pub favorite_models: Vec<FavoriteModel>,
    /// Suggested prompts shown on this device that were used (Tab), and that
    /// were not (typed over, or gone with the next turn).
    pub suggestions_used: u64,
    pub suggestions_ignored: u64,
}

/// One starred model: the harness it runs on
/// ([`crate::launch::catalog_slot`]) and its exact ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FavoriteModel {
    pub harness: String,
    pub model: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            interface_font: "Inter".into(),
            code_font: "JetBrains Mono".into(),
            text_size: 15,
            twelve_hour_clock: false,
            simplified_chat: true,
            side_by_side: false,
            interface_scale: 100,
            sidebar_width: 304.,
            window_layout: WindowLayout::Auto,
            portrait_dock_share: PORTRAIT_DOCK_SHARE,
            sidebar_view: SidebarView::Status,
            first_tidy_decided: false,
            vim_navigation: true,
            enter_sends: false,
            keep_running: false,
            notifications: true,
            alerts_off: BTreeSet::new(),
            alert_sound: false,
            muted: BTreeMap::new(),
            review_panel: true,
            reduce_motion: false,
            tool_rail: true,
            match_system: false,
            system_light: crate::shell::appearance::Appearance::Light,
            system_dark: crate::shell::appearance::Appearance::Dark,
            names: BTreeMap::new(),
            archived: BTreeMap::new(),
            cleared_children: BTreeMap::new(),
            kept_open: BTreeMap::new(),
            default_provider: Provider::Claude,
            default_provider_chosen: false,
            default_claude_access: crate::launch::Permission::Ask,
            default_codex_access: crate::launch::Permission::Ask,
            default_codex_sandbox: None,
            default_antigravity_access: crate::launch::Permission::Ask,
            projects: BTreeMap::new(),
            isolated_worktrees: BTreeMap::new(),
            ticket_projects: BTreeMap::new(),
            ticket_create_project: BTreeMap::new(),
            ticket_start_moves: false,
            favorite_models: Vec::new(),
            suggestions_used: 0,
            suggestions_ignored: 0,
        }
    }
}
impl Settings {
    /// The provider a new session starts with: the user's choice, or while
    /// they made none, Claude unless it is known to be missing and another
    /// provider's CLI is installed. `installed` answers `None` when unknown.
    pub fn provider_for_new(&self, installed: impl Fn(&Provider) -> Option<bool>) -> Provider {
        use crate::launch::LAUNCH_PROVIDERS;
        let default = &self.default_provider;
        // Settings saved before the choice was recorded: only a pick could
        // have made it anything but Claude.
        if self.default_provider_chosen
            || *default != Provider::Claude
            || installed(default) != Some(false)
        {
            return default.clone();
        }
        LAUNCH_PROVIDERS
            .into_iter()
            .find(|provider| installed(provider) == Some(true))
            .unwrap_or_else(|| default.clone())
    }

    pub fn choose_default_provider(&mut self, provider: Provider) {
        self.default_provider = provider;
        self.default_provider_chosen = true;
    }

    pub fn is_favorite(&self, harness: &str, model: &str) -> bool {
        self.favorite_models
            .iter()
            .any(|f| f.harness == harness && f.model == model)
    }

    /// Star `model` on `harness`, or unstar it when starred. A new star goes
    /// last, so the shortcuts of the ones before it do not move. An empty ID
    /// (the provider default) is never starred.
    pub fn toggle_favorite(&mut self, harness: &str, model: &str) {
        if model.is_empty() {
            return;
        }
        let before = self.favorite_models.len();
        self.favorite_models
            .retain(|f| !(f.harness == harness && f.model == model));
        if self.favorite_models.len() == before {
            self.favorite_models.push(FavoriteModel {
                harness: harness.to_owned(),
                model: model.to_owned(),
            });
        }
    }

    /// Whether new agents in `project` on hub `scope` start in an isolated
    /// worktree.
    pub fn isolated_worktree(&self, scope: &str, project: &str) -> bool {
        self.isolated_worktrees
            .get(scope)
            .is_some_and(|projects| projects.contains(project))
    }

    /// Remember the isolated-worktree choice for `project` on hub `scope`.
    pub fn set_isolated_worktree(&mut self, scope: &str, project: &str, on: bool) {
        if on {
            self.isolated_worktrees
                .entry(scope.to_owned())
                .or_default()
                .insert(project.to_owned());
        } else if let Some(projects) = self.isolated_worktrees.get_mut(scope) {
            projects.remove(project);
            if projects.is_empty() {
                self.isolated_worktrees.remove(scope);
            }
        }
    }

    /// The folder tickets of project `key` last started in on hub `scope`.
    pub fn ticket_project(&self, scope: &str, key: &str) -> Option<&str> {
        self.ticket_projects
            .get(scope)?
            .get(key)
            .map(String::as_str)
    }

    pub fn set_ticket_project(&mut self, scope: &str, key: &str, folder: &str) {
        self.ticket_projects
            .entry(scope.to_owned())
            .or_default()
            .insert(key.to_owned(), folder.to_owned());
    }

    pub fn default_access(&self, provider: &Provider) -> crate::launch::Permission {
        use crate::launch::Permission;
        let access = match provider {
            Provider::Claude => self.default_claude_access,
            Provider::Antigravity => self.default_antigravity_access,
            // A configured ACP agent is whatever program the owner listed:
            // it starts asking, whatever another harness defaults to.
            Provider::Acp => Permission::Ask,
            Provider::Codex => match self.default_codex_sandbox {
                Some(level) if level.is_sandboxed() => level.into(),
                _ => self.default_codex_access,
            },
            _ => self.default_codex_access,
        };
        if Permission::choices(provider).contains(&access) {
            access
        } else {
            Permission::Ask
        }
    }

    /// Save the access new `provider` sessions start with.
    pub fn set_default_access(&mut self, provider: &Provider, access: crate::launch::Permission) {
        use crate::launch::Permission;
        match provider {
            Provider::Claude => self.default_claude_access = access,
            Provider::Antigravity => self.default_antigravity_access = access,
            _ => {
                self.default_codex_sandbox = access.sandboxed();
                self.default_codex_access = match self.default_codex_sandbox {
                    Some(_) => Permission::Ask,
                    None => access,
                };
            }
        }
    }

    /// The access a review of somebody else's code starts with. More than
    /// asking is asked for, never assumed; a default of less stays.
    pub fn review_access(&self, provider: &Provider) -> crate::launch::Permission {
        let default = self.default_access(provider);
        match default.sandboxed() {
            Some(_) => default,
            None => crate::launch::Permission::Ask,
        }
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        Self::load_with_problem(path).map(|(settings, _)| settings)
    }

    /// The saved settings, and what to tell the user when part of the file
    /// could not be read. Each setting is read on its own: one bad value
    /// falls back to its default and the rest stay. The file as it was is
    /// copied beside itself first, since the next change saves over it.
    /// `Err`: the file could not be read or kept, and must not be written.
    pub fn load_with_problem(path: &Path) -> anyhow::Result<(Self, Option<String>)> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let (mut settings, unread) = Self::parse(&bytes);
                let problem = if unread.is_empty() {
                    None
                } else {
                    let kept = path.with_extension("json.unreadable");
                    std::fs::copy(path, &kept)?;
                    Some(format!(
                        "Some saved settings could not be read and are back to their defaults ({}). The file as it was is kept at {}.",
                        unread.join(", "),
                        kept.display()
                    ))
                };
                settings.text_size = settings.text_size.clamp(12, 20);
                settings.sidebar_width = sidebar_width(settings.sidebar_width, 2000.);
                settings.portrait_dock_share = portrait_dock_share(settings.portrait_dock_share);
                // A provider this build cannot launch starts as Claude.
                if !settings.default_provider.launchable() {
                    settings.default_provider = Provider::Claude;
                }
                Ok((settings, problem))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((Self::default(), None)),
            Err(e) => Err(e.into()),
        }
    }

    /// The settings `bytes` holds, and the names of those it does not hold
    /// readably ("everything" when it is not a settings file at all).
    fn parse(bytes: &[u8]) -> (Self, Vec<String>) {
        if let Ok(settings) = serde_json::from_slice(bytes) {
            return (settings, vec![]);
        }
        let Ok(serde_json::Value::Object(saved)) = serde_json::from_slice(bytes) else {
            return (Self::default(), vec!["everything".into()]);
        };
        let (mut good, mut unread) = (serde_json::Map::new(), vec![]);
        for (key, value) in saved {
            let alone = serde_json::json!({ key.as_str(): value.clone() });
            if serde_json::from_value::<Self>(alone).is_ok() {
                good.insert(key, value);
            } else {
                unread.push(key.replace('_', " "));
            }
        }
        match serde_json::from_value(good.into()) {
            Ok(settings) => (settings, unread),
            Err(_) => (Self::default(), vec!["everything".into()]),
        }
    }

    /// Replaces the file whole: a crash or a full disk part way leaves the
    /// one that was there.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        // A linked file (dotfiles) is replaced where it lives.
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let staged = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let written = std::fs::write(&staged, serde_json::to_vec_pretty(self)?)
            .and_then(|()| std::fs::rename(&staged, &path));
        if written.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        Ok(written?)
    }
    pub fn bookmarks(&self, hub: &str) -> &[String] {
        self.projects
            .get(hub)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
    pub fn add_project(&mut self, hub: &str, path: &str) -> anyhow::Result<()> {
        let path = path.trim();
        crate::controller::NewSession {
            provider: Provider::Claude,
            cwd: path.into(),
            label: String::new(),
            model: String::new(),
            message: String::new(),
            ..Default::default()
        }
        .params()?;
        let paths = self.projects.entry(hub.to_owned()).or_default();
        if !paths.iter().any(|p| p == path) {
            paths.push(path.to_owned());
            paths.sort();
        }
        Ok(())
    }
}
pub fn settings_path() -> Option<PathBuf> {
    Some(preference_path()?.with_file_name("native-settings.json"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// The project path sessions are filed under.
    pub path: ProjectPath,
    pub sessions: usize,
    pub saved: bool,
}
impl Project {
    pub fn title(&self) -> &str {
        self.path
            .as_str()
            .rsplit(['/', '\\'])
            .find(|s| !s.is_empty())
            .unwrap_or(self.path.as_str())
    }
}
pub fn projects(sessions: &[Session], saved: &[String]) -> Vec<Project> {
    let mut groups = BTreeMap::<ProjectPath, Project>::new();
    for path in saved.iter().filter(|p| !p.is_empty()) {
        groups.entry(path.as_str().into()).or_insert(Project {
            path: path.as_str().into(),
            sessions: 0,
            saved: true,
        });
    }
    for session in sessions.iter().filter(|s| !s.cwd.is_empty()) {
        groups
            .entry(session.cwd.clone())
            .or_insert(Project {
                path: session.cwd.clone(),
                sessions: 0,
                saved: false,
            })
            .sessions += 1;
    }
    groups.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_default_nobody_chose_gives_way_to_the_provider_that_is_installed() {
        let only_codex = |p: &Provider| Some(*p == Provider::Codex);
        let mut settings = Settings::default();
        assert_eq!(settings.provider_for_new(only_codex), Provider::Codex);
        // Nothing known, or nothing installed: Claude, as before.
        assert_eq!(settings.provider_for_new(|_| None), Provider::Claude);
        assert_eq!(settings.provider_for_new(|_| Some(false)), Provider::Claude);
        assert_eq!(settings.provider_for_new(|_| Some(true)), Provider::Claude);
        // Chosen, it stays, installed or not.
        settings.choose_default_provider(Provider::Claude);
        assert_eq!(settings.provider_for_new(only_codex), Provider::Claude);
        // Saved before the choice was recorded, anything else was a choice.
        let older = Settings {
            default_provider: Provider::Antigravity,
            ..Default::default()
        };
        assert_eq!(older.provider_for_new(only_codex), Provider::Antigravity);
    }

    #[test]
    fn isolated_worktrees_are_remembered_per_hub_and_project() {
        let mut settings = Settings::default();
        settings.set_isolated_worktree("hub-a", "/work/api", true);
        assert!(settings.isolated_worktree("hub-a", "/work/api"));
        assert!(!settings.isolated_worktree("hub-b", "/work/api"));
        assert!(!settings.isolated_worktree("hub-a", "/work/web"));
        // Saved and loaded with the rest of the settings.
        let saved: Settings =
            serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert!(saved.isolated_worktree("hub-a", "/work/api"));
        // Turning it off leaves nothing behind; older files have no field.
        settings.set_isolated_worktree("hub-a", "/work/api", false);
        assert!(settings.isolated_worktrees.is_empty());
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(!old.isolated_worktree("hub-a", "/work/api"));
    }

    #[test]
    fn ticket_projects_are_remembered_per_hub_and_jira_project() {
        let mut settings = Settings::default();
        settings.set_ticket_project("hub-a", "PROJ", "/work/api");
        settings.set_ticket_project("hub-a", "PROJ", "/work/web");
        let saved: Settings =
            serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert_eq!(saved.ticket_project("hub-a", "PROJ"), Some("/work/web"));
        assert_eq!(saved.ticket_project("hub-a", "OPS"), None);
        assert_eq!(saved.ticket_project("hub-b", "PROJ"), None);
    }

    #[test]
    fn favorite_models_toggle_in_star_order_and_persist() {
        let mut settings = Settings::default();
        settings.toggle_favorite("claude", "opus");
        settings.toggle_favorite("codex", "gpt-5.5");
        settings.toggle_favorite("claude", "sonnet");
        // The provider default is not a model to star.
        settings.toggle_favorite("claude", "");
        let order: Vec<_> = settings
            .favorite_models
            .iter()
            .map(|f| (f.harness.as_str(), f.model.as_str()))
            .collect();
        assert_eq!(
            order,
            [
                ("claude", "opus"),
                ("codex", "gpt-5.5"),
                ("claude", "sonnet")
            ]
        );
        // The same ID on another harness is another favorite.
        assert!(!settings.is_favorite("codex", "opus"));
        settings.toggle_favorite("codex", "gpt-5.5");
        assert!(!settings.is_favorite("codex", "gpt-5.5"));
        let saved: Settings =
            serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert_eq!(saved.favorite_models, settings.favorite_models);
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.favorite_models.is_empty());
    }

    #[test]
    fn window_layout_follows_the_window_shape_only_in_auto() {
        // A portrait 1080×1920 monitor, maximized, and the same at 125%.
        assert!(WindowLayout::Auto.portrait(1080., 1880.));
        assert!(WindowLayout::Auto.portrait(864., 1504.));
        // Landscape, square-ish and barely-taller windows keep the wide layout.
        assert!(!WindowLayout::Auto.portrait(1920., 1040.));
        assert!(!WindowLayout::Auto.portrait(1000., 1100.));
        assert!(!WindowLayout::Landscape.portrait(1080., 1880.));
        assert!(WindowLayout::Portrait.portrait(1920., 1040.));
        assert_eq!(portrait_dock_share(f32::NAN), PORTRAIT_DOCK_SHARE);
        assert_eq!(portrait_dock_share(0.95), 0.75);
        let old: Settings = serde_json::from_str(r#"{"sidebar_width": 320}"#).unwrap();
        assert_eq!(old.window_layout, WindowLayout::Auto);
        let tall: Settings = serde_json::from_str(r#"{"window_layout": "portrait"}"#).unwrap();
        assert_eq!(tall.window_layout, WindowLayout::Portrait);
    }
    #[test]
    fn interface_scale_steps_through_offered_sizes() {
        assert_eq!(step_interface_scale(100, 1), 110);
        assert_eq!(step_interface_scale(100, -1), 90);
        assert_eq!(step_interface_scale(200, 1), 200);
        assert_eq!(step_interface_scale(70, -1), 70);
        assert_eq!(step_interface_scale(105, 1), 110);
        assert_eq!(step_interface_scale(105, -1), 100);
    }

    #[test]
    fn clock_preference_is_backwards_compatible_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(!old.twelve_hour_clock);
        assert!(old.simplified_chat);
        assert_eq!(old.interface_scale, 100);
        let selected = Settings {
            twelve_hour_clock: true,
            simplified_chat: false,
            ..old
        };
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&selected).unwrap()).unwrap();
        assert!(restored.twelve_hour_clock);
        assert!(!restored.simplified_chat);
    }

    #[test]
    fn simplified_chat_is_on_until_switched_off_here() {
        let on = |saved: &str| {
            let settings: Settings = serde_json::from_str(saved).unwrap();
            settings.simplified_chat
        };
        // Saves from before it was the default wrote "off" for everyone.
        assert!(on(r#"{"merge_turn_tools": false, "simple_chat": false}"#));
        assert!(on(r#"{"simple_chat": true}"#));
        assert!(!on(r#"{"simple_chat": true, "simplified_chat": false}"#));
    }

    #[test]
    fn projects_keep_same_names_distinct_and_include_empty_bookmarks() {
        let sessions = vec![
            Session {
                cwd: "/a/app".into(),
                ..Default::default()
            },
            Session {
                cwd: "/b/app".into(),
                ..Default::default()
            },
            Session {
                cwd: "/a/app".into(),
                ..Default::default()
            },
        ];
        let rows = projects(&sessions, &["/empty".into(), "/a/app".into()]);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].sessions, 2);
        assert!(rows[0].saved);
        assert_eq!(rows[2].sessions, 0);
        assert_eq!(rows[0].title(), rows[1].title());
    }
    #[test]
    fn bookmarks_validate_deduplicate_and_stay_with_their_hub() {
        let mut settings = Settings::default();
        assert!(settings.add_project("hub-a", "relative").is_err());
        assert!(settings.add_project("hub-a", "/bad\0path").is_err());
        settings.add_project("hub-a", " /work/app ").unwrap();
        settings.add_project("hub-a", "/work/app").unwrap();
        settings.add_project("hub-b", "C:\\work\\app").unwrap();
        assert_eq!(settings.bookmarks("hub-a"), ["/work/app"]);
        assert_eq!(settings.bookmarks("hub-b"), ["C:\\work\\app"]);
    }
    #[test]
    fn one_unreadable_setting_keeps_the_others_and_the_file() {
        let dir = std::env::temp_dir().join(format!("native-settings-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("native-settings.json");
        let was = br#"{"text_size":17,"window_layout":"hologram","projects":{"hub":["/app"]}}"#;
        std::fs::write(&path, was).unwrap();
        let (settings, problem) = Settings::load_with_problem(&path).unwrap();
        assert_eq!(settings.text_size, 17);
        assert_eq!(settings.bookmarks("hub"), ["/app"]);
        assert_eq!(settings.window_layout, WindowLayout::Auto);
        assert!(problem.unwrap().contains("(window layout)"));
        settings.save(&path).unwrap();
        let kept = dir.join("native-settings.json.unreadable");
        assert_eq!(std::fs::read(&kept).unwrap(), was);
        assert_eq!(Settings::load_with_problem(&path).unwrap().1, None);
        // Cut off part way: nothing to read, and still kept.
        std::fs::write(&path, br#"{"text_size":1"#).unwrap();
        let (settings, problem) = Settings::load_with_problem(&path).unwrap();
        assert_eq!(settings.text_size, 15);
        assert!(problem.unwrap().contains("(everything)"));
        assert_eq!(std::fs::read(&kept).unwrap(), br#"{"text_size":1"#);
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["native-settings.json", "native-settings.json.unreadable"]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_defaults_and_persistence() {
        let path = std::env::temp_dir().join(format!(
            "native-settings-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut settings = Settings::load(&path).unwrap();
        assert!(settings.vim_navigation);
        settings.vim_navigation = false;
        settings.default_provider = Provider::Codex;
        settings.default_claude_access = crate::launch::Permission::AcceptEdits;
        settings.default_codex_access = crate::launch::Permission::FullAccess;
        settings.interface_font = "Adwaita Sans".into();
        settings.code_font = "Adwaita Mono".into();
        settings.text_size = 17;
        settings.add_project("hub", "/app").unwrap();
        settings.save(&path).unwrap();
        let read = Settings::load(&path).unwrap();
        assert!(!read.vim_navigation);
        assert_eq!(read.default_provider, Provider::Codex);
        assert_eq!(
            read.default_access(&Provider::Claude),
            crate::launch::Permission::AcceptEdits
        );
        assert_eq!(
            read.default_access(&Provider::Codex),
            crate::launch::Permission::FullAccess
        );
        // Full access by default for Codex (and Claude) never carries over
        // to a configured ACP agent.
        let mut full = read.clone();
        full.default_claude_access = crate::launch::Permission::FullAccess;
        assert_eq!(
            full.default_access(&Provider::Acp),
            crate::launch::Permission::Ask
        );
        assert_eq!(read.interface_font, "Adwaita Sans");
        assert_eq!(read.code_font, "Adwaita Mono");
        assert_eq!(read.text_size, 17);
        assert_eq!(read.bookmarks("hub"), ["/app"]);
        std::fs::write(&path, b"{}").unwrap();
        assert_eq!(
            Settings::load(&path)
                .unwrap()
                .default_access(&Provider::Claude),
            crate::launch::Permission::Ask
        );
        assert_eq!(
            Settings::load(&path)
                .unwrap()
                .default_access(&Provider::Codex),
            crate::launch::Permission::Ask
        );
        // A sandboxed Codex default is saved where an older build does not
        // look: it reads the file, and asks.
        use crate::launch::Permission;
        for level in [Permission::ReadOnly, Permission::Workspace] {
            let mut sandboxed = Settings {
                default_codex_access: Permission::FullAccess,
                ..Default::default()
            };
            sandboxed.set_default_access(&Provider::Codex, level);
            assert_eq!(sandboxed.review_access(&Provider::Codex), level);
            sandboxed.save(&path).unwrap();
            let (read, problem) = Settings::load_with_problem(&path).unwrap();
            assert_eq!(problem, None);
            assert_eq!(read.default_access(&Provider::Codex), level);
            assert_eq!(read.default_access(&Provider::Claude), Permission::Ask);
            assert_eq!(
                read.default_access(&Provider::Copilot),
                Permission::Ask,
                "the levels are Codex's"
            );
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved["default_codex_access"], "ask");
            sandboxed.set_default_access(&Provider::Codex, Permission::FullAccess);
            assert_eq!(
                sandboxed.default_access(&Provider::Codex),
                Permission::FullAccess
            );
            assert_eq!(sandboxed.review_access(&Provider::Codex), Permission::Ask);
            assert!(
                serde_json::to_value(&sandboxed)
                    .unwrap()
                    .get("default_codex_sandbox")
                    .is_none()
            );
        }
        // A newer build's level is the least one here, and costs no other
        // setting.
        std::fs::write(
            &path,
            br#"{"default_codex_sandbox":"network","text_size":17}"#,
        )
        .unwrap();
        let (read, problem) = Settings::load_with_problem(&path).unwrap();
        assert_eq!((read.text_size, problem), (17, None));
        assert_eq!(read.default_access(&Provider::Codex), Permission::ReadOnly);
        std::fs::write(&path, br#"{"default_codex_access":"plan"}"#).unwrap();
        assert_eq!(
            Settings::load(&path)
                .unwrap()
                .default_access(&Provider::Codex),
            crate::launch::Permission::Ask
        );
        std::fs::write(&path, b"{}").unwrap();
        assert!(Settings::load(&path).unwrap().vim_navigation);
        assert_eq!(Settings::load(&path).unwrap().interface_font, "Inter");
        std::fs::write(
            &path,
            br#"{"text_size":255,"interface_font":"","code_font":""}"#,
        )
        .unwrap();
        let read = Settings::load(&path).unwrap();
        assert_eq!(read.text_size, 20);
        assert!(read.interface_font.is_empty());
        assert!(read.code_font.is_empty());
        std::fs::remove_file(path).unwrap();
    }
}

// Keep enough room for the conversation at small window sizes.
/// Interface sizes offered in Settings and stepped by Ctrl/Cmd + / −.
pub const INTERFACE_SCALES: [u16; 9] = [70, 80, 90, 100, 110, 125, 150, 175, 200];

/// The next offered size above (`step > 0`) or below `current`.
pub fn step_interface_scale(current: u16, step: i32) -> u16 {
    let (first, last) = (
        INTERFACE_SCALES[0],
        INTERFACE_SCALES[INTERFACE_SCALES.len() - 1],
    );
    if step > 0 {
        INTERFACE_SCALES
            .into_iter()
            .find(|s| *s > current)
            .unwrap_or(last)
    } else {
        INTERFACE_SCALES
            .into_iter()
            .rev()
            .find(|s| *s < current)
            .unwrap_or(first)
    }
}

pub fn sidebar_width(preferred: f32, viewport: f32) -> f32 {
    let preferred = if preferred.is_finite() {
        preferred
    } else {
        304.
    };
    preferred.clamp(200., (viewport * 0.4).clamp(200., 520.))
}

/// The sidebar's rules live in the shared kernel: the hub runs the same ones to
/// serve the phone's list, so a change here shows on both.
pub use crate::kernel::sidebar::list::{
    FIRST_TIDY_IDLE_MS, FIRST_TIDY_MIN, SessionSection, TriageLineage, ancestors, cleared_hidden,
    continued, lineage_filter, listable, session_activity, session_created, session_sections,
    session_tree, stale_idle_roots, triage_sections,
};

/// The ids of the sessions `session` continues, oldest first: the listed
/// chain, beginning with the earliest one the roster no longer lists (its
/// conversation is still the hub's to read).
pub fn earlier_ids(sessions: &[Session], session: &Session) -> Vec<crate::kernel::SessionId> {
    let chain = earlier_parts(sessions, session);
    let first = chain.first().copied().unwrap_or(session);
    let unlisted = (!first.continues_from.is_empty()
        && first.continues_from != session.id
        && !sessions.iter().any(|s| s.id == first.continues_from))
    .then(|| first.continues_from.clone());
    unlisted
        .into_iter()
        .chain(chain.into_iter().map(|s| s.id.clone()))
        .collect()
}

/// The chain a session continues, oldest first and itself excluded: each
/// `continuesFrom` back while the roster still lists it (a cycle stops).
pub fn earlier_parts<'a>(sessions: &'a [Session], session: &Session) -> Vec<&'a Session> {
    let mut chain = Vec::new();
    let mut next = &session.continues_from;
    while !next.is_empty() && next != &session.id && chain.len() < 16 {
        let Some(found) = sessions.iter().find(|s| &s.id == next) else {
            break;
        };
        if chain.iter().any(|s: &&Session| s.id == found.id) {
            break;
        }
        chain.push(found);
        next = &found.continues_from;
    }
    chain.reverse();
    chain
}

/// The session to open after `removed` leaves the sidebar: the nearest row
/// below it that is still listed, else the nearest above, else whatever is
/// listed first. `None` when nothing else is listed.
pub fn next_after_removal(before: &[String], after: &[String], removed: &str) -> Option<String> {
    let listed = |id: &&String| id.as_str() != removed && after.contains(id);
    let Some(pos) = before.iter().position(|id| id == removed) else {
        return after.iter().find(|id| id.as_str() != removed).cloned();
    };
    before[pos + 1..]
        .iter()
        .find(listed)
        .or_else(|| before[..pos].iter().rev().find(listed))
        .or_else(|| after.iter().find(|id| id.as_str() != removed))
        .cloned()
}

#[cfg(test)]
mod sidebar_tests {
    use super::*;

    /// Switched twice (Claude → Codex → Claude): only the latest is listed,
    /// and its earlier parts come oldest first; a loop or a missing part
    /// ends the chain.
    #[test]
    fn a_switched_thread_lists_its_latest_and_walks_back_oldest_first() {
        let row = |id: &str, from: &str| Session {
            id: id.into(),
            continues_from: from.into(),
            ..Default::default()
        };
        let roster = vec![
            row("one", ""),
            row("two", "one"),
            row("three", "two"),
            row("solo", ""),
        ];
        let continued = continued(&roster);
        assert!(continued.contains("one") && continued.contains("two"));
        assert!(!continued.contains("three") && !continued.contains("solo"));
        let ids = |chain: Vec<&Session>| chain.iter().map(|s| s.id.to_string()).collect::<Vec<_>>();
        assert_eq!(ids(earlier_parts(&roster, &roster[2])), ["one", "two"]);
        assert!(earlier_parts(&roster, &roster[3]).is_empty());
        let looped = vec![row("x", "y"), row("y", "x")];
        assert_eq!(ids(earlier_parts(&looped, &looped[0])), ["y"]);
        let gap = vec![row("late", "gone")];
        assert!(earlier_parts(&gap, &gap[0]).is_empty());
        // An earlier part the hub stopped listing is still read.
        assert_eq!(earlier_ids(&gap, &gap[0]), ["gone"]);
        assert_eq!(earlier_ids(&roster, &roster[2]), ["one", "two"]);
        let partial = vec![row("two", "one"), row("three", "two")];
        assert_eq!(earlier_ids(&partial, &partial[1]), ["one", "two"]);
    }

    #[test]
    fn next_after_removal_prefers_below_then_above_then_none() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let before = ids(&["a", "b", "c"]);
        assert_eq!(
            next_after_removal(&before, &ids(&["a", "c"]), "b").as_deref(),
            Some("c")
        );
        assert_eq!(
            next_after_removal(&before, &ids(&["a", "b"]), "c").as_deref(),
            Some("b")
        );
        assert_eq!(next_after_removal(&ids(&["a"]), &[], "a"), None);
        // A row hidden with it (a cleared child) is skipped.
        assert_eq!(
            next_after_removal(&before, &ids(&["a"]), "b").as_deref(),
            Some("a")
        );
    }
    fn session(id: &str, parent: &str) -> Session {
        Session {
            id: id.into(),
            parent_session_id: parent.into(),
            ..Default::default()
        }
    }
    #[test]
    fn children_and_grandchildren_follow_parent_even_when_newest_first() {
        let sessions = vec![
            session("grandchild", "child"),
            session("child", "root"),
            session("other", ""),
            session("root", ""),
        ];
        assert_eq!(
            session_tree(&sessions, &[0, 1, 2, 3]),
            vec![(2, 0), (3, 0), (1, 1), (0, 2)]
        );
        assert_eq!(
            session_tree(&sessions, &[0, 1, 2]),
            vec![(1, 0), (0, 1), (2, 0)]
        );
    }
    #[test]
    fn a_cleared_child_stays_as_context_for_uncleared_descendants() {
        let sessions = vec![
            session("root", ""),
            session("child", "root"),
            session("grandchild", "child"),
            session("sibling", "root"),
        ];
        let all = |_| true;
        assert_eq!(
            cleared_hidden(&sessions, all, |ix| ix == 1 || ix == 3),
            vec![false, false, false, true],
            "the live grandchild keeps its cleared parent"
        );
        assert_eq!(
            cleared_hidden(&sessions, all, |ix| ix == 1 || ix == 2),
            vec![false, true, true, false]
        );
        // An archived (not shown) grandchild does not hold its parent.
        assert_eq!(
            cleared_hidden(&sessions, |ix| ix != 2, |ix| ix == 1),
            vec![false, true, false, false]
        );
    }
    fn timed(id: &str, parent: &str, state: &str, created: i64, activity: i64) -> Session {
        let mut s = session(id, parent);
        s.mode = Some(state.into());
        s.telemetry.started_at_ms = Some(created);
        s.telemetry.last_activity_ms = Some(activity);
        s
    }
    fn order(sessions: &[Session]) -> Vec<(SessionSection, Vec<&str>)> {
        let all: Vec<usize> = (0..sessions.len()).collect();
        session_sections(sessions, &all, |_| false)
            .into_iter()
            .map(|(section, rows)| {
                (
                    section,
                    rows.iter()
                        .map(|&(ix, _)| sessions[ix].id.as_str())
                        .collect(),
                )
            })
            .collect()
    }
    #[test]
    fn sections_put_needs_you_first_and_inactive_last() {
        let mut asking = timed("asking", "", "input", 10, 10);
        asking.questions = Some(crate::wire::dto::session::question_set(
            &serde_json::json!([{"question": "Which?"}]),
        ));
        let mut approving = timed("approving", "", "working", 30, 30);
        approving.approval = Some(crate::wire::dto::session::approval(
            &serde_json::json!({"toolName": "Bash"}),
        ));
        let sessions = vec![
            timed("old-idle", "", "input", 1, 50),
            timed("ended-recently", "", "stopped", 2, 90),
            timed("older-work", "", "working", 5, 5),
            asking,
            timed("newer-work", "", "thinking", 20, 20),
            approving,
            timed("ended-long-ago", "", "ended", 40, 41),
        ];
        assert_eq!(
            order(&sessions),
            vec![
                (SessionSection::NeedsYou, vec!["approving", "asking"]),
                (SessionSection::Working, vec!["newer-work", "older-work"]),
                (
                    SessionSection::Inactive,
                    vec!["ended-recently", "old-idle", "ended-long-ago"]
                ),
            ]
        );
    }
    #[test]
    fn a_lineage_moves_together_into_its_most_urgent_section() {
        let mut child = timed("child", "mgr", "input", 30, 30);
        child.approval = Some(crate::wire::dto::session::approval(
            &serde_json::json!({"toolName": "Edit"}),
        ));
        let sessions = vec![
            timed("mgr", "", "stopped", 10, 12),
            timed("sibling", "mgr", "stopped", 20, 20),
            child,
            timed("loner", "", "working", 50, 50),
        ];
        let sections = session_sections(&sessions, &[0, 1, 2, 3], |_| false);
        assert_eq!(sections[0].0, SessionSection::NeedsYou);
        // Children keep their parent, newest made first, one level deeper.
        assert_eq!(sections[0].1, vec![(0, 0), (2, 1), (1, 1)]);
        assert_eq!(sections[1], (SessionSection::Working, vec![(3, 0)]));
    }
    #[test]
    fn a_finished_turn_nobody_opened_needs_you_until_it_is_seen_or_works_again() {
        let sessions = vec![
            timed("seen-idle", "", "input", 30, 30),
            timed("unseen-idle", "", "input", 10, 40),
            timed("unseen-ended", "", "stopped", 20, 50),
            timed("unseen-working-again", "", "responding", 5, 60),
        ];
        let all: Vec<usize> = (0..sessions.len()).collect();
        let sections = session_sections(&sessions, &all, |ix| ix > 0);
        let ids = |rows: &[(usize, usize)]| -> Vec<&str> {
            rows.iter()
                .map(|&(ix, _)| sessions[ix].id.as_str())
                .collect()
        };
        assert_eq!(sections[0].0, SessionSection::NeedsYou);
        // Newest made first, like decisions.
        assert_eq!(ids(&sections[0].1), ["unseen-ended", "unseen-idle"]);
        assert_eq!(sections[1].0, SessionSection::Working);
        assert_eq!(ids(&sections[1].1), ["unseen-working-again"]);
        assert_eq!(sections[2], (SessionSection::Inactive, vec![(0, 0)]));
    }
    #[test]
    fn idle_lineages_rank_by_their_latest_member_and_missing_times_keep_hub_order() {
        let sessions = vec![
            timed("quiet-parent", "", "input", 1, 1),
            timed("busy-child", "quiet-parent", "stopped", 2, 99),
            timed("middle", "", "input", 3, 50),
            session("untimed-a", ""),
            session("untimed-b", ""),
        ];
        assert_eq!(
            order(&sessions),
            vec![(
                SessionSection::Inactive,
                vec![
                    "quiet-parent",
                    "busy-child",
                    "middle",
                    "untimed-a",
                    "untimed-b"
                ]
            )]
        );
    }
    fn located(id: &str, parent: &str, cwd: &str, label: &str) -> Session {
        Session {
            id: id.into(),
            parent_session_id: parent.into(),
            cwd: cwd.into(),
            label: label.into(),
            ..Default::default()
        }
    }

    /// The fleet shape seen 2026-10-04: a manager in the repo checkout and
    /// workers in isolated worktrees, listed newest first.
    fn fleet() -> Vec<Session> {
        let trees = "/home/u/.workspacer/worktrees/workspacer";
        vec![
            located(
                "w3",
                "mgr",
                &format!("{trees}/native-themes"),
                "Native themes",
            ),
            located(
                "w2",
                "mgr",
                &format!("{trees}/native-controls"),
                "Native controls",
            ),
            located(
                "w1",
                "mgr",
                &format!("{trees}/native-editor"),
                "Native editor",
            ),
            located("other", "", "/home/u/Work/other", "Other project"),
            located("mgr", "", "/home/u/Work/worky/workspacer", "Fleet manager"),
        ]
    }

    #[test]
    fn workers_in_worktrees_nest_under_their_manager_through_filters() {
        let sessions = fleet();
        let all = lineage_filter(&sessions, |_| true, |_| true);
        assert_eq!(
            session_tree(&sessions, &all),
            vec![(3, 0), (4, 0), (0, 1), (1, 1), (2, 1)]
        );
        // The project filter on the manager's checkout keeps its workers.
        let project = lineage_filter(
            &sessions,
            |_| true,
            |ix| {
                crate::workspace::projects::same_dir(
                    sessions[ix].cwd.as_str(),
                    "/home/u/Work/worky/workspacer",
                )
            },
        );
        assert_eq!(
            session_tree(&sessions, &project),
            vec![(4, 0), (0, 1), (1, 1), (2, 1)]
        );
        // Searching one worker shows it under its manager, not its siblings.
        let search = lineage_filter(
            &sessions,
            |_| true,
            |ix| sessions[ix].label.contains("controls"),
        );
        assert_eq!(session_tree(&sessions, &search), vec![(4, 0), (1, 1)]);
        // An ineligible (archived) manager leaves its workers as roots.
        let archived = lineage_filter(&sessions, |ix| ix != 4, |_| true);
        assert_eq!(
            session_tree(&sessions, &archived),
            vec![(0, 0), (1, 0), (2, 0), (3, 0)]
        );
        assert_eq!(ancestors(&sessions, 0), vec![4]);
    }

    #[test]
    fn lineage_filter_survives_cycles() {
        let sessions = vec![session("a", "b"), session("b", "a"), session("c", "c")];
        assert_eq!(ancestors(&sessions, 0), vec![1]);
        assert_eq!(ancestors(&sessions, 2), Vec::<usize>::new());
        assert_eq!(
            lineage_filter(&sessions, |_| true, |ix| ix == 0),
            vec![0, 1]
        );
    }

    #[test]
    fn orphans_self_links_and_cycles_remain_visible_once() {
        let sessions = vec![
            session("a", "b"),
            session("b", "a"),
            session("self", "self"),
            session("orphan", "missing"),
        ];
        let rows = session_tree(&sessions, &[0, 1, 2, 3]);
        assert_eq!(rows, vec![(2, 0), (3, 0), (0, 0), (1, 1)]);
    }
    fn triage(value: serde_json::Value) -> crate::sessions::sets::TriageSet {
        crate::wire::dto::session_sets::triage_set(&value).unwrap()
    }
    fn triaged<'a>(
        sessions: &'a [Session],
        set: &crate::sessions::sets::TriageSet,
        now: i64,
    ) -> Vec<(SessionSection, Vec<&'a str>)> {
        let all: Vec<usize> = (0..sessions.len()).collect();
        triage_sections(sessions, &all, |_| false, |_| None, set, now)
            .into_iter()
            .map(|(section, lineages)| {
                (
                    section,
                    lineages
                        .iter()
                        .flat_map(|l| l.rows.iter().map(|&(ix, _)| sessions[ix].id.as_str()))
                        .collect(),
                )
            })
            .collect()
    }
    #[test]
    fn triage_state_on_the_root_wins_later_over_done_over_pinned() {
        let mut asking = timed("asking", "", "input", 10, 10);
        asking.questions = Some(crate::wire::dto::session::question_set(
            &serde_json::json!([{"question": "Which?"}]),
        ));
        let sessions = vec![
            asking,
            timed("both", "", "input", 20, 20),
            timed("pinned-done", "", "input", 30, 30),
            timed("working", "", "working", 40, 40),
            timed("idle", "", "input", 50, 50),
        ];
        let set = triage(serde_json::json!({
            "version": 3,
            "pinned": {"pinned-done": {"order": 0, "at": 1}, "working": {"order": 1, "at": 1}},
            // A Later and a Done on one root (a malformed document): Later wins.
            "later": {"both": {"until": null, "at": 5}, "asking": {"until": 2000, "at": 5}},
            "done": {"both": {"at": 6}, "pinned-done": {"at": 7}},
        }));
        assert_eq!(
            triaged(&sessions, &set, 1000),
            vec![
                (SessionSection::Pinned, vec!["working"]),
                (SessionSection::Idle, vec!["idle"]),
                (SessionSection::Later, vec!["asking", "both"]),
                (SessionSection::Done, vec!["pinned-done"]),
            ]
        );
    }
    #[test]
    fn an_expired_later_comes_back_resurfaced_at_its_time() {
        let sessions = vec![
            timed("fresh", "", "input", 100, 100),
            timed("woke", "", "input", 1, 1),
        ];
        let set = triage(serde_json::json!({
            "version": 1,
            "later": {"woke": {"until": 500, "at": 2}},
        }));
        assert_eq!(
            triaged(&sessions, &set, 499),
            vec![
                (SessionSection::Idle, vec!["fresh"]),
                (SessionSection::Later, vec!["woke"])
            ]
        );
        // At its time it is no longer Later, and its wake time ranks it
        // above a session made earlier.
        assert_eq!(
            triaged(&sessions, &set, 500),
            vec![(SessionSection::Idle, vec!["woke", "fresh"])]
        );
        let all = [0, 1];
        let woke = triage_sections(&sessions, &all, |_| false, |_| None, &set, 600);
        assert_eq!(woke[0].1[0].resurfaced, Some(500));
        assert_eq!(woke[0].1[0].later, None);
    }
    #[test]
    fn the_first_tidy_takes_idle_lineages_quiet_for_a_week() {
        let day = 24 * 60 * 60 * 1000;
        let now = 30 * day;
        let old = now - 8 * day;
        let mut kid = timed("old-kid", "old-busy", "working", old, old);
        kid.telemetry.completed_at_ms = None;
        let sessions = vec![
            timed("old", "", "stopped", old, old),
            timed("recent", "", "stopped", old, now - day),
            timed("old-busy", "", "stopped", old, old),
            kid,
            timed("old-pinned", "", "stopped", old, old),
            timed("old-done", "", "stopped", old, old),
            timed("young-child", "", "stopped", old, old),
            timed("child", "young-child", "stopped", now - day, now - day),
            session("timeless", ""),
        ];
        let set = triage(serde_json::json!({
            "version": 1,
            "pinned": {"old-pinned": {"order": 0, "at": 1}},
            "done": {"old-done": {"at": 1}},
        }));
        let all: Vec<usize> = (0..sessions.len()).collect();
        let sections = triage_sections(&sessions, &all, |_| false, |_| None, &set, now);
        let roots: Vec<_> = stale_idle_roots(&sections, now)
            .into_iter()
            .map(|ix| sessions[ix].id.as_str())
            .collect();
        // A working member, a pin, a Done mark, a recent child and an
        // unknown time each keep their lineage out.
        assert_eq!(roots, ["old"]);
    }
    #[test]
    fn a_lineage_stays_whole_under_its_roots_triage() {
        let mut child = timed("child", "root", "input", 30, 30);
        child.approval = Some(crate::wire::dto::session::approval(
            &serde_json::json!({"toolName": "Edit"}),
        ));
        let sessions = vec![
            timed("root", "", "stopped", 10, 12),
            child,
            timed("other", "", "input", 5, 5),
        ];
        // Done on the root covers the child that needs you: the hub clears
        // Done when it should come back; the client only renders.
        let done = triage(serde_json::json!({"version": 1, "done": {"root": {"at": 9}}}));
        assert_eq!(
            triaged(&sessions, &done, 100),
            vec![
                (SessionSection::Idle, vec!["other"]),
                (SessionSection::Done, vec!["root", "child"]),
            ]
        );
        // Marks on a child id, or on ids not listed, change nothing.
        let stray = triage(serde_json::json!({
            "version": 2,
            "done": {"child": {"at": 9}, "gone": {"at": 9}},
            "pinned": {"missing": {"order": 0, "at": 1}},
        }));
        assert_eq!(
            triaged(&sessions, &stray, 100),
            vec![
                (SessionSection::NeedsYou, vec!["root", "child"]),
                (SessionSection::Idle, vec!["other"]),
            ]
        );
    }
    #[test]
    fn triage_orders_each_section_by_its_own_key() {
        let sessions = vec![
            timed("p-second", "", "input", 1, 1),
            timed("p-first", "", "input", 2, 2),
            timed("old", "", "input", 10, 10),
            timed("surfaced", "", "input", 5, 5),
            timed("later-soon", "", "input", 1, 1),
            timed("later-open", "", "input", 1, 1),
            timed("later-late", "", "input", 1, 1),
            timed("done-old", "", "input", 1, 1),
            timed("done-new", "", "input", 1, 1),
        ];
        let set = triage(serde_json::json!({
            "version": 4,
            "pinned": {"p-second": {"order": 1, "at": 1}, "p-first": {"order": 0, "at": 2}},
            "later": {
                "later-late": {"until": 9000, "at": 1},
                "later-open": {"until": null, "at": 1},
                "later-soon": {"until": 8000, "at": 1},
            },
            "done": {"done-old": {"at": 3}, "done-new": {"at": 4}},
            // Restored by hand: back at the top of its section.
            "resurfaced": {"surfaced": 50},
        }));
        assert_eq!(
            triaged(&sessions, &set, 100),
            vec![
                (SessionSection::Pinned, vec!["p-first", "p-second"]),
                (SessionSection::Idle, vec!["surfaced", "old"]),
                (
                    SessionSection::Later,
                    vec!["later-soon", "later-late", "later-open"]
                ),
                (SessionSection::Done, vec!["done-new", "done-old"]),
            ]
        );
        // Needs you ranks by the newest "needs you" time, not by creation.
        let all: Vec<usize> = (2..4).collect();
        let sections = triage_sections(
            &sessions,
            &all,
            |_| true,
            |ix| (ix == 2).then_some(70),
            &set,
            100,
        );
        assert_eq!(sections[0].0, SessionSection::NeedsYou);
        let ids: Vec<_> = sections[0]
            .1
            .iter()
            .map(|l| sessions[l.rows[0].0].id.as_str())
            .collect();
        assert_eq!(ids, ["old", "surfaced"]);
    }
    #[test]
    fn a_lineage_read_after_it_finished_stays_near_the_top_by_its_activity() {
        // Made a week ago, finished and read a minute ago: above a session
        // made yesterday that has been quiet since.
        let sessions = vec![
            timed("yesterday", "", "input", 900, 900),
            timed("old-root", "", "input", 1, 1),
            timed("busy-child", "old-root", "stopped", 2, 990),
        ];
        let set = triage(serde_json::json!({"version": 1}));
        assert_eq!(
            triaged(&sessions, &set, 1000),
            vec![(
                SessionSection::Idle,
                vec!["old-root", "busy-child", "yesterday"]
            )]
        );
        let all = [0, 1, 2];
        let sections = triage_sections(&sessions, &all, |_| false, |_| None, &set, 1000);
        assert_eq!(
            sections[0].1[0].resurfaced,
            Some(990),
            "its age is its activity"
        );
    }
    #[test]
    fn the_sidebar_view_defaults_to_status_and_saves_by_name() {
        assert_eq!(Settings::default().sidebar_view, SidebarView::Status);
        let read: Settings = serde_json::from_str(r#"{"sidebar_view":"triage"}"#).unwrap();
        assert_eq!(read.sidebar_view, SidebarView::Triage);
        assert_eq!(
            serde_json::to_value(&read).unwrap()["sidebar_view"],
            "triage"
        );
        // A value from a newer build (or a typo) falls back to Status rather
        // than failing to load the whole settings file.
        for unknown in [r#""inbox""#, "3", "null", r#"{"x":1}"#] {
            let read: Settings =
                serde_json::from_str(&format!(r#"{{"sidebar_view":{unknown},"text_size":17}}"#))
                    .unwrap();
            assert_eq!(read.sidebar_view, SidebarView::Status, "{unknown}");
            assert_eq!(read.text_size, 17);
        }
    }
    #[test]
    fn width_defaults_and_limits_leave_room_for_content() {
        assert_eq!(Settings::default().sidebar_width, 304.);
        assert_eq!(sidebar_width(f32::NAN, 1200.), 304.);
        assert_eq!(sidebar_width(520., 720.), 288.);
        assert_eq!(sidebar_width(10., 1200.), 200.);
        assert_eq!(
            serde_json::from_str::<Settings>("{}")
                .unwrap()
                .sidebar_width,
            304.
        );
    }
}
