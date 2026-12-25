//! Markdown/YAML library storage. Derived files stay in semantic library roots;
//! public results mask MCP credentials, while launch resolution reads originals.
use crate::services::{
    launch::dispatch_templates,
    platform::atomic_json,
    platform::paths,
    shell::config::{ConfigLock, atomic_bytes},
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::OnceLock,
};
use workspacer_kernel::{events, methods};
const SECRET: &str = "__WKS_SECRET__";
const KINDS: &[&str] = &["prompt", "skill", "agent", "mcp", "command", "dispatch"];
pub struct Library {
    directory: PathBuf,
    /// Starters are seeded once; after that the marker is the record, so
    /// reads (the library watcher lists every few seconds) skip the lock file.
    seeded: std::sync::Mutex<bool>,
}
fn validate(input: &Value) -> Result<()> {
    if !input.is_object() && !input.is_null() {
        bail!("library parameters must be an object");
    }
    for key in [
        "cwd",
        "scope",
        "id",
        "title",
        "kind",
        "description",
        "action",
        "origin",
        "body",
    ] {
        if input
            .get(key)
            .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            bail!("{key} must be a string");
        }
    }
    if let Some(tags) = input.get("tags").filter(|v| !v.is_null())
        && !tags
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_string))
    {
        bail!("tags must be an array of strings");
    }
    if input
        .get("resultSchema")
        .is_some_and(|v| !v.is_null() && !v.is_object())
    {
        bail!("resultSchema must be an object");
    }
    if let Some(mcp) = input.get("mcp").filter(|v| !v.is_null()) {
        if !mcp.is_object() {
            bail!("mcp must be an object");
        }
        for key in ["type", "command", "url"] {
            if mcp.get(key).is_some_and(|v| !v.is_null() && !v.is_string()) {
                bail!("mcp.{key} must be a string");
            }
        }
        if mcp.get("args").is_some_and(|v| {
            !v.is_null() && !v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
        }) {
            bail!("mcp.args must contain strings");
        }
        for key in ["env", "headers"] {
            if mcp.get(key).is_some_and(|v| {
                !v.is_null()
                    && !v
                        .as_object()
                        .is_some_and(|m| m.values().all(Value::is_string))
            }) {
                bail!("mcp.{key} must map strings to strings");
            }
        }
    }
    Ok(())
}
fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
fn nonblank_or<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text
        .chars()
        .all(|c| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r'))
    {
        fallback
    } else {
        text
    }
}
pub fn slug(text: &str) -> String {
    static BAD: OnceLock<regex::Regex> = OnceLock::new();
    let text = text.to_ascii_lowercase();
    let slug = BAD
        .get_or_init(|| regex::Regex::new("[^a-z0-9_-]+").unwrap())
        .replace_all(&text, "-");
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "item".into()
    } else {
        slug.into()
    }
}
fn basename(id: &str) -> Result<&str> {
    if id.is_empty() || matches!(id, "." | "..") || id.contains(['/', '\\']) {
        bail!("invalid library item id");
    }
    Ok(id)
}
pub fn parse(raw: &str) -> (Value, String) {
    static FRONT: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(capture) = FRONT
        .get_or_init(|| regex::Regex::new(r"(?s)^---\r?\n(.*?)\r?\n---\r?\n?(.*)$").unwrap())
        .captures(raw)
        && let Ok(value) = serde_yaml::from_str::<Value>(&capture[1])
        && (value.is_object() || value.is_null())
    {
        return (
            if value.is_null() { json!({}) } else { value },
            capture[2].into(),
        );
    }
    (json!({}), raw.into())
}
fn strip_leading_blank(body: &str) -> String {
    let mut start = 0;
    for (index, ch) in body.char_indices() {
        if !ch.is_whitespace() {
            break;
        }
        if ch == '\n' {
            start = index + 1;
        }
    }
    body[start..].to_owned()
}
fn serialize(metadata: &Value, body: &str) -> Result<String> {
    Ok(format!(
        "---\n{}\n---\n\n{}\n",
        serde_yaml::to_string(metadata)?.trim_end_matches('\n'),
        body.trim_end_matches([' ', '\t', '\r', '\n', '\u{b}', '\u{c}'])
    ))
}
fn kind(value: &Value) -> &str {
    let value = value.as_str().unwrap_or("");
    if matches!(value, "skill" | "agent" | "mcp" | "dispatch") {
        value
    } else {
        "prompt"
    }
}
fn clean_mcp(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    // A malformed container cannot become a plausible partial launch config.
    // String fields remain strict; do not inherit YAML scalar-to-string coercion.
    if validate(&json!({"mcp": value})).is_err() {
        return None;
    }
    let mut result = json!({});
    for key in ["type", "command", "url"] {
        if let Some(value) = map.get(key).and_then(Value::as_str) {
            let value = if key == "type" { value } else { value.trim() };
            if !value.is_empty() {
                result[key] = json!(value);
            }
        }
    }
    if let Some(args) = map
        .get("args")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        if args.iter().all(Value::is_string) {
            result["args"] = json!(args);
        } else {
            return None;
        }
    }
    for key in ["env", "headers"] {
        if let Some(values) = map
            .get(key)
            .and_then(Value::as_object)
            .filter(|a| !a.is_empty())
        {
            if values.values().all(Value::is_string) {
                result[key] = json!(values);
            } else {
                return None;
            }
        }
    }
    Some(result)
}
fn redact(mut item: Value) -> Value {
    if item["kind"] == "mcp" {
        for key in ["env", "headers"] {
            if let Some(values) = item
                .get_mut("mcp")
                .and_then(|mcp| mcp.get_mut(key))
                .and_then(Value::as_object_mut)
            {
                for value in values.values_mut() {
                    if value.as_str().is_some_and(|s| !s.is_empty()) {
                        *value = json!(SECRET);
                    }
                }
            }
        }
    }
    item
}
fn restore(mut incoming: Value, stored: &Value) -> Value {
    for key in ["env", "headers"] {
        if let Some(map) = incoming.get_mut(key).and_then(Value::as_object_mut) {
            map.retain(|name, value| {
                if value != SECRET {
                    return true;
                }
                if let Some(previous) = stored[key]
                    .get(name)
                    .filter(|v| v.is_string() && *v != SECRET)
                {
                    *value = previous.clone();
                    true
                } else {
                    false
                }
            });
        }
    }
    incoming
}
fn starters() -> Result<Vec<Value>> {
    Ok(serde_json::from_str(include_str!(
        "../../../assets/library-starters.json"
    ))?)
}
/// Whether a Library item is a hidden starter exactly as some release wrote
/// it. The body is the current text or one of `earlierBodies`, the SHA-256 of
/// each older text. An item its owner changed in any way is theirs, and stays.
fn is_hidden_starter(starters: &[Value], item: &Value) -> bool {
    use sha2::{Digest, Sha256};
    let Some(starter) = starters
        .iter()
        .find(|s| s["hidden"] == true && s["id"] == item["id"])
    else {
        return false;
    };
    let shipped = &starter["item"];
    if ["title", "kind", "description", "tags", "action"]
        .iter()
        .any(|key| item[*key] != shipped[*key])
    {
        return false;
    }
    let body = string(item, "body").trim_end();
    if body == string(shipped, "body").trim_end() {
        return true;
    }
    let digest = format!("{:x}", Sha256::digest(body));
    starter["earlierBodies"]
        .as_array()
        .is_some_and(|earlier| earlier.iter().any(|known| *known == digest))
}
impl Library {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            seeded: std::sync::Mutex::new(false),
        }
    }
    fn global(&self) -> PathBuf {
        self.directory.join("library")
    }
    fn guard(&self, path: &Path, cwd: Option<&Path>, file: bool) -> Result<PathBuf> {
        let path = paths::canonicalize(path)?;
        let global = paths::canonicalize(&self.global())?;
        let allowed = path.starts_with(&global)
            || cwd.is_some_and(|cwd| {
                path.starts_with(cwd.join(".workspacer/library"))
                    || path.starts_with(cwd.join(".claude"))
            });
        if !allowed {
            bail!("library item is outside the selected library directories");
        }
        // A markdown alias must never expose a provider credential/config file.
        if file
            && !path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("md"))
        {
            bail!("library item must resolve to a markdown file");
        }
        Ok(path)
    }
    fn read(&self, path: &Path, cwd: Option<&Path>) -> Result<(PathBuf, Value, String)> {
        let path = self.guard(path, cwd, true)?;
        let metadata = std::fs::metadata(&path)?;
        if !metadata.is_file() || metadata.len() > 5 * 1024 * 1024 {
            bail!("library item is not a bounded regular file");
        }
        let raw = String::from_utf8(crate::services::workspace::files::bounded_bytes(
            &path,
            5 * 1024 * 1024,
        )?)?;
        let (metadata, body) = parse(&raw);
        Ok((path, metadata, strip_leading_blank(&body)))
    }
    fn read_dir(&self, dir: &Path, scope: &str, cwd: Option<&Path>) -> Vec<Value> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return vec![];
        };
        let mut entries = entries.filter_map(Result::ok).collect::<Vec<_>>();
        entries.sort_by_key(|e| e.file_name());
        let mut result = Vec::new();
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.to_lowercase().ends_with(".md") || entry.file_type().is_ok_and(|t| t.is_dir())
            {
                continue;
            }
            let Ok((path, data, body)) = self.read(&entry.path(), cwd) else {
                continue;
            };
            let id = slug(&name[..name.len() - 3]);
            let title = nonblank_or(string(&data, "title"), &id);
            let kind = kind(&data["kind"]);
            let mut item = json!({"id":id,"scope":scope,"title":title,"kind":kind,"editable":true,"body":body,"path":path});
            if let Some(description) = data["description"].as_str().filter(|s| !s.is_empty()) {
                item["description"] = json!(description);
            }
            if let Some(tags) = data["tags"].as_array() {
                let tags: Vec<_> = tags.iter().filter_map(Value::as_str).collect();
                if !tags.is_empty() {
                    item["tags"] = json!(tags);
                }
            }
            if matches!(string(&data, "action"), "insert" | "spawn" | "copy") {
                item["action"] = data["action"].clone();
            }
            if kind == "mcp"
                && let Some(mcp) = clean_mcp(&data["mcp"])
            {
                item["mcp"] = mcp;
            }
            if kind == "dispatch" {
                item["params"] = json!(dispatch_templates::parameters(&body));
                if data["resultSchema"].is_object() {
                    item["resultSchema"] = data["resultSchema"].clone();
                }
            }
            result.push(item);
        }
        result
    }
    fn claude(&self, cwd: &Path) -> Vec<Value> {
        let mut result = Vec::new();
        for (directory, kind) in [
            ("skills", "skill"),
            ("agents", "agent"),
            ("commands", "command"),
        ] {
            let Ok(entries) = std::fs::read_dir(cwd.join(".claude").join(directory)) else {
                continue;
            };
            let mut entries = entries.filter_map(Result::ok).collect::<Vec<_>>();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let name = entry.file_name().to_string_lossy().into_owned();
                let (path, id) = if kind == "skill" {
                    if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                        continue;
                    }
                    (entry.path().join("SKILL.md"), name)
                } else {
                    if !name.to_lowercase().ends_with(".md") {
                        continue;
                    }
                    (entry.path(), name[..name.len() - 3].into())
                };
                if let Ok((path, data, body)) = self.read(&path, Some(cwd)) {
                    result.push(json!({"id":id,"scope":"claude","kind":kind,"title":nonblank_or(string(&data,"name"),&id),"description":string(&data,"description"),"origin":"project","editable":true,"body":body,"path":path}));
                }
            }
        }
        result
    }
    fn seed(&self) -> Result<()> {
        std::fs::create_dir_all(&self.directory)?;
        let _lock = ConfigLock::take(&self.directory.join("library-seeded.json"))?;
        let marker = self.directory.join("library-seeded.json");
        let existing = std::fs::read(&marker)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(|v| {
                v["seeded"]
                    .as_array()
                    .is_some_and(|values| values.iter().all(Value::is_string))
            });
        let mut seeded: BTreeSet<String> = existing
            .as_ref()
            .and_then(|v| v["seeded"].as_array())
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if existing.is_none()
            && std::fs::read_dir(self.global()).is_ok_and(|e| {
                e.filter_map(Result::ok).any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .to_lowercase()
                        .ends_with(".md")
                })
            })
        {
            seeded.extend(
                [
                    "summarize-and-plan",
                    "careful-refactor",
                    "context7-mcp",
                    "make-workspacer-plugin",
                ]
                .map(str::to_owned),
            );
        }
        let before = seeded.clone();
        std::fs::create_dir_all(self.global())?;
        for starter in starters()? {
            let id = string(&starter, "id");
            // A hidden starter is not recorded as seeded either, so it arrives
            // once it is no longer hidden.
            if starter["hidden"] == true || seeded.contains(id) {
                continue;
            }
            let path = self.guard(&self.global().join(format!("{id}.md")), None, true)?;
            if std::fs::symlink_metadata(&path).is_err() {
                let mut item = starter["item"].clone();
                let body = string(&item, "body").to_owned();
                item.as_object_mut().unwrap().remove("body");
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)?;
                file.write_all(serialize(&item, &body)?.as_bytes())?;
                file.sync_all()?;
            }
            seeded.insert(id.into());
        }
        if seeded != before || existing.is_none() {
            atomic_json(&marker, &json!({"seeded":seeded}), false)?;
        }
        Ok(())
    }
    pub fn list(&self, params: &Value) -> Result<Value> {
        validate(params)?;
        let filter = string(params, "kind");
        if !filter.is_empty() && !KINDS.contains(&filter) {
            bail!("library.list: unknown kind {filter:?}");
        }
        let cwd = if string(params, "cwd").is_empty() {
            None
        } else {
            Some(paths::canonicalize(Path::new(string(params, "cwd")))?)
        };
        {
            // The watcher lists too, right at startup: a second caller waits
            // for the first to finish seeding. On a slow disk that can outlast
            // the file lock's own wait, which would refuse the list.
            let mut seeded = self.seeded.lock().unwrap_or_else(|e| e.into_inner());
            if !*seeded {
                self.seed()?;
                *seeded = true;
            }
        }
        let mut items = BTreeMap::new();
        let starters = starters()?;
        for item in self.read_dir(&self.global(), "global", cwd.as_deref()) {
            // Only left out of the list: the file stays where it is.
            if is_hidden_starter(&starters, &item) {
                continue;
            }
            items.insert(string(&item, "id").to_owned(), item);
        }
        if let Some(cwd) = &cwd {
            for item in self.read_dir(&cwd.join(".workspacer/library"), "project", Some(cwd)) {
                items.insert(string(&item, "id").to_owned(), item);
            }
            for item in self.claude(cwd) {
                items.insert(
                    format!("claude:{}:{}", string(&item, "kind"), string(&item, "id")),
                    item,
                );
            }
        }
        let mut items = items
            .into_values()
            .filter(|i| {
                (filter.is_empty() || i["kind"] == filter)
                    && (string(params, "id").is_empty() || i["id"] == params["id"])
            })
            .map(redact)
            .collect::<Vec<_>>();
        items.sort_by(|a, b| string(a, "title").cmp(string(b, "title")));
        Ok(json!(items))
    }
    fn destination(
        &self,
        input: &Value,
        removing: bool,
    ) -> Result<(PathBuf, String, Option<PathBuf>, String)> {
        let scope = string(input, "scope");
        if !matches!(scope, "global" | "project" | "claude") {
            bail!("invalid library scope");
        }
        if scope == "claude" && string(input, "origin").starts_with("plugin:") {
            bail!("plugin library items are read-only — copy into the project to edit");
        }
        if scope == "claude" && !matches!(string(input, "origin"), "" | "project") {
            bail!("library origin is outside the selected project");
        }
        let cwd = if scope == "global" {
            None
        } else {
            Some(paths::canonicalize(&if string(input, "cwd").is_empty() {
                std::env::current_dir()?
            } else {
                PathBuf::from(string(input, "cwd"))
            })?)
        };
        let id = if scope == "claude" && !string(input, "id").is_empty() {
            basename(string(input, "id"))?.into()
        } else {
            slug(if string(input, "id").is_empty() {
                string(input, "title")
            } else {
                string(input, "id")
            })
        };
        let kind = if scope == "claude" {
            match string(input, "kind") {
                "agent" => "agent",
                "command" => "command",
                _ => "skill",
            }
        } else {
            kind(&input["kind"])
        }
        .to_owned();
        // A skill delete selects the directory itself. Resolving SKILL.md first
        // could redirect deletion to the parent of an unrelated markdown alias.
        let skill_directory = removing && scope == "claude" && kind == "skill";
        let path = match (scope, kind.as_str()) {
            ("global", _) => self.global().join(format!("{id}.md")),
            ("project", _) => cwd
                .as_ref()
                .unwrap()
                .join(".workspacer/library")
                .join(format!("{id}.md")),
            ("claude", "skill") => {
                let directory = cwd.as_ref().unwrap().join(".claude/skills").join(&id);
                if skill_directory {
                    directory
                } else {
                    directory.join("SKILL.md")
                }
            }
            ("claude", "agent") => cwd
                .as_ref()
                .unwrap()
                .join(".claude/agents")
                .join(format!("{id}.md")),
            _ => cwd
                .as_ref()
                .unwrap()
                .join(".claude/commands")
                .join(format!("{id}.md")),
        };
        Ok((
            self.guard(&path, cwd.as_deref(), !skill_directory)?,
            id,
            cwd,
            kind,
        ))
    }
    pub fn save(&self, input: &Value) -> Result<Value> {
        validate(input)?;
        let (path, id, cwd, kind) = self.destination(input, false)?;
        let _lock = ConfigLock::take(&path)?;
        let old = self
            .read(&path, cwd.as_deref())
            .ok()
            .map(|(_, m, _)| m)
            .unwrap_or(json!({}));
        let mut meta = if input["scope"] == "claude" {
            old.clone()
        } else {
            json!({})
        };
        let title = string(input, "title");
        let body = string(input, "body");
        meta[if input["scope"] == "claude" {
            "name"
        } else {
            "title"
        }] = json!(title);
        if !string(input, "description").is_empty() {
            meta["description"] = input["description"].clone();
        } else {
            meta.as_object_mut().unwrap().remove("description");
        }
        if input["scope"] != "claude" {
            meta["kind"] = json!(kind);
            for key in ["tags", "action"] {
                if let Some(value) = input.get(key).filter(|v| !v.is_null()) {
                    meta[key] = value.clone();
                }
            }
            if kind == "dispatch" && input["resultSchema"].is_object() {
                meta["resultSchema"] = input["resultSchema"].clone();
            }
            if kind == "mcp"
                && let Some(mcp) = clean_mcp(&input["mcp"])
            {
                meta["mcp"] = restore(mcp, &old["mcp"]);
            }
        }
        atomic_bytes(&path, serialize(&meta, body)?.as_bytes())?;
        let mut result = json!({"id":id,"scope":input["scope"],"title":title,"kind":kind,"editable":true,"body":body,"path":path});
        for key in ["description", "tags", "action", "mcp", "resultSchema"] {
            if let Some(value) = meta.get(key) {
                result[key] = value.clone();
            }
        }
        if kind == "dispatch" {
            result["params"] = json!(dispatch_templates::parameters(body));
        }
        if input["scope"] == "claude" {
            result["origin"] = json!("project");
        }
        Ok(redact(result))
    }
    pub fn remove(&self, input: &Value) -> Result<Value> {
        validate(input)?;
        if string(input, "id").is_empty() {
            bail!("library.remove requires scope and id");
        }
        let (path, _, _, kind) = self.destination(input, true)?;
        let result = if input["scope"] == "claude" && kind == "skill" {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match result {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        Ok(json!({"ok":true}))
    }
    /// `project`: also the servers `cwd` itself defines, which win over the
    /// user's own of the same id.
    pub fn selected_mcp(
        &self,
        cwd: &Path,
        ids: &[String],
        project: bool,
    ) -> Result<BTreeMap<String, Value>> {
        let cwd = paths::canonicalize(cwd)?;
        let wanted: BTreeSet<_> = ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && *s != "workspacer")
            .collect();
        let mut selected = BTreeMap::new();
        for item in self
            .read_dir(&self.global(), "global", Some(&cwd))
            .into_iter()
            .chain(if project {
                self.read_dir(&cwd.join(".workspacer/library"), "project", Some(&cwd))
            } else {
                Default::default()
            })
        {
            let id = string(&item, "id");
            if wanted.contains(id) && item["kind"] == "mcp" && !item["mcp"].is_null() {
                selected.insert(id.into(), item["mcp"].clone());
            }
        }
        Ok(selected)
    }
}
/// Register one `library.*` method. It runs off the async runtime; a change
/// (`announce` names the hub) is announced as `library.changed`.
fn route(
    registrar: &mut crate::Registrar,
    method: &'static str,
    service: &std::sync::Arc<Library>,
    announce: Option<&crate::Handle>,
    handler: fn(&Library, &Value) -> Result<Value>,
) {
    let service = service.clone();
    let hub = announce.cloned();
    registrar.handler(method, move |_, params| {
        let service = service.clone();
        let hub = hub.clone();
        async move {
            let result = tokio::task::spawn_blocking(move || handler(&service, &params)).await??;
            if let Some(hub) = hub
                && let Err(error) = hub
                    .publish_wait(crate::protocol::Event::new(
                        events::LIBRARY_CHANGED,
                        "brain",
                        json!({}),
                    ))
                    .await
            {
                eprintln!("library mutation committed but change notification failed: {error}");
            }
            Ok(result)
        }
    });
}
/// Registers `library.*` and returns the watcher the runtime runs.
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    directory: PathBuf,
    hub: crate::Handle,
    rows: crate::services::Rows,
    has_engine: bool,
) -> std::sync::Arc<crate::services::workspace::library_watch::Watcher> {
    let service = std::sync::Arc::new(Library::new(directory));
    let watcher =
        crate::services::workspace::library_watch::Watcher::new(service.clone(), rows, has_engine);
    // Each method validates its own parameter object, so the handlers take
    // it as sent.
    route(
        registrar,
        methods::LIBRARY_LIST,
        &service,
        None,
        Library::list,
    );
    route(
        registrar,
        methods::LIBRARY_SAVE,
        &service,
        Some(&hub),
        Library::save,
    );
    route(
        registrar,
        methods::LIBRARY_REMOVE,
        &service,
        Some(&hub),
        Library::remove,
    );
    watcher
}

#[cfg(test)]
#[path = "../../../tests/support/sweepguard.rs"]
mod sweepguard;

#[cfg(test)]
mod seeding {
    use super::*;
    use std::{sync::Arc, time::Duration};

    #[test]
    fn a_first_read_waits_for_one_that_is_still_seeding() {
        let dir = tempfile::tempdir().unwrap();
        let library = Arc::new(Library::new(dir.path().join("config")));
        std::fs::create_dir_all(&library.directory).unwrap();
        let (holding, held) = std::sync::mpsc::channel();
        let slow = library.clone();
        // Another read, seeding for longer than the lock file is waited for.
        let first = std::thread::spawn(move || {
            let _seeding = slow.seeded.lock().unwrap();
            let marker = slow.directory.join("library-seeded.json");
            let _lock = ConfigLock::take(&marker).unwrap();
            holding.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(2_500));
        });
        held.recv().unwrap();
        let listed = library.list(&json!({}));
        first.join().unwrap();
        assert!(!listed.unwrap().as_array().unwrap().is_empty());
    }
}

#[cfg(test)]
mod selected_directory_contract {
    use super::*;
    fn cases() -> Vec<Value> {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../../../../contracts/path-containment-cases.json"
        ))
        .unwrap();
        corpus["libraryItemDirs"]["cases"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn run_cases(
        rows: &[Value],
        create_link: impl Fn(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
    ) -> sweepguard::Tally {
        let mut tally = sweepguard::Tally::default();
        'case: for row in rows {
            let dir = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(dir.path()).unwrap();
            for sub in ["home", "config/workspacer/library", "outside"] {
                std::fs::create_dir_all(root.join(sub)).unwrap();
            }
            for sub in row["tree"]["dirs"].as_array().into_iter().flatten() {
                std::fs::create_dir_all(root.join(sub.as_str().unwrap())).unwrap();
            }
            for (name, text) in row["tree"]["files"].as_object().into_iter().flatten() {
                let path = root.join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text.as_str().unwrap()).unwrap();
            }
            for (name, target) in row["tree"]["symlinks"].as_object().into_iter().flatten() {
                let link = root.join(name);
                std::fs::create_dir_all(link.parent().unwrap()).unwrap();
                if let Err(error) = create_link(&root.join(target.as_str().unwrap()), &link) {
                    tally.skip(&format!("{}: needsSymlinks ({error})", row["name"]));
                    continue 'case;
                }
            }
            let service = Library::new(root.join("config/workspacer"));
            let cwd = root.join(row["cwd"].as_str().unwrap());
            // The current implementation combines the historical root/dir gates;
            // assert the real semantic refusal, never manufacture old layer names.
            let result =
                service.guard(&root.join(row["item"].as_str().unwrap()), Some(&cwd), false);
            tally.ran(row["expect"].as_str().unwrap());
            if row["expect"] == "accept" {
                assert_eq!(
                    result.unwrap(),
                    root.join(row["resolvesTo"].as_str().unwrap()),
                    "{}",
                    row["name"]
                );
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("outside the selected library directories"),
                    "{}",
                    row["name"]
                );
            }
        }
        tally
    }
    fn create_link(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (target, link);
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "directory symlinks unavailable",
            ))
        }
    }
    #[test]
    fn selected_library_item_directories_match_corpus() {
        run_cases(&cases(), create_link)
            .require_corpus("selected library directories", 7, 3, 4)
            .unwrap();
    }
    #[test]
    fn unavailable_symlink_privilege_cannot_make_library_corpus_green() {
        let tally = run_cases(&cases(), |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "simulated host without symlink privilege",
            ))
        });
        assert_eq!(
            (tally.enumerated(), tally.executed(), tally.skipped),
            (7, 5, 2)
        );
        let error = tally
            .require_corpus("selected library directories", 7, 3, 4)
            .unwrap_err();
        for expected in [
            "2 deny cases",
            "needsSymlinks",
            "simulated host",
            "2 case(s) skipped",
        ] {
            assert!(error.contains(expected), "{error}");
        }
    }
}
