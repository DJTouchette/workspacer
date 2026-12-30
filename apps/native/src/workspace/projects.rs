//! Projects as the connected hub knows them.
//!
//! The canonical registry is the hub's shared `config.yaml` `projects` map,
//! the same one the retired Electron app's sidebar, Spawn dialog and Settings →
//! Projects used. It is keyed by a
//! normalized directory and carries identity (`label`, `color`, `icon`) plus
//! `favourite` (pinned) and `lastOpened` (epoch ms). Older configs still list
//! pins and recency in `directories.favourites` / `directories.recent`; those
//! are read, never written, exactly as the Electron app did.
//!
//! Two other sources are folded in without becoming stores of their own:
//! directories the live fleet is working in, and this device's older
//! hub-scoped bookmarks (`native-settings.json`), which predate shared
//! projects and stay visible so nothing a user saved disappears.
//!
//! `projects` is replaced WHOLESALE by `config.save` (see
//! `services/hub-rs/src/services/config.rs` merge_patch), so every write is
//! built from a fresh `config.get` and checked against what the hub returns:
//! a save that could not take the config lock returns the old config rather
//! than an error, and must not be reported as saved. Within this process the
//! fresh-read → save → readback round is serialized per hub (see
//! `Backend::project_write`); another process writing the same config between
//! our read and save is the shared, pre-existing config read/save race.
use anyhow::{Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::{
    launch::absolute_directory,
    sessions::session::Session,
    workspace::project_commands::{self, ProjectCommand},
};

/// The key a directory has in `config.projects`: forward slashes, no trailing
/// separator. Mirrors the desktop's `projectKey`, except that a filesystem
/// root stays a root instead of collapsing to an empty key.
pub fn project_key(cwd: &str) -> String {
    let key = cwd.trim().replace('\\', "/");
    let trimmed = key.trim_end_matches('/');
    if trimmed.is_empty() {
        return if key.is_empty() { key } else { "/".into() };
    }
    // `C:/` is a root; `C:` alone is a drive-relative path, not the same place.
    if trimmed.len() == 2 && trimmed.ends_with(':') && key.len() > 2 {
        return format!("{trimmed}/");
    }
    trimmed.to_owned()
}

/// Drive-letter and UNC paths name a case-insensitive filesystem. POSIX-shaped
/// paths may be case-sensitive (Linux) and are only ever matched exactly.
fn windows_shaped(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with("//")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Whether two directory spellings name the same project.
pub fn same_dir(a: &str, b: &str) -> bool {
    let (a, b) = (project_key(a), project_key(b));
    a == b || (windows_shaped(&a) && a.eq_ignore_ascii_case(&b))
}

/// Prefer the canonical key, otherwise an equivalent imported spelling.
/// This never renames keys or merges potentially conflicting metadata.
pub fn resolve_key(map: &Map<String, Value>, cwd: &str) -> String {
    let key = project_key(cwd);
    if map.contains_key(&key) {
        return key;
    }
    map.keys()
        .find(|existing| same_dir(existing, &key))
        .cloned()
        .unwrap_or(key)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// An entry (or legacy pin/recent) in the hub's shared registry.
    Hub,
    /// Only in this device's older native bookmarks for this hub.
    Device,
    /// Only known because sessions on the hub run there.
    Sessions,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KnownProject {
    /// The project path (the registry key, or a session's `cwd`).
    pub path: crate::kernel::ProjectPath,
    pub label: Option<String>,
    /// `#rrggbb` from the registry, when the user picked one.
    pub color: Option<u32>,
    /// An emoji or one or two letters from the registry.
    pub icon: Option<String>,
    /// The icon URL the user gave (provenance; desktop's `favicon`).
    pub favicon: Option<String>,
    /// The downloaded icon under the hub's `<configDir>/project-icons/`
    /// (desktop's `iconFile`); read through `ui.asset`. Wins over `icon`.
    pub icon_file: Option<String>,
    pub favourite: bool,
    /// Epoch ms; legacy `recent` order maps onto negative ranks below it.
    pub last_opened: Option<i64>,
    pub sessions: usize,
    pub live_sessions: usize,
    pub source: Source,
    /// Only known because sessions run there, and the folder is an isolated
    /// worktree checkout rather than a project. Listed only on a search.
    pub worktree: bool,
    /// Carries configuration beyond pin/recency (label, scripts, workflow…),
    /// so this client never deletes it.
    pub configured: bool,
    /// Which hosted git service the project's pull requests live on.
    pub git: GitSettings,
    /// `worktreeSetup`: the commands the hub runs in the project's new
    /// worktrees, in order.
    pub setup: Vec<String>,
    /// The commands saved to run with a button.
    pub commands: project_commands::Saved,
}

/// What a project mark draws, for a project or a project group: the
/// registry's colour and icon (else the title's initials) and the downloaded
/// icon. It carries no path: the default hue is seeded by the caller (a
/// project path, or a group's [`crate::workspace::project_groups::Group::hue_key`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectMark {
    /// The name whose initials stand in for a missing icon.
    pub title: String,
    /// `#rrggbb`, when the user picked one.
    pub color: Option<u32>,
    /// An emoji or one or two letters.
    pub icon: Option<String>,
    /// The downloaded icon under the hub's `<configDir>/project-icons/`.
    pub icon_file: Option<String>,
}

impl ProjectMark {
    /// The configured icon, else initials. An emoji may be several code
    /// points (ZWJ sequences, flags), so a short icon is kept whole; only a
    /// longer string is cut to two characters.
    pub fn mark(&self) -> String {
        if let Some(icon) = self
            .icon
            .as_deref()
            .map(str::trim)
            .filter(|i| !i.is_empty())
        {
            return if icon.chars().count() <= MAX_ICON_CHARS {
                icon.to_owned()
            } else {
                icon.chars().take(2).collect()
            };
        }
        initials(&self.title)
    }
}

/// A project's `git` settings in the hub's registry: the pull request
/// provider (`github`, `azure-devops`, `gitlab`, `gitea`; empty = decided from the remote) and
/// the remote to read (empty = `origin`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitSettings {
    pub provider: String,
    pub remote: String,
}

impl GitSettings {
    pub const PROVIDERS: [(&'static str, &'static str); 5] = [
        ("", "Automatic"),
        ("github", "GitHub"),
        ("azure-devops", "Azure DevOps"),
        ("gitlab", "GitLab"),
        ("gitea", "Gitea"),
    ];

    pub(crate) fn parse(value: &Value) -> Self {
        let text = |key: &str| value[key].as_str().map(str::trim).unwrap_or("").to_owned();
        Self {
            provider: Some(text("provider"))
                .filter(|p| Self::PROVIDERS.iter().any(|(id, _)| id == p))
                .unwrap_or_default(),
            remote: text("remote"),
        }
    }

    pub fn normalized(&self) -> Result<Self> {
        let out = Self {
            provider: self.provider.trim().to_owned(),
            remote: self.remote.trim().to_owned(),
        };
        ensure!(
            Self::PROVIDERS.iter().any(|(id, _)| *id == out.provider),
            "Choose GitHub, Azure DevOps, GitLab, Gitea or Automatic"
        );
        ensure!(
            out.remote.len() <= 100
                && out
                    .remote
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)),
            "A remote is a name such as origin or upstream"
        );
        Ok(out)
    }

    fn apply(&self, entry: &mut serde_json::Map<String, Value>) {
        let mut git = entry
            .get("git")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, value) in [("provider", &self.provider), ("remote", &self.remote)] {
            if value.is_empty() {
                git.remove(key);
            } else {
                git.insert(key.into(), json!(value));
            }
        }
        if git.is_empty() {
            entry.remove("git");
        } else {
            entry.insert("git".into(), Value::Object(git));
        }
    }
}

impl KnownProject {
    pub fn title(&self) -> &str {
        self.label
            .as_deref()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| basename(self.path.as_str()))
    }

    /// The mark drawn for the project: the configured icon, else initials.
    pub fn mark(&self) -> String {
        self.as_mark().mark()
    }

    /// What the project's mark draws.
    pub fn as_mark(&self) -> ProjectMark {
        ProjectMark {
            title: self.title().to_owned(),
            color: self.color,
            icon: self.icon.clone(),
            icon_file: self.icon_file.clone(),
        }
    }

    /// The registry's identity for this project, as an editable baseline.
    pub fn identity(&self) -> Identity {
        Identity {
            label: self.label.clone().unwrap_or_default(),
            icon: self.icon.clone().unwrap_or_default().trim().to_owned(),
            favicon: self.favicon.clone().unwrap_or_default(),
            icon_file: self.icon_file.clone().unwrap_or_default(),
        }
    }

    /// Only an entry that holds nothing but a pin/recency stamp, or a device
    /// bookmark, may be forgotten here; anything else belongs to Settings.
    pub fn removable(&self) -> bool {
        self.source == Source::Device || (self.source == Source::Hub && !self.configured)
    }

    /// Whether a list filtered by `query` shows this row: worktree folders
    /// stay out of the way until a search asks for them.
    pub fn listed(&self, query: &str) -> bool {
        if query.trim().is_empty() {
            !self.worktree
        } else {
            self.matches(query)
        }
    }

    pub fn matches(&self, query: &str) -> bool {
        let haystack = format!("{} {}", self.title(), self.path).to_lowercase();
        query
            .split_whitespace()
            .all(|term| haystack.contains(&term.to_lowercase()))
    }
}

/// A registry snapshot as the client keeps it (see [`registry`] for the
/// wire shape and [`crate::wire::dto::workspace::registry`] for the parse):
/// the hub's `projects` map, its legacy pin/recent arrays, which directories
/// have scripts or widgets configured, and the worktree root.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Registry {
    /// Assigned inside the per-hub write barrier; a higher one is newer.
    pub revision: u64,
    /// `projects`, by key, in the registry's order.
    pub projects: Vec<(String, RegistryEntry)>,
    /// Legacy `directories.favourites` (non-empty entries).
    pub favourites: Vec<String>,
    /// Legacy `directories.recent`, most recent first (non-empty entries).
    pub recent: Vec<String>,
    /// Directories with scripts or widgets configured.
    pub configured: Vec<String>,
    /// The saved commands of each directory that has some.
    pub commands: Vec<(String, project_commands::Saved)>,
    /// `agents.worktreeRoot`, trimmed; empty for the default.
    pub worktree_root: String,
}

/// One `projects` entry of a [`Registry`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RegistryEntry {
    /// Trimmed, non-empty.
    pub label: Option<String>,
    pub color: Option<u32>,
    pub icon: Option<String>,
    pub favicon: Option<String>,
    pub icon_file: Option<String>,
    /// `None` when the entry does not say (the legacy pins decide).
    pub favourite: Option<bool>,
    /// Epoch ms.
    pub last_opened: Option<i64>,
    pub git: GitSettings,
    pub setup: Vec<String>,
    /// Carries fields beyond pin/recency (or is not an object at all).
    pub configured: bool,
}

impl Registry {
    /// The display name for a directory (first non-empty `label` among its
    /// aliases, as [`list`] reads it), without building the whole list.
    pub fn label(&self, dir: &str) -> Option<String> {
        self.projects
            .iter()
            .filter(|(key, _)| same_dir(key, dir))
            .find_map(|(_, entry)| entry.label.clone())
    }
}

pub fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(path)
}

/// Up to two letters: the first of the first two words, or the first two
/// characters of a single word. `workspacer` → `WO`, `my-app` → `MA`.
pub fn initials(title: &str) -> String {
    let words: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let letters: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    letters.to_uppercase()
}

/// A stable hue in degrees for a path, so an uncoloured project keeps the
/// same tint everywhere it is drawn.
pub fn hue(path: &str) -> f32 {
    let hash = project_key(path)
        .bytes()
        .fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    (hash % 360) as f32
}

pub(crate) fn parse_color(value: &Value) -> Option<u32> {
    let hex = value.as_str()?.trim().strip_prefix('#')?;
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 0xf, (v >> 4) & 0xf, v & 0xf);
            Some((r * 17) << 16 | (g * 17) << 8 | (b * 17))
        }
        _ => None,
    }
}

/// Fields whose presence means the entry is only a pin/recency record.
pub(crate) const IDENTITY_ONLY: [&str; 2] = ["favourite", "lastOpened"];

/// The slice of `config.get` the client keeps: the registry, its legacy
/// arrays, and which directories have scripts/widgets configured. Plugin
/// settings and every other section stay on the hub.
pub fn registry(config: &Value) -> Value {
    let configured: Vec<Value> = ["scripts", "widgets"]
        .iter()
        .filter_map(|k| config[*k].as_object())
        .flatten()
        // What is left once every command of a folder is removed.
        .filter(|(_, entry)| entry.as_array().is_none_or(|list| !list.is_empty()))
        .map(|(k, _)| json!(project_key(k)))
        .collect();
    json!({
        "projects": config["projects"].as_object().cloned().unwrap_or_default(),
        "favourites": config["directories"]["favourites"].as_array().cloned().unwrap_or_default(),
        "recent": config["directories"]["recent"].as_array().cloned().unwrap_or_default(),
        "configured": configured,
        "commands": config[project_commands::SECTION].as_object().cloned().unwrap_or_default(),
        "worktreeRoot": config["agents"]["worktreeRoot"].as_str().map(str::trim).unwrap_or(""),
    })
}

/// The hub's default worktree root (`~/.workspacer/worktrees`), as a path
/// segment, so it is recognised even when the config names another root.
const DEFAULT_WORKTREES: &str = "/.workspacer/worktrees/";

/// Whether `path` is a checkout inside the hub's worktree root (the
/// configured `agents.worktreeRoot`, or the default one).
pub fn in_worktree_root(path: &str, root: &str) -> bool {
    let key = project_key(path);
    let root = project_key(root);
    (!root.is_empty()
        && key.len() > root.len() + 1
        && key.as_bytes()[root.len()] == b'/'
        && same_dir(&key[..root.len()], &root))
        || key.contains(DEFAULT_WORKTREES)
}

/// Where Claude Code's own `--worktree` checkouts live inside a repository.
const CLAUDE_WORKTREES: &str = "/.claude/worktrees/";

/// The repository a worktree checkout was made from, as far as its path says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeRepo {
    /// Claude Code's `<repo>/.claude/worktrees/<name>`: the repository's own
    /// directory is the path's prefix.
    Dir(String),
    /// The hub's `<worktreeRoot>/<repo name>/<slug>`: only the repository's
    /// directory NAME survives; `dir` is that name's folder under the root.
    Named { name: String, dir: String },
}

/// The repository behind a worktree checkout path, or `None` for a path
/// that is not one.
pub fn worktree_repo(path: &str, root: &str) -> Option<WorktreeRepo> {
    let key = project_key(path);
    if let Some(at) = key.find(CLAUDE_WORKTREES)
        && at > 0
        && key.len() > at + CLAUDE_WORKTREES.len()
    {
        return Some(WorktreeRepo::Dir(key[..at].to_owned()));
    }
    let root = project_key(root);
    let start = if !root.is_empty()
        && key.len() > root.len() + 1
        && key.as_bytes()[root.len()] == b'/'
        && same_dir(&key[..root.len()], &root)
    {
        root.len() + 1
    } else {
        key.find(DEFAULT_WORKTREES)? + DEFAULT_WORKTREES.len()
    };
    let name = key[start..].split('/').next().filter(|n| !n.is_empty())?;
    Some(WorktreeRepo::Named {
        name: name.to_owned(),
        dir: format!("{}{name}", &key[..start]),
    })
}

/// The project folder behind `path`: `path` itself unless it is a worktree
/// checkout nobody saved as a project, then the repository it was made from.
/// `None` when only the repository's name is known and no project has it.
pub fn repository_of(path: &str, rows: &[KnownProject], root: &str) -> Option<String> {
    let key = project_key(path);
    let saved = |row: &&KnownProject| row.source != Source::Sessions;
    if key.is_empty() {
        return None;
    }
    if rows
        .iter()
        .filter(saved)
        .any(|row| same_dir(row.path.as_str(), &key))
    {
        return Some(key);
    }
    match worktree_repo(&key, root) {
        None => Some(key),
        Some(WorktreeRepo::Dir(repo)) => Some(repo),
        // The likeliest of several same-named checkouts, as `list` orders them.
        Some(WorktreeRepo::Named { name, .. }) => rows
            .iter()
            .filter(|row| {
                basename(row.path.as_str()) == name
                    && worktree_repo(row.path.as_str(), root).is_none()
            })
            .max_by_key(|row| {
                (
                    row.source != Source::Sessions,
                    row.favourite,
                    row.last_opened,
                    row.live_sessions,
                    std::cmp::Reverse(row.path.clone()),
                )
            })
            .map(|row| row.path.to_string()),
    }
}

/// The project folder a session belongs to: a worktree checkout stands for
/// the folder its nearest ancestor outside one runs in, else for its
/// repository ([`repository_of`]).
pub fn session_project(
    sessions: &[Session],
    at: usize,
    rows: &[KnownProject],
    root: &str,
) -> Option<String> {
    let session = sessions.get(at)?;
    if !session.project_cwd.is_empty() {
        return Some(project_key(&session.project_cwd));
    }
    let cwd = session.cwd.as_str();
    if worktree_repo(cwd, root).is_some()
        && let Some(home) = crate::shell::navigation::ancestors(sessions, at)
            .into_iter()
            .map(|a| sessions[a].cwd.as_str())
            .find(|cwd| !cwd.is_empty() && worktree_repo(cwd, root).is_none())
    {
        return Some(project_key(home));
    }
    repository_of(cwd, rows, root)
}

fn upsert(rows: &mut Vec<KnownProject>, path: &str, source: Source) -> usize {
    if let Some(ix) = rows
        .iter()
        .position(|row| same_dir(row.path.as_str(), path))
    {
        return ix;
    }
    rows.push(KnownProject {
        path: project_key(path).into(),
        label: None,
        color: None,
        icon: None,
        favicon: None,
        icon_file: None,
        favourite: false,
        last_opened: None,
        sessions: 0,
        live_sessions: 0,
        source,
        worktree: false,
        configured: false,
        git: GitSettings::default(),
        setup: Vec::new(),
        commands: Default::default(),
    });
    rows.len() - 1
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// Every project this client can offer: pinned first, then the rest of the
/// registry and device bookmarks (most recently opened first), then
/// directories only the fleet knows, then worktree checkouts. A session in a
/// worktree counts toward the project its nearest non-worktree ancestor runs
/// in, else the project its repository is, so neither workers nor agents in
/// worktrees of their own each become a project.
pub fn list(
    registry: Option<&Registry>,
    sessions: &[Session],
    device: &[String],
) -> Vec<KnownProject> {
    let mut rows: Vec<KnownProject> = Vec::new();
    if let Some(registry) = registry {
        let legacy_favourites: Vec<String> =
            registry.favourites.iter().map(|f| project_key(f)).collect();
        let configured: Vec<String> = registry.configured.iter().map(|c| project_key(c)).collect();
        for (key, entry) in &registry.projects {
            if project_key(key).is_empty() {
                continue;
            }
            let ix = upsert(&mut rows, key, Source::Hub);
            let row = &mut rows[ix];
            row.label = row.label.clone().or_else(|| entry.label.clone());
            row.color = row.color.or(entry.color);
            row.icon = row.icon.clone().or_else(|| entry.icon.clone());
            row.favicon = row.favicon.clone().or_else(|| entry.favicon.clone());
            row.icon_file = row.icon_file.clone().or_else(|| entry.icon_file.clone());
            row.favourite |= entry
                .favourite
                .unwrap_or_else(|| legacy_favourites.iter().any(|f| same_dir(f, key)));
            row.last_opened = row.last_opened.max(entry.last_opened);
            if row.git == GitSettings::default() {
                row.git = entry.git.clone();
            }
            if row.setup.is_empty() {
                row.setup = entry.setup.clone();
            }
            row.configured |= entry.configured || configured.iter().any(|c| same_dir(c, key));
        }
        for path in &legacy_favourites {
            let ix = upsert(&mut rows, path, Source::Hub);
            if !registry.projects.iter().any(|(k, _)| same_dir(k, path)) {
                rows[ix].favourite = true;
            }
        }
        for (rank, path) in registry.recent.iter().enumerate() {
            let ix = upsert(&mut rows, path, Source::Hub);
            if rows[ix].last_opened.is_none() {
                rows[ix].last_opened = Some(-(rank as i64) - 1);
            }
        }
        for path in &configured {
            let ix = upsert(&mut rows, path, Source::Hub);
            rows[ix].configured = true;
        }
        for (path, commands) in &registry.commands {
            let ix = upsert(&mut rows, path, Source::Hub);
            rows[ix].commands.join(commands.clone());
        }
    }
    for path in device.iter().filter(|p| !p.trim().is_empty()) {
        upsert(&mut rows, path, Source::Device);
    }
    let worktree_root = registry.map_or("", |r| r.worktree_root.as_str());
    // Sessions outside worktrees first: their folders name repositories the
    // checkouts can then be counted under.
    let (trees, direct): (Vec<usize>, Vec<usize>) = (0..sessions.len())
        // A linked machine's folder is no project of this one.
        .filter(|&at| sessions[at].folder_here().is_some())
        .partition(|&at| worktree_repo(sessions[at].cwd.as_str(), worktree_root).is_some());
    for at in direct.into_iter().chain(trees) {
        let session = &sessions[at];
        let home = session_project(sessions, at, &rows, worktree_root)
            .unwrap_or_else(|| session.cwd.to_string());
        let ix = upsert(&mut rows, &home, Source::Sessions);
        if rows[ix].source == Source::Sessions && in_worktree_root(&home, worktree_root) {
            rows[ix].worktree = true;
        }
        rows[ix].sessions += 1;
        if !session.stopped() {
            rows[ix].live_sessions += 1;
        }
    }
    // Saved projects (registry or bookmark) outrank folders only sessions know.
    let tier = |row: &KnownProject| match row.source {
        Source::Hub | Source::Device => 0,
        Source::Sessions if !row.worktree => 1,
        Source::Sessions => 2,
    };
    rows.sort_by(|a, b| {
        b.favourite
            .cmp(&a.favourite)
            .then(tier(a).cmp(&tier(b)))
            .then(
                b.last_opened
                    .unwrap_or(i64::MIN)
                    .cmp(&a.last_opened.unwrap_or(i64::MIN)),
            )
            .then(b.live_sessions.cmp(&a.live_sessions))
            .then(b.sessions.cmp(&a.sessions))
            .then_with(|| a.title().to_lowercase().cmp(&b.title().to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    rows
}

/// An emoji is often several code points; this bounds what an icon holds.
pub const MAX_ICON_CHARS: usize = 8;
pub const MAX_LABEL_CHARS: usize = 80;

/// A project's display identity, in the registry's own fields (the desktop's
/// `ProjectIdentity`): `label`, `icon` (emoji or letters), `favicon` (the URL
/// given) and `iconFile` (the hub's downloaded copy). Empty means unset; an
/// unset field is removed from the entry rather than stored as `""`, so an
/// entry left with only a pin stays forgettable. `color` and every other
/// field are preserved untouched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub label: String,
    pub icon: String,
    pub favicon: String,
    pub icon_file: String,
}

impl Identity {
    const FIELDS: [&'static str; 4] = ["label", "icon", "favicon", "iconFile"];

    fn values(&self) -> [&str; 4] {
        [&self.label, &self.icon, &self.favicon, &self.icon_file]
    }

    fn apply(&self, object: &mut serde_json::Map<String, Value>) {
        for (field, value) in Self::FIELDS.iter().zip(self.values()) {
            if value.is_empty() {
                object.remove(*field);
            } else {
                object.insert((*field).into(), json!(value));
            }
        }
    }

    fn held(&self, entry: &Value) -> bool {
        Self::FIELDS
            .iter()
            .zip(self.values())
            .all(|(field, value)| entry[*field].as_str().unwrap_or("") == value)
    }

    /// Trimmed and checked; the error is the user's to fix.
    pub fn normalized(&self) -> Result<Self> {
        let out = Self {
            label: self.label.trim().to_owned(),
            icon: self.icon.trim().to_owned(),
            favicon: self.favicon.trim().to_owned(),
            icon_file: self.icon_file.trim().to_owned(),
        };
        ensure!(
            out.label.chars().count() <= MAX_LABEL_CHARS,
            "Use a name of at most {MAX_LABEL_CHARS} characters"
        );
        ensure!(
            out.icon.chars().count() <= MAX_ICON_CHARS && !out.icon.contains(char::is_whitespace),
            "Use an emoji or one or two letters for the icon"
        );
        ensure!(
            out.favicon.is_empty()
                || ((out.favicon.starts_with("https://") || out.favicon.starts_with("http://"))
                    && out.favicon.len() <= 2048
                    && !out.favicon.contains(char::is_whitespace)),
            "The icon URL must be an http(s) address"
        );
        ensure!(
            out.icon_file.is_empty()
                || (out.icon_file.len() <= 64
                    && out
                        .icon_file
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.')),
            "The hub returned an unusable icon file name"
        );
        Ok(out)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Patch {
    /// Pin (`true`) or unpin. Writes an explicit boolean so a legacy pin can
    /// be undone without rewriting the legacy array.
    Pin(bool),
    /// Record that the project was just used, at this epoch ms.
    Touch(i64),
    /// Forget a pin/recency-only entry. Refused for configured projects.
    Remove,
    /// Set the project's name and icon on every alias of the directory.
    Identity(Identity),
    /// Set the project's git settings on every alias of the directory.
    Git(GitSettings),
    /// The commands a new worktree is set up with, on every alias of the
    /// directory. The hub takes them from its owner only. `was` is what the
    /// form was opened on: commands somebody changed since are kept.
    Setup {
        was: Vec<String>,
        commands: Vec<String>,
    },
    /// The project's saved commands, owner only and checked like the above.
    Commands {
        was: Vec<ProjectCommand>,
        commands: Vec<ProjectCommand>,
    },
    /// Several of the above in one save.
    Settings(Vec<Patch>),
}

/// The registry key of [`Patch::Setup`].
const SETUP: &str = "worktreeSetup";

/// An entry's setup commands, as the hub reads them.
pub(crate) fn setup_commands(entry: &Value) -> Vec<String> {
    strings(&entry[SETUP])
        .map(|command| command.trim().to_owned())
        .collect()
}

/// The commands typed one per line.
pub fn parse_setup(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Patch {
    /// Change the fields of one registry entry.
    fn apply(&self, entry: &mut Map<String, Value>, latest: Option<i64>) {
        match self {
            Patch::Pin(pinned) => {
                entry.insert("favourite".into(), json!(pinned));
            }
            Patch::Touch(now) => {
                let at = latest.unwrap_or(*now).max(*now);
                entry.insert("lastOpened".into(), json!(at));
            }
            Patch::Identity(identity) => identity.apply(entry),
            Patch::Git(git) => git.apply(entry),
            Patch::Setup { commands, .. } if commands.is_empty() => {
                entry.remove(SETUP);
            }
            Patch::Setup { commands, .. } => {
                entry.insert(SETUP.into(), json!(commands));
            }
            Patch::Settings(changes) => changes.iter().for_each(|c| c.apply(entry, latest)),
            // In a section of their own; see `patch`.
            Patch::Commands { .. } => {}
            // Takes the whole entry away; see `patch`.
            Patch::Remove => {}
        }
    }

    /// Whether a saved registry entry holds the change.
    fn held(&self, entry: &Value) -> bool {
        match self {
            Patch::Pin(pinned) => entry["favourite"].as_bool() == Some(*pinned),
            Patch::Touch(now) => entry["lastOpened"]
                .as_f64()
                .is_some_and(|at| at >= *now as f64),
            Patch::Identity(identity) => identity.held(entry),
            Patch::Git(git) => GitSettings::parse(&entry["git"]) == *git,
            Patch::Setup { commands, .. } => setup_commands(entry) == *commands,
            // See `verify`.
            Patch::Commands { .. } => true,
            Patch::Settings(changes) => changes.iter().all(|c| c.held(entry)),
            Patch::Remove => false,
        }
    }

    /// Whether the hub's `entries` for the project hold other setup commands
    /// than the ones this change was made on.
    fn outdated(&self, entries: &[&Value]) -> bool {
        match self {
            Patch::Setup { was, .. } => {
                let mut held = entries.iter().map(|entry| setup_commands(entry));
                let found = held.clone().any(|commands| !commands.is_empty());
                held.any(|commands| !commands.is_empty() && commands != *was)
                    || found == was.is_empty()
            }
            Patch::Settings(changes) => changes.iter().any(|c| c.outdated(entries)),
            _ => false,
        }
    }

    /// The change to the project's saved commands, before and after.
    fn commands(&self) -> Option<(&[ProjectCommand], &[ProjectCommand])> {
        match self {
            Patch::Commands { was, commands } => Some((was, commands)),
            Patch::Settings(changes) => changes.iter().find_map(Patch::commands),
            _ => None,
        }
    }

    fn sets_up(&self) -> bool {
        match self {
            Patch::Setup { .. } => true,
            Patch::Settings(changes) => changes.iter().any(Patch::sets_up),
            _ => false,
        }
    }
}

/// The `config.save` patch for one project change, built against the hub's
/// current config. Returns the WHOLE `projects` map because the hub replaces
/// it wholesale.
pub fn patch(config: &Value, dir: &str, change: &Patch) -> Result<Value> {
    ensure!(
        absolute_directory(dir),
        "Enter an absolute project directory on the hub's machine"
    );
    let mut projects = config["projects"].as_object().cloned().unwrap_or_default();
    let key = resolve_key(&projects, dir);
    let mut partial = json!({});
    match change {
        Patch::Remove => {
            let registry = registry(config);
            let configured = strings(&registry["configured"]).any(|c| same_dir(c, dir));
            let protected = projects
                .iter()
                .filter(|(k, _)| same_dir(k, dir))
                .any(|(_, entry)| {
                    entry
                        .as_object()
                        .is_none_or(|m| m.keys().any(|k| !IDENTITY_ONLY.contains(&k.as_str())))
                });
            if configured || protected {
                bail!(
                    "This project has settings on the hub; manage it in Workspacer Settings → Projects"
                );
            }
            projects.retain(|k, _| !same_dir(k, dir));
            // A forgotten directory would otherwise reappear from the legacy
            // arrays, which are the one thing a removal must still rewrite.
            for list in ["recent", "favourites"] {
                if let Some(paths) = config["directories"][list].as_array() {
                    let kept: Vec<Value> = paths
                        .iter()
                        .filter(|p| p.as_str().is_none_or(|p| !same_dir(p, &key)))
                        .cloned()
                        .collect();
                    if kept.len() != paths.len() {
                        partial["directories"][list] = Value::Array(kept);
                    }
                }
            }
        }
        _ => {
            // Keep every imported alias and its metadata; update only the
            // identity field on all aliases so list/readback cannot disagree.
            let mut keys: Vec<String> = projects
                .keys()
                .filter(|k| same_dir(k, dir))
                .cloned()
                .collect();
            if keys.is_empty() {
                keys.push(key.clone());
            }
            let entries: Vec<&Value> = keys.iter().filter_map(|k| projects.get(k)).collect();
            ensure!(
                !change.outdated(&entries),
                "The setup commands were changed on the hub since this page read them. Refresh the Projects page, then open this project's settings again."
            );
            if let Some((was, commands)) = change.commands() {
                let held = project_commands::of(config, dir);
                ensure!(
                    !held.odd && held.commands == was,
                    "The project's commands were changed on the hub since this page read them. Refresh the Projects page, then open this project's settings again."
                );
                partial[project_commands::SECTION] = project_commands::patch(config, dir, commands);
            }
            let latest = keys
                .iter()
                .filter_map(|k| {
                    projects
                        .get(k)
                        .and_then(|e| e["lastOpened"].as_f64())
                        .map(|ms| ms as i64)
                })
                .max();
            for key in keys {
                let entry = projects.entry(key).or_insert_with(|| json!({}));
                ensure!(
                    entry.is_object(),
                    "The hub's entry for this project is not editable"
                );
                change.apply(entry.as_object_mut().expect("checked above"), latest);
            }
        }
    }
    partial["projects"] = Value::Object(projects);
    Ok(partial)
}

/// Whether the config the hub returned actually holds the change. The hub
/// answers a save it skipped (lock held, write failed) with the unchanged
/// config, so success is read back rather than assumed.
pub fn verify(saved: &Value, dir: &str, change: &Patch) -> Result<()> {
    let projects = saved["projects"].as_object().cloned().unwrap_or_default();
    let entries: Vec<&Value> = projects
        .iter()
        .filter(|(k, _)| same_dir(k, dir))
        .map(|(_, v)| v)
        .collect();
    let held = match change {
        // Every normalized map alias and legacy trace must be absent.
        Patch::Remove => {
            entries.is_empty()
                && ["favourites", "recent"]
                    .iter()
                    .all(|list| strings(&saved["directories"][*list]).all(|p| !same_dir(p, dir)))
        }
        _ => !entries.is_empty() && entries.iter().all(|entry| change.held(entry)),
    };
    if held && let Some((_, commands)) = change.commands() {
        let whole = matches!(change, Patch::Commands { .. });
        ensure!(
            project_commands::of(saved, dir).commands == commands,
            "The hub {}. Only its owner can change a project's commands, or its config may be locked by another writer; try again.",
            if whole {
                "did not save this change"
            } else {
                "saved the rest, but not the commands"
            }
        );
    }
    if let Patch::Settings(changes) = change
        && !held
        && !entries.is_empty()
        && changes
            .iter()
            .all(|c| c.sets_up() || entries.iter().all(|entry| c.held(entry)))
    {
        bail!(
            "The hub saved the rest, but not the setup commands: only its owner can change those."
        );
    }
    ensure!(
        held || !change.sets_up(),
        "The hub did not save this change. Only its owner can change setup commands, or its config may be locked by another writer; try again."
    );
    ensure!(
        held,
        "The hub did not save this change. Its config may be locked by another writer; try again."
    );
    Ok(())
}

/// What the hub reported about a directory before launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inspection {
    Missing(String),
    Repository {
        branch: Option<String>,
        changes: usize,
        /// Commits its upstream has that it lacks, as last fetched.
        behind: u64,
        /// No commit yet: there is nothing for a worktree to start from.
        unborn: bool,
    },
    NotRepository,
    /// The folder exists but git could not be read (git missing, permissions).
    GitUnknown(String),
}

pub fn parse_inspection(value: &Value) -> Option<Inspection> {
    if value["exists"] == false {
        return Some(Inspection::Missing(
            value["error"]
                .as_str()
                .unwrap_or("Folder not found")
                .to_owned(),
        ));
    }
    if value["exists"] != true {
        return None;
    }
    if let Some(git) = value.get("git").filter(|g| g.is_object()) {
        return Some(Inspection::Repository {
            branch: git["branch"].as_str().map(Into::into),
            changes: git["changes"].as_u64().unwrap_or(0) as usize,
            behind: git["behind"].as_u64().unwrap_or(0),
            unborn: git["unborn"] == true,
        });
    }
    let error = value["gitError"].as_str().unwrap_or_default();
    Some(if crate::workspace::git::not_a_repository(error) {
        Inspection::NotRepository
    } else {
        Inspection::GitUnknown(error.to_owned())
    })
}

/// One directory listing from the hub, for browsing a remote filesystem.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub path: String,
    pub parent: String,
    pub home: String,
    pub dirs: Vec<String>,
}

pub fn parse_listing(value: &Value) -> Option<Listing> {
    let text = |k: &str| value[k].as_str().unwrap_or_default().to_owned();
    let path = text("path");
    (!path.is_empty()).then(|| Listing {
        parent: text("parent"),
        home: text("home"),
        dirs: strings(&value["dirs"]).take(2000).map(Into::into).collect(),
        path,
    })
}

/// A child directory of a listing, joined with the hub's own separator.
pub fn child(parent: &str, name: &str) -> String {
    let sep = if parent.contains('\\') && !parent.contains('/') {
        '\\'
    } else {
        '/'
    };
    if parent.ends_with(['/', '\\']) {
        format!("{parent}{name}")
    } else {
        format!("{parent}{sep}{name}")
    }
}

/// Downloaded project icons by file name: each a small PNG, or `None` where
/// it could not be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Icons(pub std::collections::BTreeMap<String, Option<std::sync::Arc<Vec<u8>>>>);

/// One directory on a session's machine (`fs.listEntries`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirListing {
    /// The hub echoed `includeIgnored`: git-ignored entries are listed.
    pub include_ignored: bool,
    pub entries: Vec<DirEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    /// Git tracks it; `None` when the hub could not tell.
    pub tracked: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, cwd: &str, stopped: bool) -> Session {
        let mut s = Session {
            id: id.into(),
            cwd: cwd.into(),
            ..Default::default()
        };
        if stopped {
            s.mode = Some("stopped".into());
        }
        s
    }

    #[test]
    fn keys_match_the_desktop_registry_and_keep_roots() {
        assert_eq!(project_key("/work/app/"), "/work/app");
        assert_eq!(project_key("C:\\Work\\App\\"), "C:/Work/App");
        assert_eq!(project_key("/"), "/");
        assert_eq!(project_key("C:\\"), "C:/");
        assert_eq!(project_key(""), "");
        assert!(same_dir("C:\\Work\\App", "c:/work/app"));
        assert!(
            !same_dir("/work/App", "/work/app"),
            "POSIX case is significant"
        );
        let map: Map<String, Value> =
            serde_json::from_value(json!({"C:/Work/App": {"label":"App"}})).unwrap();
        assert_eq!(resolve_key(&map, "c:\\work\\app"), "C:/Work/App");
        assert_eq!(resolve_key(&map, "/work/app"), "/work/app");
    }

    #[test]
    fn list_unions_registry_legacy_device_and_fleet_in_a_useful_order() {
        let config = json!({
            "projects": {
                "/work/api": {"lastOpened": 2000, "label": "API", "color": "#336699"},
                "/work/web": {"lastOpened": 3000},
                "/work/old": {"favourite": false},
                "/work/pinned": {"favourite": true, "lastOpened": 10}
            },
            "directories": {"favourites": ["/work/old", "/work/legacy-pin/"], "recent": ["/work/recent-a", "/work/recent-b"]},
            "scripts": {"/work/web": {"build": "make"}},
            "plugins": {"secret-looking": "stays on the hub"}
        });
        let registry = registry(&config);
        assert!(registry.get("plugins").is_none());
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&registry)),
            &[
                session("a", "/work/web", false),
                session("b", "/fleet/only", false),
                session("c", "/work/web", true),
            ],
            &["/device/bookmark".into(), "/work/api".into()],
        );
        let order: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            order,
            [
                "/work/pinned",
                "/work/legacy-pin",
                "/work/web",
                "/work/api",
                "/work/recent-a",
                "/work/recent-b",
                // Saved but never opened: alphabetical by title.
                "/device/bookmark",
                "/work/old",
                // Known only to the fleet: after every saved project.
                "/fleet/only",
            ]
        );
        let web = &rows[2];
        assert_eq!((web.sessions, web.live_sessions), (2, 1));
        assert!(web.configured, "scripts make a project configured");
        assert!(!web.removable());
        let api = &rows[3];
        assert_eq!(api.title(), "API");
        assert_eq!(api.color, Some(0x336699));
        assert_eq!(
            api.source,
            Source::Hub,
            "device duplicate folds into the hub entry"
        );
        assert!(api.configured, "a label is configuration");
        assert!(!rows[7].favourite, "explicit false shadows a legacy pin");
        assert!(rows[7].removable());
        assert_eq!(rows[6].source, Source::Device);
        assert_eq!(rows[8].source, Source::Sessions);
        assert!(!rows[8].removable());
        assert!(
            rows.iter()
                .find(|r| r.path == "/work/api")
                .unwrap()
                .matches("api work")
        );
        assert!(!rows[0].matches("api"));
    }

    #[test]
    fn list_without_a_registry_still_offers_device_and_fleet_projects() {
        let rows = list(
            None,
            &[session("a", "/fleet/x", false)],
            &["/device/y".into()],
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].path, "/device/y",
            "a saved bookmark outranks a folder only the fleet knows"
        );
    }

    #[test]
    fn worktree_sessions_count_toward_their_project_and_list_last() {
        let child = |id: &str, cwd: &str, parent: &str| Session {
            parent_session_id: parent.into(),
            ..session(id, cwd, false)
        };
        let trees = "/home/u/.workspacer/worktrees/app";
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&registry(
                &json!({"projects": {"/work/app": {"lastOpened": 1}}}),
            ))),
            &[
                session("lead", "/work/app", false),
                child("w1", &format!("{trees}/feat-a"), "lead"),
                // A worker of a worker still lands on the lead's project.
                child("w2", &format!("{trees}/feat-b"), "w1"),
                // No ancestor: the repository's name says which project.
                session("solo", &format!("{trees}/feat-c"), true),
                // Nobody knows this repository: its own row, flagged.
                session("lost", "/home/u/.workspacer/worktrees/gone/loose", false),
                session("fleet", "/fleet/live", false),
            ],
            &[],
        );
        let order: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            order,
            [
                "/work/app",
                "/fleet/live",
                "/home/u/.workspacer/worktrees/gone/loose"
            ]
        );
        assert_eq!((rows[0].sessions, rows[0].live_sessions), (4, 3));
        assert!(!rows[0].worktree && !rows[1].worktree && rows[2].worktree);
        assert!(!rows[2].listed(""), "worktrees wait for a search");
        assert!(rows[2].listed("loose") && rows[1].listed(""));

        // A configured root is recognised as well as the default one.
        let custom = registry(&json!({"agents": {"worktreeRoot": "/trees/"}}));
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&custom)),
            &[session("t", "/trees/app/x", false)],
            &[],
        );
        assert!(rows[0].worktree);
        assert!(!in_worktree_root("/trees", "/trees"));
        assert!(!in_worktree_root("/treesx/a", "/trees"));
    }

    #[test]
    fn a_worktree_stands_for_its_repository() {
        let trees = "/home/u/.workspacer/worktrees";
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&registry(&json!({
                "projects": {
                    "/old/app": {"lastOpened": 1},
                    "/work/app": {"lastOpened": 2},
                    "/home/u/.workspacer/worktrees/app/kept": {"lastOpened": 3},
                }
            })))),
            &[session("s", "/src/lib", false)],
            &[],
        );
        let of = |path: &str| repository_of(path, &rows, "");
        assert_eq!(
            of(&format!("{trees}/app/x")).as_deref(),
            Some("/work/app"),
            "the most recently opened of two"
        );
        assert_eq!(of(&format!("{trees}/lib/x")).as_deref(), Some("/src/lib"));
        assert_eq!(of(&format!("{trees}/gone/x")), None);
        assert_eq!(of("/r/web/.claude/worktrees/x").as_deref(), Some("/r/web"));
        let kept = format!("{trees}/app/kept");
        assert_eq!(of(&kept).as_deref(), Some(kept.as_str()), "saved by hand");
        assert_eq!(of("/work/new/").as_deref(), Some("/work/new"));
        assert_eq!(of(""), None);
    }

    #[test]
    fn patches_send_the_whole_map_and_preserve_other_projects() {
        let config = json!({"projects": {
            "/keep": {"label": "Keep", "workflowId": "wf"},
            "C:/Work/App": {"lastOpened": 1}
        }});
        let pin = patch(&config, "c:\\work\\app", &Patch::Pin(true)).unwrap();
        assert_eq!(pin["projects"]["/keep"]["workflowId"], "wf");
        assert_eq!(
            pin["projects"]["C:/Work/App"],
            json!({"lastOpened": 1, "favourite": true})
        );
        assert!(pin.get("directories").is_none());
        let touch = patch(&config, "/new/project/", &Patch::Touch(42)).unwrap();
        assert_eq!(touch["projects"]["/new/project"]["lastOpened"], 42);
        assert!(patch(&config, "relative", &Patch::Pin(true)).is_err());
        assert!(
            patch(&config, "/keep", &Patch::Remove).is_err(),
            "configured entries stay"
        );
    }

    #[test]
    fn remove_forgets_identity_only_entries_and_their_legacy_traces() {
        let config = json!({
            "projects": {"/gone": {"favourite": true, "lastOpened": 5}, "/other": {}},
            "directories": {"recent": ["/gone/", "/other"], "favourites": ["/x"]},
            "widgets": {"/boarded": {}}
        });
        let removed = patch(&config, "/gone", &Patch::Remove).unwrap();
        assert!(removed["projects"].get("/gone").is_none());
        assert!(removed["projects"].get("/other").is_some());
        assert_eq!(removed["directories"]["recent"], json!(["/other"]));
        assert!(
            removed["directories"].get("favourites").is_none(),
            "untouched arrays are not rewritten"
        );
        assert!(patch(&config, "/boarded", &Patch::Remove).is_err());
    }

    #[test]
    fn verify_refuses_a_save_the_hub_silently_skipped() {
        let before = json!({"projects": {}});
        let change = Patch::Pin(true);
        assert!(verify(&before, "/a", &change).is_err());
        let after = json!({"projects": {"/a": {"favourite": true}}});
        assert!(verify(&after, "/a/", &change).is_ok());
        assert!(verify(&after, "/a", &Patch::Remove).is_err());
        assert!(verify(&before, "/a", &Patch::Remove).is_ok());
        // A legacy trace (any spelling) still lists the project: not removed.
        for list in ["favourites", "recent"] {
            let legacy = json!({"projects": {}, "directories": {list: ["/a/"]}});
            assert!(verify(&legacy, "/a", &Patch::Remove).is_err(), "{list}");
        }
        assert!(
            verify(
                &json!({"projects":{"/a":{"lastOpened":7.0}}}),
                "/a",
                &Patch::Touch(7)
            )
            .is_ok()
        );
    }

    /// The hub answers a save it skipped with the unchanged config. A
    /// legacy-only project has no map entry even then, so absence from the
    /// map alone is no proof; the project must be gone from what it lists.
    #[test]
    fn legacy_only_removal_is_verified_against_every_legacy_trace() {
        let config = json!({
            "projects": {"/keep": {"label": "Keep", "favourite": true}},
            "directories": {"favourites": ["/legacy", "/keep"], "recent": ["/legacy/", "/other"]},
            "plugins": {"x": 1}
        });
        let listed = |c: &Value| {
            list(
                Some(&crate::wire::dto::workspace::registry(&registry(c))),
                &[],
                &[],
            )
            .iter()
            .any(|p| p.path == "/legacy")
        };
        assert!(listed(&config));
        let partial = patch(&config, "/legacy", &Patch::Remove).unwrap();
        assert_eq!(partial["directories"]["favourites"], json!(["/keep"]));
        assert_eq!(partial["directories"]["recent"], json!(["/other"]));
        assert_eq!(partial["projects"]["/keep"], config["projects"]["/keep"]);

        // Skipped save: the hub returns the config it already had.
        let refused = verify(&config, "/legacy", &Patch::Remove).unwrap_err();
        assert!(refused.to_string().contains("did not save"), "{refused}");

        // Applied save, as the hub's merge_patch would leave it.
        let mut saved = config.clone();
        saved["projects"] = partial["projects"].clone();
        saved["directories"] = partial["directories"].clone();
        assert!(verify(&saved, "/legacy", &Patch::Remove).is_ok());
        assert!(!listed(&saved));
        assert_eq!(saved["projects"]["/keep"]["label"], "Keep");
        assert_eq!(saved["plugins"], config["plugins"]);

        // A half-applied save (map written, a legacy array not) is refused too.
        let mut partial_save = saved.clone();
        partial_save["directories"]["recent"] = json!(["/legacy"]);
        assert!(verify(&partial_save, "/legacy", &Patch::Remove).is_err());

        // Configured metadata is never forgotten from here, legacy or not.
        let protected = json!({
            "projects": {},
            "directories": {"favourites": ["/scripted"]},
            "scripts": {"/scripted": {"build": "make"}}
        });
        assert!(patch(&protected, "/scripted", &Patch::Remove).is_err());
    }

    #[test]
    fn imported_aliases_remove_every_trace_and_verify_skipped_saves() {
        for (path, aliases) in [
            ("/a", vec!["/a", "/a/", "/a//"]),
            (
                "c:/work/app",
                vec!["C:\\Work\\App\\", "c:/work/app/", "C:/WORK/App"],
            ),
            (
                "//host/share/app",
                vec!["\\\\HOST\\share\\app\\", "//host/share/app/"],
            ),
        ] {
            let mut config = json!({"projects":{"/keep":{"label":"Keep"}},
                "directories":{"recent":aliases,"favourites":aliases}});
            for alias in &aliases {
                config["projects"][*alias] = json!({"lastOpened":5});
            }
            assert!(verify(&config, path, &Patch::Remove).is_err());
            let removed = patch(&config, path, &Patch::Remove).unwrap();
            assert_eq!(removed["projects"], json!({"/keep":{"label":"Keep"}}));
            assert!(verify(&removed, path, &Patch::Remove).is_ok());
            let mut half = removed.clone();
            half["projects"][aliases[0]] = json!({});
            assert!(verify(&half, path, &Patch::Remove).is_err());
        }
    }

    /// Renaming a project and giving it an icon writes the desktop's own
    /// fields on every alias, keeps colour/workflow/pins, removes cleared
    /// fields instead of storing "", and is verified on readback.
    #[test]
    fn identity_edits_write_registry_fields_on_every_alias() {
        let config = json!({"projects": {
            "/a":{"label":"Old","color":"#336699","favourite":true},
            "/a/":{"workflowId":"wf","iconFile":"stale.png","favicon":"https://old.example/x.png"},
            "/b":{"label":"Other"}
        }});
        let identity = Identity {
            label: "  App  ".into(),
            icon: "🦀".into(),
            favicon: "https://example.com/favicon.ico".into(),
            icon_file: "0123456789abcdef0123456789abcdef.png".into(),
        }
        .normalized()
        .unwrap();
        assert_eq!(identity.label, "App");
        let change = Patch::Identity(identity.clone());
        assert!(verify(&config, "/a", &change).is_err(), "not saved yet");
        let saved = patch(&config, "/a", &change).unwrap();
        for alias in ["/a", "/a/"] {
            let entry = &saved["projects"][alias];
            assert_eq!(entry["label"], "App");
            assert_eq!(entry["icon"], "🦀");
            assert_eq!(entry["favicon"], "https://example.com/favicon.ico");
            assert_eq!(entry["iconFile"], "0123456789abcdef0123456789abcdef.png");
        }
        assert_eq!(saved["projects"]["/a"]["color"], "#336699");
        assert_eq!(saved["projects"]["/a"]["favourite"], true);
        assert_eq!(saved["projects"]["/a/"]["workflowId"], "wf");
        assert_eq!(saved["projects"]["/b"], json!({"label":"Other"}));
        assert!(verify(&saved, "/a", &change).is_ok());
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&registry(&saved))),
            &[],
            &[],
        );
        let app = rows.iter().find(|r| r.path == "/a").unwrap();
        assert_eq!((app.title(), app.mark().as_str()), ("App", "🦀"));
        assert_eq!(app.identity(), identity);
        // A ZWJ emoji stays whole; a long string is cut to two characters.
        let family = KnownProject {
            icon: Some("👩‍💻".into()),
            ..app.clone()
        };
        assert_eq!(family.mark(), "👩‍💻");
        // Reset removes the fields; colour and the pin remain, and an entry
        // left with only a pin is forgettable again.
        let reset = Patch::Identity(Identity::default());
        let cleared = patch(&saved, "/a", &reset).unwrap();
        assert_eq!(
            cleared["projects"]["/a"],
            json!({"color":"#336699","favourite":true})
        );
        assert_eq!(cleared["projects"]["/a/"], json!({"workflowId":"wf"}));
        assert!(verify(&cleared, "/a", &reset).is_ok());
        assert!(verify(&saved, "/a", &reset).is_err());
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&registry(&cleared))),
            &[],
            &[],
        );
        let app = rows.iter().find(|r| r.path == "/a").unwrap();
        assert_eq!((app.title(), app.mark().as_str()), ("a", "A"));
        // A skipped save (the hub answered with the old config) is an error.
        assert!(verify(&config, "/a", &change).is_err());
        for bad in [
            Identity {
                label: "x".repeat(81),
                ..Default::default()
            },
            Identity {
                icon: "too long icon".into(),
                ..Default::default()
            },
            Identity {
                favicon: "file:///etc/passwd".into(),
                ..Default::default()
            },
            Identity {
                icon_file: "../x.png".into(),
                ..Default::default()
            },
        ] {
            assert!(bad.normalized().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn setup_commands_change_one_project_and_leave_the_rest_of_the_registry() {
        let config = json!({"projects": {
            "/a":{"label":"App","worktreeSetup":[" npm ci ","", "script:deps"]},
            "/a/":{"workflowId":"wf"},
            "/b":{"worktreeSetup":["make"],"futureField":{"x":1}},
        }});
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&registry(&config))),
            &[],
            &[],
        );
        assert_eq!(rows[0].setup, ["npm ci", "script:deps"]);
        let change = Patch::Setup {
            was: rows[0].setup.clone(),
            commands: parse_setup("npm ci\n\n  npm run build\n"),
        };
        let saved = patch(&config, "/a", &change).unwrap();
        for alias in ["/a", "/a/"] {
            assert_eq!(
                saved["projects"][alias]["worktreeSetup"],
                json!(["npm ci", "npm run build"])
            );
        }
        assert_eq!(saved["projects"]["/a"]["label"], "App");
        assert_eq!(saved["projects"]["/a/"]["workflowId"], "wf");
        assert_eq!(saved["projects"]["/b"], config["projects"]["/b"]);
        verify(&saved, "/a", &change).unwrap();
        let refused = verify(&config, "/a", &change).unwrap_err();
        assert!(refused.to_string().contains("owner"), "{refused}");
        // With a name in the same save, which the hub took from anyone.
        let named = Patch::Settings(vec![
            Patch::Identity(Identity {
                label: "Shop".into(),
                ..Default::default()
            }),
            change.clone(),
        ]);
        let mut half = config.clone();
        for alias in ["/a", "/a/"] {
            half["projects"][alias]["label"] = json!("Shop");
        }
        let refused = verify(&half, "/a", &named).unwrap_err().to_string();
        assert!(refused.contains("saved the rest"), "{refused}");
        let refused = verify(&config, "/a", &named).unwrap_err().to_string();
        assert!(refused.contains("did not save this change"), "{refused}");
        // None: the key goes, not an empty list.
        let none = Patch::Setup {
            was: parse_setup("npm ci\nnpm run build"),
            commands: vec![],
        };
        let cleared = patch(&saved, "/a", &none).unwrap();
        assert_eq!(cleared["projects"]["/a"], json!({"label": "App"}));
        verify(&cleared, "/a", &none).unwrap();
        // Changed, removed or added since the form was opened: kept.
        for (hub, was) in [
            (&config, "npm ci"),
            (&config, ""),
            (&saved, "npm ci\nscript:deps"),
            (&cleared, "npm ci"),
        ] {
            let stale = Patch::Setup {
                was: parse_setup(was),
                commands: vec!["make".into()],
            };
            for stale in [stale.clone(), Patch::Settings(vec![stale])] {
                let refused = patch(hub, "/a", &stale).unwrap_err().to_string();
                assert!(refused.contains("changed on the hub"), "{refused}");
            }
        }
    }

    #[test]
    fn saved_commands_change_one_folder_and_only_as_last_read() {
        let command = |name: &str, command: &str| ProjectCommand::new(name, command);
        let config = json!({
            "projects": {"/a": {"label": "App"}, "/b": {"label": "Other"}},
            "scripts": {"/a/": [{"name": "dev", "command": "npm run dev"}], "/gone": [],
                "/only": [{"name": "x", "command": "y"}]},
        });
        let read = registry(&config);
        assert_eq!(read["configured"], json!(["/a", "/only"]));
        let read = crate::wire::dto::workspace::registry(&read);
        let rows = list(Some(&read), &[], &[]);
        let row = |path: &str| rows.iter().find(|r| r.path.as_str() == path);
        assert_eq!(
            row("/a").unwrap().commands.commands,
            [command("dev", "npm run dev")]
        );
        assert_eq!(row("/only").unwrap().commands.commands.len(), 1);
        assert!(row("/b").unwrap().commands == Default::default() && row("/gone").is_none());

        let change = Patch::Commands {
            was: vec![command("dev", "npm run dev")],
            commands: vec![command("dev", "npm start"), command("test", "npm test")],
        };
        let partial = patch(&config, "/a", &change).unwrap();
        assert_eq!(
            partial["scripts"],
            json!({"/a/": [{"name": "dev", "command": "npm start"}, {"name": "test", "command": "npm test"}]})
        );
        assert_eq!(partial["projects"], config["projects"]);
        verify(&partial, "/a", &change).unwrap();
        // The hub drops the section from anyone but its owner.
        let refused = verify(&config, "/a", &change).unwrap_err().to_string();
        assert!(refused.contains("did not save this change") && refused.contains("owner"));
        let named = Patch::Settings(vec![
            Patch::Identity(Identity {
                label: "Shop".into(),
                ..Default::default()
            }),
            change,
        ]);
        let mut half = config.clone();
        half["projects"]["/a"]["label"] = json!("Shop");
        let refused = verify(&half, "/a", &named).unwrap_err().to_string();
        assert!(refused.contains("saved the rest"), "{refused}");
        // Changed since the form was opened: kept.
        let stale = Patch::Commands {
            was: vec![],
            commands: vec![],
        };
        for stale in [stale.clone(), Patch::Settings(vec![stale])] {
            let refused = patch(&config, "/a", &stale).unwrap_err().to_string();
            assert!(refused.contains("changed on the hub"), "{refused}");
        }
    }

    #[test]
    fn git_settings_write_every_alias_keep_unknown_fields_and_clear_back_to_automatic() {
        let config = json!({"projects": {
            "/a":{"label":"App","git":{"provider":"github","futureField":1}},
            "/a/":{"workflowId":"wf"},
        }});
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&registry(&config))),
            &[],
            &[],
        );
        assert_eq!(rows[0].git.provider, "github");
        let git = GitSettings {
            provider: "azure-devops".into(),
            remote: " upstream ".into(),
        }
        .normalized()
        .unwrap();
        let change = Patch::Git(git.clone());
        let saved = patch(&config, "/a", &change).unwrap();
        assert_eq!(
            saved["projects"]["/a"]["git"],
            json!({"provider":"azure-devops","remote":"upstream","futureField":1})
        );
        assert_eq!(saved["projects"]["/a/"]["git"]["remote"], "upstream");
        assert_eq!(saved["projects"]["/a/"]["workflowId"], "wf");
        assert_eq!(saved["projects"]["/a"]["label"], "App");
        assert!(verify(&saved, "/a", &change).is_ok());
        assert!(verify(&config, "/a", &change).is_err());
        // Automatic with no remote removes what this client owns.
        let auto = Patch::Git(GitSettings::default());
        let cleared = patch(&saved, "/a", &auto).unwrap();
        assert_eq!(cleared["projects"]["/a"]["git"], json!({"futureField":1}));
        assert!(cleared["projects"]["/a/"].get("git").is_none());
        // Both at once.
        let both = Patch::Settings(vec![
            Patch::Identity(Identity {
                label: "Renamed".into(),
                ..Default::default()
            }),
            Patch::Git(git.clone()),
        ]);
        let saved = patch(&config, "/a", &both).unwrap();
        assert!(verify(&saved, "/a", &both).is_ok());
        assert_eq!(saved["projects"]["/a"]["label"], "Renamed");
        for bad in [
            GitSettings {
                provider: "bitbucket".into(),
                ..Default::default()
            },
            GitSettings {
                remote: "origin; rm -rf".into(),
                ..Default::default()
            },
        ] {
            assert!(bad.normalized().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn alias_identity_updates_preserve_conflicting_metadata_and_protection() {
        let config = json!({"projects": {
            "/a":{"label":"Canonical","lastOpened":100},
            "/a/":{"label":"Imported","workflowId":"wf","lastOpened":200},
            "/a//":{"favourite":true}
        }});
        let rows = list(
            Some(&crate::wire::dto::workspace::registry(&registry(&config))),
            &[],
            &[],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title(), "Canonical");
        assert!(rows[0].configured && !rows[0].removable());
        assert_eq!(rows[0].last_opened, Some(200));
        assert!(patch(&config, "/a", &Patch::Remove).is_err());
        let unpin = patch(&config, "/a", &Patch::Pin(false)).unwrap();
        assert!(verify(&unpin, "/a", &Patch::Pin(false)).is_ok());
        assert!(
            !list(
                Some(&crate::wire::dto::workspace::registry(&registry(&unpin))),
                &[],
                &[]
            )[0]
            .favourite
        );
        let touch = patch(&unpin, "/a", &Patch::Touch(50)).unwrap();
        assert!(verify(&touch, "/a", &Patch::Touch(50)).is_ok());
        for alias in ["/a", "/a/", "/a//"] {
            assert_eq!(touch["projects"][alias]["lastOpened"], 200);
        }
        assert_eq!(touch["projects"]["/a"]["label"], "Canonical");
        assert_eq!(touch["projects"]["/a/"]["label"], "Imported");
        assert_eq!(touch["projects"]["/a/"]["workflowId"], "wf");
        let float_stamp = json!({"projects":{"/a/":{"lastOpened":900.0}}});
        let touched = patch(&float_stamp, "/a", &Patch::Touch(700)).unwrap();
        assert_eq!(touched["projects"]["/a/"]["lastOpened"], 900);
        for field in ["scripts", "widgets"] {
            let protected = json!({"projects":{"/a/":{}},field:{"/a//":{}}});
            assert!(patch(&protected, "/a", &Patch::Remove).is_err());
        }
        assert!(
            patch(
                &json!({"projects":{"/a":{},"/a/":null}}),
                "/a",
                &Patch::Remove
            )
            .is_err()
        );
    }

    #[test]
    fn inspection_distinguishes_missing_plain_and_repository_folders() {
        assert_eq!(parse_inspection(&json!(null)), None);
        assert_eq!(
            parse_inspection(&json!({"exists": false, "error": "No such file"})),
            Some(Inspection::Missing("No such file".into()))
        );
        assert_eq!(
            parse_inspection(
                &json!({"exists": true, "git": {"branch": "main", "changes": 2, "behind": 3}})
            ),
            Some(Inspection::Repository {
                branch: Some("main".into()),
                changes: 2,
                behind: 3,
                unborn: false,
            })
        );
        assert_eq!(
            parse_inspection(
                &json!({"exists": true, "gitError": "cwd is not inside a git work tree"})
            ),
            Some(Inspection::NotRepository)
        );
        assert!(matches!(
            parse_inspection(&json!({"exists": true, "gitError": "git: not found"})),
            Some(Inspection::GitUnknown(_))
        ));
    }

    #[test]
    fn identity_marks_and_listing_paths() {
        assert_eq!(initials("workspacer"), "WO");
        assert_eq!(initials("my-app"), "MA");
        assert_eq!(initials("…"), "?");
        assert_eq!(hue("/a/b"), hue("/a/b/"));
        let listing = parse_listing(
            &json!({"path":"/home/me","parent":"/home","home":"/home/me","dirs":["a","",7]}),
        )
        .unwrap();
        assert_eq!(listing.dirs, ["a"]);
        assert_eq!(child("/", "etc"), "/etc");
        assert_eq!(child("/home/me", "src"), "/home/me/src");
        assert_eq!(child("C:\\Users", "me"), "C:\\Users\\me");
        assert!(parse_listing(&json!({})).is_none());
    }
}
