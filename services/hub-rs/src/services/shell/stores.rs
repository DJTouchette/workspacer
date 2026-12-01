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
/// `layouts.save { name?, id?, agents? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SaveLayout {
    #[serde(deserialize_with = "lenient")]
    pub name: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub id: Option<String>,
    pub agents: Value,
}
/// `layouts.delete { id }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct LayoutId {
    #[serde(deserialize_with = "lenient")]
    pub id: Option<String>,
}
/// `sessions.load` / `sessions.delete { filename }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SessionFile {
    #[serde(deserialize_with = "lenient")]
    pub filename: Option<String>,
}
/// `sessions.save { name?, agents?, activeAgentId?, tabs?, activeTabId? }`:
/// the agent-scoped form when `agents` is an array, else the legacy tabs.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SaveSession {
    #[serde(deserialize_with = "lenient")]
    pub name: Option<String>,
    pub agents: Value,
    pub active_agent_id: Value,
    pub tabs: Value,
    pub active_tab_id: Value,
}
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
    fn folder(&self, kind: &str) -> PathBuf {
        self.directory.join(kind)
    }
    fn layout_path(&self, id: &str) -> Result<PathBuf> {
        if id.contains(['/', '\\']) || id.contains("..") {
            bail!("layout id must not contain a path separator");
        }
        paths::selected_path(
            &self.folder("layouts"),
            &format!("{}.yaml", slug(id, "layout")),
        )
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
            methods::LAYOUTS_LIST => Ok(self.list_layouts()),
            methods::SESSIONS_LIST => Ok(self.list_sessions()),
            methods::LAYOUTS_SAVE => self.save_layout(parse(params)?),
            methods::LAYOUTS_DELETE => self.delete_layout(parse(params)?),
            methods::SESSIONS_LOAD => self.load_session(parse(params)?),
            methods::SESSIONS_DELETE => self.delete_session(parse(params)?),
            methods::SESSIONS_SAVE => self.save_session(parse(params)?),
            _ => bail!("unknown saved-state method"),
        }
    }
    /// `layouts.list`: saved layouts, newest first.
    pub fn list_layouts(&self) -> Value {
        let _lock = self.lock.lock().unwrap();
        Value::Array(self.list(true))
    }
    /// `sessions.list`: saved sessions, newest first.
    pub fn list_sessions(&self) -> Value {
        let _lock = self.lock.lock().unwrap();
        Value::Array(self.list(false))
    }
    /// `layouts.save`: write a layout; returns the stored document.
    pub fn save_layout(&self, input: SaveLayout) -> Result<Value> {
        let _lock = self.lock.lock().unwrap();
        let name = input.name.as_deref().unwrap_or("").trim();
        let id = input
            .id
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| slug(name, "layout"));
        let path = self.layout_path(&id)?;
        let id = slug(&id, "layout");
        let agents = if input.agents.is_null() {
            json!([])
        } else {
            input.agents
        };
        let mut layout = json!({"id":id,"name":if name.is_empty(){id.as_str()}else{name},"createdAt":now_iso(),"agents":agents});
        scrub_saved_document(&mut layout);
        atomic_bytes(&path, &yaml_strings::encode(&layout, "createdAt")?)?;
        Ok(layout)
    }
    /// `layouts.delete { id }`.
    pub fn delete_layout(&self, params: LayoutId) -> Result<Value> {
        let _lock = self.lock.lock().unwrap();
        let id = params
            .id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("layouts.delete requires {{ id }}"))?;
        if let Ok(path) = self.layout_path(id) {
            let _ = std::fs::remove_file(path);
        }
        Ok(json!({"ok":true}))
    }
    fn session_file(&self, method: &str, params: &SessionFile) -> Result<Result<PathBuf>> {
        let name = params
            .filename
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("{method} requires {{ filename }}"))?;
        Ok(paths::selected_path(&self.folder("sessions"), name))
    }
    /// `sessions.load { filename }`: the saved document, or `null`.
    pub fn load_session(&self, params: SessionFile) -> Result<Value> {
        let _lock = self.lock.lock().unwrap();
        let path = self.session_file(methods::SESSIONS_LOAD, &params)?;
        Ok(path
            .ok()
            .and_then(|p| Self::read(&p))
            .unwrap_or(Value::Null))
    }
    /// `sessions.delete { filename }`.
    pub fn delete_session(&self, params: SessionFile) -> Result<Value> {
        let _lock = self.lock.lock().unwrap();
        if let Ok(path) = self.session_file(methods::SESSIONS_DELETE, &params)? {
            let _ = std::fs::remove_file(path);
        }
        Ok(json!({"ok":true}))
    }
    /// `sessions.save`: write a saved session; returns its file name.
    pub fn save_session(&self, params: SaveSession) -> Result<Value> {
        let _lock = self.lock.lock().unwrap();
        let name = params.name.as_deref().unwrap_or("");
        let base = slug(name, "session");
        let mut filename = format!("{base}.yaml");
        let mut index = 2;
        let path = loop {
            let path = paths::selected_path(&self.folder("sessions"), &filename)?;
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
    fn list(&self, layouts: bool) -> Vec<Value> {
        let folder = self.folder(if layouts { "layouts" } else { "sessions" });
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
            let mut data = match serde_yaml::from_slice::<Value>(&bytes) {
                Ok(v) if v.is_object() || v.is_null() => v,
                _ => {
                    quarantine(&path, &bytes);
                    continue;
                }
            };
            let Some(timestamp_text) = yaml_strings::list_timestamp(
                &bytes,
                &data,
                if layouts { "createdAt" } else { "timestamp" },
            ) else {
                continue;
            };
            if layouts {
                if data["agents"].is_array() {
                    if data["createdAt"].is_string() {
                        data["createdAt"] = json!(timestamp_text);
                    }
                    result.push(data);
                }
            } else {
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
        }
        let timestamp = if layouts { "createdAt" } else { "timestamp" };
        result.sort_by(|a, b| {
            b[timestamp]
                .as_str()
                .unwrap_or("")
                .cmp(a[timestamp].as_str().unwrap_or(""))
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
    blocking(
        registrar,
        methods::LAYOUTS_LIST,
        &service,
        |s, _: Ignored| Ok(s.list_layouts()),
    );
    blocking(
        registrar,
        methods::LAYOUTS_SAVE,
        &service,
        Stores::save_layout,
    );
    blocking(
        registrar,
        methods::LAYOUTS_DELETE,
        &service,
        Stores::delete_layout,
    );
    blocking(
        registrar,
        methods::SESSIONS_LIST,
        &service,
        |s, _: Ignored| Ok(s.list_sessions()),
    );
    blocking(
        registrar,
        methods::SESSIONS_LOAD,
        &service,
        Stores::load_session,
    );
    blocking(
        registrar,
        methods::SESSIONS_SAVE,
        &service,
        Stores::save_session,
    );
    blocking(
        registrar,
        methods::SESSIONS_DELETE,
        &service,
        Stores::delete_session,
    );
}
