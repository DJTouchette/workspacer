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
}
impl Profiles {
    pub fn new(directory: PathBuf) -> Self {
        Self {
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
            "claude.profiles.list" => Ok(json!(self.list_checked()?)),
            "claude.profiles.add" | "desktop.claudeProfilesAdd" => {
                Ok(json!(self.add(parse(params)?)?))
            }
            "claude.profiles.update" | "desktop.claudeProfilesUpdate" => {
                Ok(json!(self.update(parse(params)?)?))
            }
            "claude.profiles.remove" => self.remove(parse(params)?),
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
    /// `claude.profiles.add` (and `desktop.claudeProfilesAdd`).
    fn add(&self, params: AddProfile) -> Result<Profile> {
        self.edit(|profiles| {
            let name = params
                .name
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("claude.profiles.add requires {{ name }}"))?;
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
            profiles.push(profile.clone());
            self.save(profiles)?;
            Ok(profile)
        })
    }
    /// `claude.profiles.update` (and `desktop.claudeProfilesUpdate`).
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
    /// `claude.profiles.remove`. The default profile always stays.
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
    pub fn get(&self, id: &str) -> Option<Profile> {
        if id.is_empty() {
            None
        } else {
            self.list().into_iter().find(|p| p.id == id)
        }
    }
}
/// `claude.profiles.add { name, configDir?, extraArgs?, mcpItemIds?, init? }`.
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
/// `init { provider?, preset?, weight?, tokenEnvVar? }` of a new profile.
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
}
/// `claude.profiles.update { id, updates }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct UpdateProfile {
    #[serde(deserialize_with = "lenient")]
    id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    updates: Option<ProfileUpdates>,
}
/// The fields `claude.profiles.update` changes: a `null` (or absent) field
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
/// `claude.profiles.remove { id }`.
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
pub fn environment(profile: &Profile, home: &Path) -> BTreeEnv {
    let mut env = BTreeEnv::new();
    let directory = profile.config_dir.trim();
    if !directory.is_empty() {
        let key = match profile.provider.as_str() {
            "codex" => "CODEX_HOME",
            "copilot" => "COPILOT_HOME",
            _ => "CLAUDE_CONFIG_DIR",
        };
        let directory = if let Some(rest) = directory.strip_prefix('~') {
            home.join(rest.trim_start_matches(['/', '\\']))
                .to_string_lossy()
                .into_owned()
        } else {
            directory.into()
        };
        env.insert(key.into(), directory);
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
pub(crate) fn install(registrar: &mut Registrar, directory: PathBuf) {
    let profiles = Arc::new(Profiles::new(directory));
    route(
        registrar,
        "claude.profiles.list",
        &profiles,
        |p, _: NoParams| p.list_checked(),
    );
    route(registrar, "claude.profiles.add", &profiles, Profiles::add);
    route(
        registrar,
        "claude.profiles.update",
        &profiles,
        Profiles::update,
    );
    route(
        registrar,
        "claude.profiles.remove",
        &profiles,
        Profiles::remove,
    );
    route(
        registrar,
        "desktop.claudeProfilesAdd",
        &profiles,
        Profiles::add,
    );
    route(
        registrar,
        "desktop.claudeProfilesUpdate",
        &profiles,
        Profiles::update,
    );
}

#[cfg(test)]
mod desktop_tests {
    use super::*;
    #[test]
    fn managed_profile_init_and_provider_switch_round_trip_without_stale_fields() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = Profiles::new(dir.path().into());
        let codex=profiles.call("desktop.claudeProfilesAdd",json!({"name":"Work","configDir":"~/work-codex","mcpItemIds":["claude-only"],"init":{"provider":"codex","preset":"work","weight":3}})).unwrap();
        assert_eq!(codex["provider"], "codex");
        assert_eq!(codex["preset"], "work");
        assert_eq!(codex["weight"], 3);
        assert_eq!(codex["mcpItemIds"], json!([]));
        let switched=profiles.call("desktop.claudeProfilesUpdate",json!({"id":codex["id"],"updates":{"provider":"copilot","tokenEnvVar":"CORPORATE_GITHUB_TOKEN","weight":9}})).unwrap();
        assert_eq!(switched["weight"], 0);
        assert!(switched.get("preset").is_none());
        assert_eq!(switched["tokenEnvVar"], "CORPORATE_GITHUB_TOKEN");
        let claude = profiles
            .call(
                "desktop.claudeProfilesUpdate",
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
}
