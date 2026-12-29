use crate::Registrar;
use crate::runtime::params::{lenient, parse, present};
use crate::services::shell::config::{ConfigLock, atomic_bytes};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use workspacer_kernel::methods;

#[derive(Clone, Default, Serialize, Deserialize, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Profile {
    #[serde(deserialize_with = "zero_on_null")]
    pub id: String,
    #[serde(deserialize_with = "zero_on_null")]
    pub name: String,
    #[serde(deserialize_with = "zero_on_null")]
    pub config_dir: String,
    #[serde(deserialize_with = "strings")]
    pub extra_args: Vec<String>,
    #[serde(deserialize_with = "strings")]
    pub mcp_item_ids: Vec<String>,
    #[serde(deserialize_with = "zero_on_null")]
    pub is_default: bool,
    #[serde(deserialize_with = "weight", serialize_with = "serialize_weight")]
    pub weight: f64,
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "zero_on_null")]
    pub provider: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "zero_on_null")]
    pub preset: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(deserialize_with = "zero_on_null")]
    pub token_env_var: String,
}
fn zero_on_null<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
fn strings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    Ok(Option::<Vec<String>>::deserialize(deserializer)?.unwrap_or_default())
}
fn weight<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<f64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(value
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0))
}
fn serialize_weight<S: serde::Serializer>(
    value: &f64,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && *value >= 0.0 && *value < i64::MAX as f64 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}
impl Profile {
    fn default_profile() -> Self {
        Self {
            id: "default".into(),
            name: "Default".into(),
            is_default: true,
            ..Self::default()
        }
    }
    /// Whether a launch on `provider` can use this profile (a Claude
    /// profile names no provider).
    pub fn serves(&self, provider: &str) -> bool {
        if provider == "claude" {
            self.provider.is_empty()
        } else {
            !self.provider.is_empty() && self.provider == provider
        }
    }
    pub fn normalize(&mut self) {
        if !self.weight.is_finite() || self.weight < 0.0 {
            self.weight = 0.0;
        }
        if !matches!(self.provider.as_str(), "codex" | "copilot") {
            self.provider.clear();
        }
        if !self.provider.is_empty() {
            self.mcp_item_ids.clear();
        }
        if self.provider == "copilot" {
            self.weight = 0.0;
        }
        if self.provider == "codex" {
            self.preset = self
                .preset
                .trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                .collect();
            if !self
                .preset
                .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            {
                self.preset.clear();
            }
        } else {
            self.preset.clear();
        }
        self.token_env_var = self.token_env_var.trim().into();
        if self.provider != "copilot"
            || !regex::Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$")
                .unwrap()
                .is_match(&self.token_env_var)
        {
            self.token_env_var.clear();
        }
    }
}
pub struct Profiles {
    path: PathBuf,
    lock: Mutex<()>,
    /// Where `~` in a `configDir` points: the hub's home.
    home: PathBuf,
}
impl Profiles {
    pub fn new(directory: PathBuf) -> Self {
        Self::with_home(directory, user_home())
    }
    pub fn with_home(directory: PathBuf, home: PathBuf) -> Self {
        Self {
            home,
            path: directory.join("claude-profiles.json"),
            lock: Mutex::new(()),
        }
    }
    fn raw(&self) -> Result<Vec<Profile>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        Ok(
            serde_json::from_value::<Option<Vec<Profile>>>(value["profiles"].clone())?
                .unwrap_or_default(),
        )
    }
    fn save(&self, profiles: &mut [Profile]) -> Result<()> {
        for profile in profiles.iter_mut() {
            profile.normalize();
        }
        atomic_bytes(
            &self.path,
            serde_json::to_vec_pretty(&json!({"profiles":profiles}))?.as_slice(),
        )
    }
    fn normalized(&self) -> Result<Vec<Profile>> {
        let mut profiles = self.raw()?;
        for profile in &mut profiles {
            profile.normalize();
        }
        if profiles.is_empty() {
            profiles.push(Profile::default_profile());
        }
        Ok(profiles)
    }
    fn list_checked(&self) -> Result<Vec<Profile>> {
        let _guard = self.lock.lock().unwrap();
        if !self.raw()?.is_empty() {
            return self.normalized();
        }
        let _file_lock = ConfigLock::take(&self.path)?;
        let mut profiles = self.normalized()?;
        self.save(&mut profiles)?;
        Ok(profiles)
    }
    pub fn list(&self) -> Vec<Profile> {
        match self.list_checked() {
            Ok(profiles) => profiles,
            Err(error) => {
                eprintln!("profile store unavailable: {error}");
                vec![Profile::default_profile()]
            }
        }
    }
    /// In-process dispatch by bus method name (tests). The bus registers
    /// each typed handler directly (see [`install`]).
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        match method {
            methods::PROFILES_LIST => Ok(json!(self.list_checked()?)),
            methods::PROFILES_ADD => Ok(json!(self.add(parse(params)?)?)),
            methods::PROFILES_UPDATE => Ok(json!(self.update(parse(params)?)?)),
            methods::PROFILES_REMOVE => self.remove(parse(params)?),
            _ => bail!("unknown profile method"),
        }
    }
    /// Change the stored profiles under the process and file locks.
    fn edit<R>(&self, change: impl FnOnce(&mut Vec<Profile>) -> Result<R>) -> Result<R> {
        let _guard = self.lock.lock().unwrap();
        let _file_lock = ConfigLock::take(&self.path)?;
        let mut profiles = self.normalized()?;
        change(&mut profiles)
    }
    /// `profiles.add`.
    fn add(&self, params: AddProfile) -> Result<AddedProfile> {
        self.edit(|profiles| {
            let name = params
                .name
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("profiles.add requires {{ name }}"))?;
            let init = params.init.unwrap_or_default();
            let mut profile = Profile {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.into(),
                config_dir: params.config_dir.as_deref().unwrap_or("").trim().into(),
                extra_args: parse_strings(&params.extra_args)?,
                mcp_item_ids: parse_strings(&params.mcp_item_ids)?,
                is_default: profiles.is_empty(),
                provider: init.provider.unwrap_or_default(),
                preset: init.preset.unwrap_or_default(),
                weight: init
                    .weight
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(0.0),
                token_env_var: init.token_env_var.unwrap_or_default(),
            };
            profile.normalize();
            // Link before the row is stored: a profile that asked to share
            // and could not is not added half-made.
            let shared = if init.share_assets == Some(true) {
                let source = default_claude_root(profiles, &self.home);
                Some(share_claude_assets(&profile, &source, &self.home)?)
            } else {
                None
            };
            profiles.push(profile.clone());
            if let Err(error) = self.save(profiles) {
                // Not stored, so nothing may stay linked in its name.
                if let Some(shared) = &shared {
                    shared.undo();
                }
                return Err(error);
            }
            Ok(AddedProfile {
                profile,
                shared: shared.is_some(),
                copied: shared.map(|s| s.copied).unwrap_or_default(),
            })
        })
    }
    /// `profiles.update`.
    fn update(&self, params: UpdateProfile) -> Result<Profile> {
        self.edit(|profiles| {
            let id = params.id.as_deref().unwrap_or("");
            let update = params.updates.unwrap_or_default();
            let index = profiles
                .iter()
                .position(|p| p.id == id)
                .ok_or_else(|| anyhow!("profile {id:?} not found"))?;
            if let Some(name) = text(&update.name, "name")? {
                profiles[index].name = name.into();
            }
            if let Some(directory) = text(&update.config_dir, "configDir")? {
                profiles[index].config_dir = directory.trim().into();
            }
            if !update.extra_args.is_null() {
                profiles[index].extra_args = parse_strings(&update.extra_args)?;
            }
            if !update.mcp_item_ids.is_null() {
                profiles[index].mcp_item_ids = parse_strings(&update.mcp_item_ids)?;
            }
            let profile = &mut profiles[index];
            for (value, key, field) in [
                (&update.provider, "provider", &mut profile.provider),
                (&update.preset, "preset", &mut profile.preset),
                (
                    &update.token_env_var,
                    "tokenEnvVar",
                    &mut profile.token_env_var,
                ),
            ] {
                if let Some(value) = text(value, key)? {
                    *field = value.into();
                }
            }
            if let Some(value) = &update.weight {
                profiles[index].weight = value
                    .as_f64()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(0.0);
            }
            if update.is_default == true {
                for profile in profiles.iter_mut() {
                    profile.is_default = profile.id == id;
                }
            }
            self.save(profiles)?;
            Ok(profiles[index].clone())
        })
    }
    /// `profiles.remove`. The default profile always stays.
    fn remove(&self, params: RemoveProfile) -> Result<Value> {
        self.edit(|profiles| {
            let id = params.id.as_deref().unwrap_or("");
            if id == "default" {
                return Ok(json!({"ok":true}));
            }
            profiles.retain(|p| p.id != id);
            if !profiles.iter().any(|p| p.is_default)
                && let Some(first) = profiles.first_mut()
            {
                first.is_default = true;
            }
            self.save(profiles)?;
            Ok(json!({"ok":true}))
        })
    }
    /// The user's default profile, where it is one for `provider`.
    pub fn default_for(&self, provider: &str) -> Option<Profile> {
        self.list()
            .into_iter()
            .find(|p| p.is_default)
            .filter(|p| p.serves(provider))
    }
    pub fn get(&self, id: &str) -> Option<Profile> {
        if id.is_empty() {
            None
        } else {
            self.list().into_iter().find(|p| p.id == id)
        }
    }
}
/// The `profiles.add` answer: the stored row, plus, for an add that asked
/// to share, `shared: true` (so a client can tell this hub from an older one
/// that ignored `init.shareAssets`) and `copied`, the shared files this
/// platform would not let the hub link (Windows without Developer Mode) and
/// that were copied instead.
#[derive(Serialize)]
struct AddedProfile {
    #[serde(flatten)]
    profile: Profile,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    shared: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    copied: Vec<String>,
}
/// `profiles.add { name, configDir?, extraArgs?, mcpItemIds?, init? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct AddProfile {
    #[serde(deserialize_with = "lenient")]
    name: Option<String>,
    #[serde(deserialize_with = "lenient")]
    config_dir: Option<String>,
    /// A list of text, checked by [`parse_strings`].
    extra_args: Value,
    /// A list of text, checked by [`parse_strings`].
    mcp_item_ids: Value,
    #[serde(deserialize_with = "lenient")]
    init: Option<ProfileInit>,
}
/// `init { provider?, preset?, weight?, tokenEnvVar?, shareAssets? }` of a new profile.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ProfileInit {
    #[serde(deserialize_with = "lenient")]
    provider: Option<String>,
    #[serde(deserialize_with = "lenient")]
    preset: Option<String>,
    #[serde(deserialize_with = "lenient")]
    weight: Option<f64>,
    #[serde(deserialize_with = "lenient")]
    token_env_var: Option<String>,
    /// Claude only: link the default profile's skills, agents, commands,
    /// plugins, memory, settings and project history into the new profile's
    /// `configDir`, so only the login differs (see [`share_claude_assets`]).
    #[serde(deserialize_with = "lenient")]
    share_assets: Option<bool>,
}
/// `profiles.update { id, updates }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct UpdateProfile {
    #[serde(deserialize_with = "lenient")]
    id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    updates: Option<ProfileUpdates>,
}
/// The fields `profiles.update` changes: a `null` (or absent) field
/// is left alone, except `weight`, which any value present resets.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ProfileUpdates {
    name: Value,
    config_dir: Value,
    extra_args: Value,
    mcp_item_ids: Value,
    provider: Value,
    preset: Value,
    token_env_var: Value,
    #[serde(deserialize_with = "present")]
    weight: Option<Value>,
    is_default: Value,
}
/// `profiles.remove { id }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct RemoveProfile {
    #[serde(deserialize_with = "lenient")]
    id: Option<String>,
}
/// An optional text field: `null` is `None`, anything else but text is
/// refused.
fn text<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match value {
        Value::Null => Ok(None),
        value => value
            .as_str()
            .map(Some)
            .ok_or_else(|| anyhow!("{key} must be text")),
    }
}
fn parse_strings(value: &Value) -> Result<Vec<String>> {
    if value.is_null() {
        return Ok(vec![]);
    }
    serde_json::from_value(value.clone()).map_err(Into::into)
}
/// The user's home from the environment, for stores built without a host.
fn user_home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_default()
}
/// A profile's `configDir` with a leading `~` resolved against `home`, or
/// `None` when the profile names none (it uses the provider's own default).
pub fn config_root(profile: &Profile, home: &Path) -> Option<PathBuf> {
    let directory = profile.config_dir.trim();
    if directory.is_empty() {
        None
    } else if let Some(rest) = directory.strip_prefix('~') {
        Some(home.join(rest.trim_start_matches(['/', '\\'])))
    } else {
        Some(PathBuf::from(directory))
    }
}
/// The Claude config root the default profile uses: its own `configDir`,
/// else the hub's `CLAUDE_CONFIG_DIR`, else `~/.claude`.
fn default_claude_root(profiles: &[Profile], home: &Path) -> PathBuf {
    profiles
        .iter()
        .find(|p| p.is_default && p.provider.is_empty())
        .and_then(|p| config_root(p, home))
        .or_else(|| {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| home.join(".claude"))
}
/// The config root the hub's own environment names (`CLAUDE_CONFIG_DIR`,
/// `CODEX_HOME`), which a CLI it starts inherits. It belongs to the real
/// home: a host given another one has none.
pub(crate) fn ambient_root(variable: &str, home: &Path) -> Option<PathBuf> {
    (home == user_home())
        .then(|| std::env::var_os(variable))
        .flatten()
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
}
/// The settings file of every Claude account the profile store in
/// `directory` names, for the startup cleanup of hooks earlier versions left
/// there. Only reads the store, and names files that need not exist. The
/// environment's own `CLAUDE_CONFIG_DIR` belongs to the real home: a host
/// given another one leaves it alone.
pub fn claude_settings_files(directory: &Path, home: &Path) -> Vec<PathBuf> {
    let profiles = Profiles::with_home(directory.to_owned(), home.to_owned())
        .normalized()
        .unwrap_or_default();
    let ambient = ambient_root("CLAUDE_CONFIG_DIR", home);
    let mut files: Vec<PathBuf> = profiles
        .iter()
        .filter(|profile| profile.provider.is_empty())
        .filter_map(|profile| config_root(profile, home))
        .chain(ambient)
        .filter(|root| root.is_absolute())
        .map(|root| root.join("settings.json"))
        .collect();
    files.sort();
    files.dedup();
    files
}
/// What a shared profile links back to the default root, and whether each
/// is a directory. The login (`.credentials.json`) and the per-account state
/// (`.claude.json`) are deliberately absent: they are what makes the profile
/// a different account.
pub const SHARED_CLAUDE_ITEMS: &[(&str, bool)] = &[
    ("CLAUDE.md", false),
    ("settings.json", false),
    ("skills", true),
    ("agents", true),
    ("commands", true),
    ("plugins", true),
    ("projects", true),
];
/// Make `profile`'s config root a second login over the same assets as
/// `source`: every [`SHARED_CLAUDE_ITEMS`] entry becomes a link into `source`
/// (created there first if missing). Nothing is moved or replaced: an item the
/// profile already holds as a real file or directory, or a link to somewhere
/// else, refuses the whole call before anything is linked, and a link already
/// pointing at `source` is kept. Transcripts stay attributed per account
/// because usage accounting keys on the path as spelled, not the resolved one.
///
/// Answers what it made, so a caller that then fails can [`Shared::undo`]
/// it. Windows makes directory junctions for anyone but file symlinks only
/// for an elevated process or with Developer Mode on (see [`link_to`]); a
/// file it refuses is COPIED instead (`Shared::copied`), so the profile
/// starts with the same settings and memory but does not follow later edits.
pub fn share_claude_assets(profile: &Profile, source: &Path, home: &Path) -> Result<Shared> {
    share_with(profile, source, home, link_to)
}
/// What [`share_claude_assets`] made in a profile's folder.
#[derive(Debug, Default)]
pub struct Shared {
    /// Shared files copied rather than linked.
    pub copied: Vec<String>,
    /// Every link or copy made, and whether it is a directory link.
    made: Vec<(PathBuf, bool)>,
    /// The profile folder, when this call created it.
    made_root: Option<PathBuf>,
}
impl Shared {
    /// Remove what was made, leaving the folder as it was found. Only links
    /// and copies this call created are touched; their targets never are.
    pub fn undo(&self) {
        for (path, directory) in self.made.iter().rev() {
            // A junction is removed as a directory; a symlink to one, and a
            // copied file, as a file. Neither reaches into the target.
            let removed = if *directory && cfg!(windows) {
                std::fs::remove_dir(path)
            } else {
                std::fs::remove_file(path)
            };
            if let Err(error) = removed {
                eprintln!("could not undo {}: {error}", path.display());
            }
        }
        if let Some(root) = &self.made_root {
            let _ = std::fs::remove_dir(root);
        }
    }
}
/// [`share_claude_assets`] with the link maker given, so the fallback for a
/// refused file link is testable on every platform.
/// `p` canonicalized through its deepest existing ancestor, with the
/// missing remainder appended as written.
fn resolve_existing_prefix(p: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut at = p;
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return missing.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_owned());
                at = parent;
            }
            _ => return p.to_path_buf(),
        }
    }
}

fn share_with(
    profile: &Profile,
    source: &Path,
    home: &Path,
    link: impl Fn(&Path, &Path, bool) -> std::io::Result<()>,
) -> Result<Shared> {
    if !profile.provider.is_empty() {
        bail!("only Claude profiles can share assets with the default profile");
    }
    let Some(target) = config_root(profile, home) else {
        bail!("a shared profile needs its own configDir (the login lives there)");
    };
    if !target.is_absolute() {
        bail!("configDir must be absolute or start with ~ to share assets");
    }
    // Junctions need an absolute target, and a relative one would be read
    // from the profile's folder rather than the hub's.
    let source = std::path::absolute(source)?;
    // Compared resolved (a symlinked tmp or home, Windows' \\?\ spelling):
    // a folder that does not exist yet resolves through its deepest
    // existing ancestor, so it still compares with one that does.
    let resolved = |p: &Path| resolve_existing_prefix(p);
    let (at_root, from_root) = (resolved(&target), resolved(&source));
    if at_root == from_root {
        bail!("this configDir is the default profile's own; choose another directory");
    }
    // One inside the other would link a folder into itself.
    if at_root.starts_with(&from_root) || from_root.starts_with(&at_root) {
        bail!(
            "this configDir and the default profile's folder ({}) are nested; choose a folder outside it",
            source.display()
        );
    }
    let same = |a: &Path, b: &Path| resolved(a) == resolved(b);
    let mut pending = Vec::new();
    for (name, _) in SHARED_CLAUDE_ITEMS {
        let at = target.join(name);
        let wanted = source.join(name);
        match std::fs::symlink_metadata(&at) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => pending.push(*name),
            Err(error) => return Err(error.into()),
            // A symlink or a junction: keep it only if it already leads to
            // the shared item (a junction reads back in a different spelling).
            Ok(meta) if meta.file_type().is_symlink() => {
                if std::fs::read_link(&at)? != wanted && !same(&at, &wanted) {
                    bail!(
                        "{} already links elsewhere; remove it or keep this profile separate",
                        at.display()
                    );
                }
            }
            Ok(_) => bail!(
                "{} already exists in this profile; move it aside or keep this profile separate",
                at.display()
            ),
        }
    }
    // Every shared item exists in the default folder, so a kept link is
    // never left dangling.
    for (name, directory) in SHARED_CLAUDE_ITEMS {
        let wanted = source.join(name);
        if std::fs::symlink_metadata(&wanted).is_ok() {
            continue;
        }
        if *directory {
            std::fs::create_dir_all(&wanted)?;
        } else {
            std::fs::create_dir_all(&source)?;
            let seed: &[u8] = if *name == "settings.json" {
                b"{}\n"
            } else {
                b""
            };
            std::fs::write(&wanted, seed)?;
        }
    }
    let mut shared = Shared {
        made_root: (!target.exists()).then(|| target.clone()),
        ..Shared::default()
    };
    let made = (|| -> Result<()> {
        std::fs::create_dir_all(&target)?;
        for (name, directory) in SHARED_CLAUDE_ITEMS {
            if !pending.contains(name) {
                continue;
            }
            let (wanted, at) = (source.join(name), target.join(name));
            match link(&wanted, &at, *directory) {
                Ok(()) => shared.made.push((at, *directory)),
                Err(error) if !*directory && error.kind() == std::io::ErrorKind::Unsupported => {
                    std::fs::copy(&wanted, &at)
                        .map_err(|error| anyhow!("could not copy {}: {error}", at.display()))?;
                    shared.made.push((at, false));
                    shared.copied.push((*name).to_owned());
                }
                Err(error) => bail!("could not link {}: {error}", at.display()),
            }
        }
        Ok(())
    })();
    match made {
        Ok(()) => Ok(shared),
        Err(error) => {
            shared.undo();
            Err(error)
        }
    }
}
/// A link at `link` to `original`. An `Unsupported` error means "this
/// process may not make that kind of link here", which only a file may
/// answer (see [`share_with`]).
#[cfg(unix)]
fn link_to(original: &Path, link: &Path, _directory: bool) -> std::io::Result<()> {
    std::os::unix::fs::symlink(original, link)
}
/// Windows: a directory becomes a junction, which needs no privilege. A file
/// can only be a symlink, which needs `SeCreateSymbolicLinkPrivilege`
/// (elevated) or Developer Mode; without either the OS answers
/// ERROR_PRIVILEGE_NOT_HELD, reported as `Unsupported`. A hard link is no
/// substitute: editors and the CLI save these files by replacing them, which
/// silently splits a hard link from its original.
#[cfg(windows)]
fn link_to(original: &Path, link: &Path, directory: bool) -> std::io::Result<()> {
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    if directory {
        return junction::create(original, link);
    }
    std::os::windows::fs::symlink_file(original, link).map_err(|error| {
        if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) {
            std::io::Error::new(std::io::ErrorKind::Unsupported, error)
        } else {
            error
        }
    })
}
pub fn environment(profile: &Profile, home: &Path) -> BTreeEnv {
    let mut env = BTreeEnv::new();
    if let Some(directory) = config_root(profile, home) {
        let key = match profile.provider.as_str() {
            "codex" => "CODEX_HOME",
            "copilot" => "COPILOT_HOME",
            _ => "CLAUDE_CONFIG_DIR",
        };
        env.insert(key.into(), directory.to_string_lossy().into_owned());
    }
    if profile.provider == "copilot"
        && !profile.token_env_var.is_empty()
        && let Ok(value) = std::env::var(&profile.token_env_var)
        && !value.trim().is_empty()
    {
        env.insert("COPILOT_GITHUB_TOKEN".into(), value.trim().into());
    }
    env
}
type BTreeEnv = std::collections::BTreeMap<String, String>;
/// No parameters (anything sent is ignored).
#[derive(Deserialize)]
struct NoParams {}
/// Register one profile method as a typed handler that runs off the async
/// runtime (the store reads and writes files under a lock).
#[track_caller]
fn route<P, R>(
    registrar: &mut Registrar,
    method: &'static str,
    profiles: &Arc<Profiles>,
    handler: fn(&Profiles, P) -> Result<R>,
) where
    P: DeserializeOwned + Send + 'static,
    R: Serialize + Send + 'static,
{
    let profiles = profiles.clone();
    registrar.typed(method, move |_, params: P| {
        let profiles = profiles.clone();
        async move { tokio::task::spawn_blocking(move || handler(&profiles, params)).await? }
    });
}
pub(crate) fn install(registrar: &mut Registrar, directory: PathBuf, home: PathBuf) {
    let profiles = Arc::new(Profiles::with_home(directory, home));
    route(
        registrar,
        methods::PROFILES_LIST,
        &profiles,
        |p, _: NoParams| p.list_checked(),
    );
    route(registrar, methods::PROFILES_ADD, &profiles, Profiles::add);
    route(
        registrar,
        methods::PROFILES_UPDATE,
        &profiles,
        Profiles::update,
    );
    route(
        registrar,
        methods::PROFILES_REMOVE,
        &profiles,
        Profiles::remove,
    );
}

#[cfg(test)]
mod managed_tests {
    use super::*;
    #[test]
    fn managed_profile_init_and_provider_switch_round_trip_without_stale_fields() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = Profiles::new(dir.path().into());
        let codex=profiles.call("profiles.add",json!({"name":"Work","configDir":"~/work-codex","mcpItemIds":["claude-only"],"init":{"provider":"codex","preset":"work","weight":3}})).unwrap();
        assert_eq!(codex["provider"], "codex");
        assert_eq!(codex["preset"], "work");
        assert_eq!(codex["weight"], 3);
        assert_eq!(codex["mcpItemIds"], json!([]));
        let switched=profiles.call("profiles.update",json!({"id":codex["id"],"updates":{"provider":"copilot","tokenEnvVar":"CORPORATE_GITHUB_TOKEN","weight":9}})).unwrap();
        assert_eq!(switched["weight"], 0);
        assert!(switched.get("preset").is_none());
        assert_eq!(switched["tokenEnvVar"], "CORPORATE_GITHUB_TOKEN");
        let claude = profiles
            .call(
                "profiles.update",
                json!({"id":codex["id"],"updates":{"provider":"claude"}}),
            )
            .unwrap();
        assert!(claude.get("provider").is_none());
        assert!(claude.get("tokenEnvVar").is_none());
        assert_eq!(
            profiles
                .get(codex["id"].as_str().unwrap())
                .unwrap()
                .provider,
            ""
        );
    }
    /// Whether `at` is a link (symlink or junction) that leads to `wanted`.
    fn links_to(at: &Path, wanted: &Path) -> bool {
        std::fs::symlink_metadata(at).is_ok_and(|m| m.file_type().is_symlink())
            && std::fs::canonicalize(at).unwrap() == std::fs::canonicalize(wanted).unwrap()
    }
    #[test]
    fn shared_profile_links_assets_but_keeps_its_own_login() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let default_root = home.join(".claude");
        std::fs::create_dir_all(default_root.join("skills")).unwrap();
        std::fs::write(default_root.join("CLAUDE.md"), "remember").unwrap();
        let profiles = Profiles::with_home(dir.path().join("config"), home.clone());
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        let added = profiles
            .call(
                "profiles.add",
                json!({"name":"Work","configDir":"~/.claude-work","init":{"shareAssets":true}}),
            )
            .unwrap();
        assert!(added.get("shareAssets").is_none());
        assert_eq!(added["shared"], true, "the hub says it shared");
        // Windows without Developer Mode copies the two files instead, and
        // says so; every directory is linked everywhere.
        let copied: Vec<String> =
            serde_json::from_value(added.get("copied").cloned().unwrap_or(json!([]))).unwrap();
        if !cfg!(windows) {
            assert!(copied.is_empty(), "only Windows copies files");
        }
        let work = home.join(".claude-work");
        for (name, directory) in SHARED_CLAUDE_ITEMS {
            if !directory && copied.iter().any(|u| u == name) {
                assert_eq!(
                    std::fs::read(work.join(name)).unwrap(),
                    std::fs::read(default_root.join(name)).unwrap()
                );
                continue;
            }
            assert!(
                links_to(&work.join(name), &default_root.join(name)),
                "{name}"
            );
        }
        // Missing shared items are created in the default root, not the profile.
        assert!(default_root.join("projects").is_dir());
        assert_eq!(
            std::fs::read_to_string(work.join("CLAUDE.md")).unwrap(),
            "remember"
        );
        assert!(!work.join(".credentials.json").exists());
        assert!(!work.join(".claude.json").exists());
        // Re-linking the same directory is idempotent (a copy is a real file
        // and is refused like any other).
        if copied.is_empty() {
            profiles
                .call(
                    "profiles.add",
                    json!({"name":"Again","configDir":work,"init":{"shareAssets":true}}),
                )
                .unwrap();
        }

        // A real directory in the way refuses before anything is linked or stored.
        let busy = home.join(".claude-busy");
        std::fs::create_dir_all(busy.join("skills")).unwrap();
        let count = profiles.list().len();
        let error = profiles
            .call(
                "profiles.add",
                json!({"name":"Busy","configDir":busy,"init":{"shareAssets":true}}),
            )
            .unwrap_err();
        assert!(error.to_string().contains("already exists"), "{error}");
        assert!(std::fs::symlink_metadata(busy.join("CLAUDE.md")).is_err());
        assert_eq!(profiles.list().len(), count);

        // The default root itself, no configDir, and non-Claude profiles are refused.
        for params in [
            json!({"name":"Self","configDir":"~/.claude","init":{"shareAssets":true}}),
            json!({"name":"None","init":{"shareAssets":true}}),
            json!({"name":"Codex","configDir":"~/.codex-w","init":{"provider":"codex","shareAssets":true}}),
            // Nested either way would link a folder into itself.
            json!({"name":"Inside","configDir":"~/.claude/skills/x","init":{"shareAssets":true}}),
            json!({"name":"Around","configDir":"~","init":{"shareAssets":true}}),
        ] {
            assert!(
                profiles.call("profiles.add", params.clone()).is_err(),
                "{params}"
            );
        }
        // Separate (the default) links nothing.
        profiles
            .call(
                "profiles.add",
                json!({"name":"Solo","configDir":"~/.claude-solo"}),
            )
            .unwrap();
        assert!(!home.join(".claude-solo").exists());
    }

    #[test]
    fn a_refused_file_link_is_copied_and_any_other_failure_undoes_everything() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let source = home.join(".claude");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("settings.json"), "{\"model\":\"opus\"}").unwrap();
        let profile = |dir: &str| Profile {
            config_dir: dir.into(),
            ..Profile::default()
        };
        // As Windows answers a file symlink without the privilege.
        let refuse_files = |original: &Path, at: &Path, directory: bool| {
            if directory {
                link_to(original, at, true)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "no privilege",
                ))
            }
        };
        let shared = share_with(&profile("~/.claude-work"), &source, &home, refuse_files).unwrap();
        assert_eq!(shared.copied, ["CLAUDE.md", "settings.json"]);
        let root = home.join(".claude-work");
        for (name, directory) in SHARED_CLAUDE_ITEMS {
            if *directory {
                assert!(links_to(&root.join(name), &source.join(name)), "{name}");
            } else {
                let meta = std::fs::symlink_metadata(root.join(name)).unwrap();
                assert!(meta.is_file(), "{name} is a copy");
            }
        }
        assert_eq!(
            std::fs::read_to_string(root.join("settings.json")).unwrap(),
            "{\"model\":\"opus\"}"
        );
        // Undo removes the links and copies, never what they point at.
        shared.undo();
        assert!(!root.exists(), "the folder this call made is gone");
        assert!(source.join("skills").is_dir());
        assert!(source.join("settings.json").is_file());

        // A failure part-way leaves nothing behind: files linked, then a
        // directory refused.
        let late = |original: &Path, at: &Path, directory: bool| {
            if directory && at.ends_with("plugins") {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                link_to(original, at, directory)
            }
        };
        let busy = home.join(".claude-late");
        std::fs::create_dir_all(&busy).unwrap();
        std::fs::write(busy.join(".credentials.json"), "login").unwrap();
        assert!(share_with(&profile("~/.claude-late"), &source, &home, late).is_err());
        let left: Vec<_> = std::fs::read_dir(&busy)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, [".credentials.json"], "only what was there before");

        // A directory that cannot be linked, or any other file error, fails.
        let broken = |_: &Path, _: &Path, _: bool| {
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no"))
        };
        assert!(share_with(&profile("~/.claude-other"), &source, &home, broken).is_err());
        assert!(!home.join(".claude-other").exists());
        let denied = |original: &Path, at: &Path, directory: bool| {
            if directory {
                link_to(original, at, true)
            } else {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            }
        };
        assert!(share_with(&profile("~/.claude-third"), &source, &home, denied).is_err());
        assert!(!home.join(".claude-third").exists());
    }

    #[test]
    fn a_kept_link_never_dangles() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let source = home.join(".claude");
        let root = home.join(".claude-work");
        std::fs::create_dir_all(&root).unwrap();
        // A link made before the default folder had its skills. (Where the
        // platform cannot link to a missing folder, it is simply made fresh.)
        let _ = link_to(&source.join("skills"), &root.join("skills"), true);
        let profile = Profile {
            config_dir: "~/.claude-work".into(),
            ..Profile::default()
        };
        share_with(&profile, &source, &home, link_to).unwrap();
        assert!(source.join("skills").is_dir());
        assert!(root.join("skills").is_dir(), "the kept link now resolves");
    }
}
