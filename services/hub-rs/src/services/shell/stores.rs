use crate::Registrar;
use crate::runtime::params::{lenient, parse};
use crate::services::{
    platform::paths, shell::config::atomic_bytes, shell::layout::scrub_saved_document,
};
use anyhow::{Result, bail};
use serde::{Deserialize, de::IgnoredAny as Ignored};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use workspacer_kernel::methods;
mod yaml_strings;

pub fn slug(input: &str, variant: &str) -> String {
    let mut output = String::new();
    let mut previous_bad = false;
    for c in input.chars() {
        let c = c.to_ascii_lowercase();
        let bad = !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if variant == "library" {
            if bad {
                if !previous_bad {
                    output.push('-');
                }
            } else {
                output.push(c);
            }
            previous_bad = bad;
        } else {
            let c = if bad { '-' } else { c };
            if c != '-' || !output.ends_with('-') {
                output.push(c);
            }
        }
    }
    if variant != "session" {
        output = output.trim_matches('-').into();
    }
    if variant != "library" {
        output.truncate(output.len().min(64));
    }
    if variant != "session" {
        output = output.trim_matches('-').into();
    }
    if output.is_empty() {
        match variant {
            "library" => "item".into(),
            "layout" => "layout".into(),
            _ => output,
        }
    } else {
        output
    }
}
fn now_iso() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        now.year(),
        now.month() as u8,
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    )
}
/// `layoutPresets.load { filename }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct PresetFile {
    #[serde(deserialize_with = "lenient")]
    pub filename: Option<String>,
}
/// `layoutPresets.delete { filename }`, or `{ id }` as the MCP
/// `delete_layout` tool sends it: a preset name, slugged the way
/// `layoutPresets.save` names its file. `filename` wins.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct DeletePreset {
    #[serde(deserialize_with = "lenient")]
    pub filename: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub id: Option<String>,
}
/// `layoutPresets.save { name?, agents?, activeAgentId?, tabs?, activeTabId? }`:
/// the agent-scoped form when `agents` is an array, else the legacy tabs.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SavePreset {
    #[serde(deserialize_with = "lenient")]
    pub name: Option<String>,
    pub agents: Value,
    pub active_agent_id: Value,
    pub tabs: Value,
    pub active_tab_id: Value,
}
/// Saved layout presets, one YAML document each under `<dir>/sessions/`
/// (the folder keeps the name older builds wrote).
pub struct Stores {
    directory: PathBuf,
    lock: Mutex<()>,
}
impl Stores {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            lock: Mutex::new(()),
        }
    }
    fn folder(&self) -> PathBuf {
        self.directory.join("sessions")
    }
    /// Carry the layout templates older builds saved through `layouts.save`
    /// (`<dir>/layouts/*.yaml`, `{ id, name, createdAt, agents }`) into the
    /// preset store, once. Each becomes a preset with the same `agents`;
    /// a template whose name or file name is taken keeps both, under a
    /// suffixed name and a fresh file. The original moves to
    /// `layouts/migrated/`, and the preset records `migratedFrom`, so a run
    /// interrupted between the two never copies a template twice. Returns
    /// the file names of the presets written.
    pub fn migrate_layout_templates(&self) -> Vec<String> {
        let _lock = self.lock.lock().unwrap();
        let source = self.directory.join("layouts");
        let Ok(entries) = std::fs::read_dir(&source) else {
            return vec![];
        };
        let mut names: Vec<_> = entries
            .flatten()
            .filter(|e| !e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|s| s.ends_with(".yaml"))
            .collect();
        if names.is_empty() {
            return vec![];
        }
        names.sort();
        let folder = self.folder();
        if let Err(error) = std::fs::create_dir_all(&folder) {
            eprintln!("hub: layout templates not migrated: {error}");
            return vec![];
        }
        let existing = self.preset_documents();
        let mut taken_names: std::collections::BTreeSet<String> = existing
            .iter()
            .filter_map(|(_, doc)| doc["name"].as_str().map(str::to_owned))
            .collect();
        let migrated: std::collections::BTreeSet<String> = existing
            .iter()
            .filter_map(|(_, doc)| doc["migratedFrom"].as_str().map(str::to_owned))
            .collect();
        let backup = source.join("migrated");
        let mut written = Vec::new();
        for name in names {
            let Ok(path) = paths::selected_path(&source, &name) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let marker = format!("layouts/{name}");
            if !migrated.contains(&marker) {
                let template = match serde_yaml::from_slice::<Value>(&bytes) {
                    Ok(v) if v.is_object() => v,
                    _ => {
                        eprintln!("hub: layout template {name} is not readable; left in place");
                        continue;
                    }
                };
                match self.write_migrated(&template, &bytes, &name, &marker, &mut taken_names) {
                    Ok(filename) => written.push(filename),
                    Err(error) => {
                        eprintln!("hub: layout template {name} not migrated: {error}");
                        continue;
                    }
                }
            }
            if std::fs::create_dir_all(&backup).is_ok() {
                let _ = std::fs::rename(&path, backup.join(&name));
            }
        }
        written
    }
    /// One migrated template, written under a name and a file no preset holds.
    fn write_migrated(
        &self,
        template: &Value,
        bytes: &[u8],
        source_name: &str,
        marker: &str,
        taken_names: &mut std::collections::BTreeSet<String>,
    ) -> Result<String> {
        let stem = source_name.trim_end_matches(".yaml");
        let id = template["id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(stem);
        let wanted = template["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let mut name = wanted.clone();
        let mut index = 1;
        while taken_names.contains(&name) {
            name = if index == 1 {
                format!("{wanted} (layout)")
            } else {
                format!("{wanted} (layout {index})")
            };
            index += 1;
        }
        let base = match slug(&name, "session").trim_matches('-') {
            "" => "layout".to_owned(),
            base => base.to_owned(),
        };
        let mut filename = format!("{base}.yaml");
        let mut index = 2;
        let path = loop {
            let path = paths::selected_path(&self.folder(), &filename)?;
            if std::fs::symlink_metadata(&path).is_err() {
                break path;
            }
            filename = format!("{base}-{index}.yaml");
            index += 1;
        };
        let timestamp = yaml_strings::list_timestamp(bytes, template, "createdAt")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(now_iso);
        let agents = if template["agents"].is_array() {
            template["agents"].clone()
        } else {
            json!([])
        };
        let mut data = json!({"name":name,"timestamp":timestamp,"schemaVersion":1,"agents":agents,"migratedFrom":marker});
        scrub_saved_document(&mut data);
        atomic_bytes(&path, &yaml_strings::encode(&data, "timestamp")?)?;
        taken_names.insert(name);
        Ok(filename)
    }
    /// Every readable preset document, with its file name.
    fn preset_documents(&self) -> Vec<(String, Value)> {
        let folder = self.folder();
        let Ok(entries) = std::fs::read_dir(&folder) else {
            return vec![];
        };
        entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|s| s.ends_with(".yaml"))
            .filter_map(|name| {
                let path = paths::selected_path(&folder, &name).ok()?;
                Some((name, Self::read(&path)?))
            })
            .collect()
    }
    fn read(path: &Path) -> Option<Value> {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_yaml::from_slice::<Value>(&bytes).ok())
            .filter(|v| v.is_object() || v.is_null())
    }
    /// In-process dispatch by bus method name (tests and tools). The bus
    /// registers each typed handler directly (see [`install`]).
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        match method {
            methods::LAYOUT_PRESETS_LIST => Ok(self.list()),
            methods::LAYOUT_PRESETS_LOAD => self.load(parse(params)?),
            methods::LAYOUT_PRESETS_DELETE => self.delete(parse(params)?),
            methods::LAYOUT_PRESETS_SAVE => self.save(parse(params)?),
            _ => bail!("unknown layout preset method"),
        }
    }
    /// `layoutPresets.list`: saved presets, newest first.
    pub fn list(&self) -> Value {
        let _lock = self.lock.lock().unwrap();
        Value::Array(self.rows())
    }
    fn preset_file(&self, method: &str, params: &PresetFile) -> Result<Result<PathBuf>> {
        let name = params
            .filename
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("{method} requires {{ filename }}"))?;
        Ok(paths::selected_path(&self.folder(), name))
    }
    /// `layoutPresets.load { filename }`: the saved document, or `null`.
    pub fn load(&self, params: PresetFile) -> Result<Value> {
        let _lock = self.lock.lock().unwrap();
        let path = self.preset_file(methods::LAYOUT_PRESETS_LOAD, &params)?;
        Ok(path
            .ok()
            .and_then(|p| Self::read(&p))
            .unwrap_or(Value::Null))
    }
    /// `layoutPresets.delete { filename }` (or `{ id }`, see [`DeletePreset`]).
    pub fn delete(&self, params: DeletePreset) -> Result<Value> {
        let _lock = self.lock.lock().unwrap();
        let filename = params.filename.filter(|s| !s.is_empty()).or_else(|| {
            params
                .id
                .filter(|s| !s.is_empty())
                .map(|id| self.file_for_id(&id))
        });
        let file = PresetFile { filename };
        if let Ok(path) = self.preset_file(methods::LAYOUT_PRESETS_DELETE, &file)? {
            let _ = std::fs::remove_file(path);
        }
        Ok(json!({"ok":true}))
    }
    /// The file an MCP `id` names: the file whose stem it is (the `id`
    /// `list_layouts` and `save_layout` report), else the preset name slugged
    /// the way `save` names its file.
    fn file_for_id(&self, id: &str) -> String {
        let exact = format!("{id}.yaml");
        if paths::selected_path(&self.folder(), &exact).is_ok_and(|p| p.is_file()) {
            return exact;
        }
        format!("{}.yaml", slug(id, "session"))
    }
    /// `layoutPresets.save`: write a preset; returns its file name.
    pub fn save(&self, params: SavePreset) -> Result<Value> {
        let _lock = self.lock.lock().unwrap();
        let name = params.name.as_deref().unwrap_or("");
        let base = slug(name, "session");
        let mut filename = format!("{base}.yaml");
        let mut index = 2;
        let path = loop {
            let path = paths::selected_path(&self.folder(), &filename)?;
            match std::fs::read(&path) {
                Err(_) => break path,
                Ok(bytes) => {
                    if serde_yaml::from_slice::<Value>(&bytes).is_ok_and(|v| v["name"] == name) {
                        break path;
                    }
                }
            }
            filename = format!("{base}-{index}.yaml");
            index += 1;
        };
        let mut data = json!({"name":name,"timestamp":now_iso(),"schemaVersion":1});
        if params.agents.is_array() {
            data["agents"] = params.agents;
            if !params.active_agent_id.is_null() {
                data["activeAgentId"] = params.active_agent_id;
            }
            scrub_saved_document(&mut data);
        } else {
            data["tabs"] = if params.tabs.is_null() {
                json!([])
            } else {
                params.tabs
            };
            if !params.active_tab_id.is_null() {
                data["activeTabId"] = params.active_tab_id;
            }
        }
        atomic_bytes(&path, &yaml_strings::encode(&data, "timestamp")?)?;
        Ok(json!(filename))
    }
    fn rows(&self) -> Vec<Value> {
        let folder = self.folder();
        let _ = std::fs::create_dir_all(&folder);
        let Ok(entries) = std::fs::read_dir(&folder) else {
            return vec![];
        };
        let mut names: Vec<_> = entries
            .flatten()
            .filter(|e| !e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|s| s.ends_with(".yaml"))
            .collect();
        names.sort();
        let mut result = Vec::new();
        for name in names {
            let Ok(path) = paths::selected_path(&folder, &name) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let data = match serde_yaml::from_slice::<Value>(&bytes) {
                Ok(v) if v.is_object() || v.is_null() => v,
                _ => {
                    quarantine(&path, &bytes);
                    continue;
                }
            };
            let Some(timestamp_text) = yaml_strings::list_timestamp(&bytes, &data, "timestamp")
            else {
                continue;
            };
            let display = data["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(name.trim_end_matches(".yaml"));
            let agents = data["agents"].as_array();
            let mut pane_count = 0;
            let count_tabs = |v: &Value| {
                v.as_array()
                    .map(|tabs| {
                        tabs.iter()
                            .map(|t| t["panes"].as_array().map(Vec::len).unwrap_or(0))
                            .sum::<usize>()
                    })
                    .unwrap_or(0)
            };
            if let Some(agents) = agents.filter(|a| !a.is_empty()) {
                for agent in agents {
                    pane_count += count_tabs(&agent["tabs"]);
                }
            } else if let Some(tabs) = data.get("tabs") {
                pane_count = count_tabs(tabs);
            } else {
                pane_count = data["panes"].as_array().map(Vec::len).unwrap_or(0);
            }
            result.push(json!({"name":display,"filename":name,"timestamp":timestamp_text,"paneCount":pane_count,"agentCount":agents.map(|a|a.iter().filter(|v|v["global"]!=true).count()).unwrap_or(0)}));
        }
        result.sort_by(|a, b| {
            b["timestamp"]
                .as_str()
                .unwrap_or("")
                .cmp(a["timestamp"].as_str().unwrap_or(""))
        });
        result
    }
}
fn quarantine(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else {
        return;
    };
    let prefix = format!("{}.broken-", path.file_name().unwrap().to_string_lossy());
    if std::fs::read_dir(parent).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(&prefix))
    }) {
        return;
    }
    let name = parent.join(format!("{prefix}{}", now_iso().replace(':', "-")));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    if let Ok(mut file) = options.open(name) {
        let _ = file.write_all(bytes);
    }
}
/// Run one store method off the async workers.
fn blocking<P, F>(registrar: &mut Registrar, method: &'static str, service: &Arc<Stores>, run: F)
where
    P: serde::de::DeserializeOwned + Send + 'static,
    F: Fn(&Stores, P) -> Result<Value> + Copy + Send + Sync + 'static,
{
    let service = service.clone();
    registrar.typed(method, move |_, params: P| {
        let service = service.clone();
        async move { tokio::task::spawn_blocking(move || run(&service, params)).await? }
    });
}
pub(crate) fn install(registrar: &mut Registrar, directory: PathBuf) {
    let service = Arc::new(Stores::new(directory));
    let migrated = service.migrate_layout_templates();
    if !migrated.is_empty() {
        eprintln!(
            "hub: {} saved layout template(s) became layout presets",
            migrated.len()
        );
    }
    blocking(
        registrar,
        methods::LAYOUT_PRESETS_LIST,
        &service,
        |s, _: Ignored| Ok(s.list()),
    );
    blocking(
        registrar,
        methods::LAYOUT_PRESETS_LOAD,
        &service,
        Stores::load,
    );
    blocking(
        registrar,
        methods::LAYOUT_PRESETS_SAVE,
        &service,
        Stores::save,
    );
    blocking(
        registrar,
        methods::LAYOUT_PRESETS_DELETE,
        &service,
        Stores::delete,
    );
}
