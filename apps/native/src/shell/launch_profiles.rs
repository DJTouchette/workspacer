//! Claude launch profiles: the hub's `profiles.*` store (a profile is a
//! `CLAUDE_CONFIG_DIR` plus extra `claude` arguments) seen as typed launch
//! options, so Settings can offer what the CLI exposes but nothing else in
//! Workspacer does — Code Mode, a fallback model, extra directories, tool
//! allow/deny lists, environment variables — without a hand-written argv.
//!
//! [`LaunchOptions::parse`] reads a profile's `extraArgs` into typed fields
//! and keeps every argument it does not model in `raw`, in order, so
//! [`LaunchOptions::args`] gives back an equivalent argv. Environment variables
//! travel in one inline `--settings '{"env":{…}}'`: the CLI reads a settings
//! `env` block the way it reads its environment (Code Mode's
//! `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` included), and both transports carry
//! it — claudemon merges a PTY launch's own `--settings` with its hooks, and a
//! stream launch passes it through.
//!
//! Arguments the launcher itself owns (`--print`, the session id, resume,
//! the permission mode, …) are refused in `raw` ([`owned_flag`]): a profile
//! applies to every launch, and those would break or silently override the
//! launch dialog.
use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use serde_json::{Map, Value, json};

/// Code Mode's switch (`CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`, CLI ≥ 2.1.323).
pub const CODE_MODE_ENV: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";
/// Agent teams' switch (`CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS`).
pub const AGENT_TEAMS_ENV: &str = "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS";

/// One stored Claude profile (`profiles.list` rows whose `provider` is empty).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub config_dir: String,
    pub extra_args: Vec<String>,
    pub is_default: bool,
}

/// The hub's Claude profiles, default first, and how the add this list
/// answers went when it asked to share the default profile's assets.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profiles(pub Vec<Profile>, pub ShareOutcome);

/// How a shared add went: the files copied rather than linked (Windows
/// without Developer Mode), or a hub that does not share at all (older than
/// `init.shareAssets`, which it then ignores and makes a separate profile).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareOutcome {
    pub copied: Vec<String>,
    pub not_shared: bool,
}

/// The `shareOutcome` a `profiles.add` reply implies, for a request that
/// asked to share.
pub fn share_outcome(reply: &Value) -> Value {
    json!({
        "copied": reply.get("copied").cloned().unwrap_or_else(|| json!([])),
        "notShared": reply.get("shared") != Some(&Value::Bool(true)),
    })
}

impl Profiles {
    /// Claude rows of a `profiles.list` answer (an array, or `{profiles}`);
    /// Codex and Copilot profiles share the store and are left out.
    pub fn parse(reply: &Value) -> Option<Self> {
        let rows = reply.as_array().or_else(|| reply["profiles"].as_array())?;
        let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
        let mut profiles: Vec<Profile> = rows
            .iter()
            .filter(|row| text(&row["provider"]).is_empty())
            .filter(|row| !text(&row["id"]).is_empty())
            .map(|row| Profile {
                id: text(&row["id"]),
                name: text(&row["name"]),
                config_dir: text(&row["configDir"]),
                extra_args: row["extraArgs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                is_default: row["isDefault"] == true,
            })
            .collect();
        profiles.sort_by_key(|p| !p.is_default);
        let outcome = reply.get("shareOutcome").unwrap_or(&Value::Null);
        let copied = outcome["copied"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let not_shared = outcome["notShared"] == true;
        Some(Self(profiles, ShareOutcome { copied, not_shared }))
    }

    /// The profile new Claude launches use: the hub's default one.
    pub fn default_profile(&self) -> Option<&Profile> {
        self.0.iter().find(|p| p.is_default).or(self.0.first())
    }

    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.0.iter().find(|p| p.id == id)
    }
}

impl Profile {
    /// The model this profile pins with `--model X` or `--model=X` (the
    /// last one named), read the way the hub's spawn plan reads it: a pin
    /// overrides the model a Claude launch through this profile asks for.
    pub fn pinned_model(&self) -> Option<&str> {
        let args = &self.extra_args;
        let mut model = None;
        for (index, arg) in args.iter().enumerate() {
            let value = if arg == "--model" {
                args.get(index + 1)
                    .filter(|s| !s.starts_with("--"))
                    .map(String::as_str)
            } else {
                arg.strip_prefix("--model=")
            };
            if let Some(value) = value.map(str::trim).filter(|s| !s.is_empty()) {
                model = Some(value);
            }
        }
        model
    }
}

/// The folder a new profile named `name` gets when none is typed:
/// `~/.claude-<name>` in lower-case letters, digits and dashes.
pub fn suggested_config_dir(name: &str) -> String {
    let mut slug = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    format!(
        "~/.claude-{}",
        if slug.is_empty() { "profile" } else { slug }
    )
}

/// A change to the hub's profile store; every change answers with the list.
#[derive(Clone, Debug, PartialEq)]
pub enum ProfileChange {
    /// A new profile in its own `config_dir` (empty: the default folder).
    /// `share_assets` has the hub link the default profile's skills, memory,
    /// settings and history into it, so only the sign-in differs.
    Add {
        name: String,
        config_dir: String,
        share_assets: bool,
    },
    Update {
        id: String,
        name: String,
        config_dir: String,
        extra_args: Vec<String>,
    },
    SetDefault {
        id: String,
    },
    Remove {
        id: String,
    },
}

impl ProfileChange {
    /// The bus method and params that make this change.
    pub fn call(&self) -> (&'static str, Value) {
        use crate::kernel::methods;
        match self {
            Self::Add {
                name,
                config_dir,
                share_assets,
            } => {
                let mut params = json!({"name": name});
                if !config_dir.is_empty() {
                    params["configDir"] = json!(config_dir);
                }
                if *share_assets {
                    params["init"] = json!({"shareAssets": true});
                }
                (methods::PROFILES_ADD, params)
            }
            Self::Update {
                id,
                name,
                config_dir,
                extra_args,
            } => (
                methods::PROFILES_UPDATE,
                json!({"id": id, "updates": {"name": name, "configDir": config_dir,
                    "extraArgs": extra_args}}),
            ),
            Self::SetDefault { id } => (
                methods::PROFILES_UPDATE,
                json!({"id": id, "updates": {"isDefault": true}}),
            ),
            Self::Remove { id } => (methods::PROFILES_REMOVE, json!({"id": id})),
        }
    }

    /// The profile a change is about, for the pane to keep selected.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Add { .. } => None,
            Self::Update { id, .. } | Self::SetDefault { id } | Self::Remove { id } => Some(id),
        }
    }
}

/// Flags the launcher owns. A profile applies to every launch, so these would
/// break the session (`--print`, the output format, the session id) or
/// silently override the launch dialog (permission mode, effort, full access).
pub fn owned_flag(flag: &str) -> bool {
    let name = flag.split_once('=').map_or(flag, |(name, _)| name);
    matches!(
        name,
        "-p" | "--print"
            | "--output-format"
            | "--input-format"
            | "--include-partial-messages"
            | "--include-hook-events"
            | "--replay-user-messages"
            | "--verbose"
            | "--permission-prompt-tool"
            | "--permission-prompts"
            | "--session-id"
            | "-r"
            | "--resume"
            | "-c"
            | "--continue"
            | "--fork-session"
            | "--resume-session-at"
            | "--from-pr"
            | "--bg"
            | "--background"
            | "--desktop"
            | "--cloud"
            | "--environment"
            | "--remote-control"
            | "--remote-control-session-name-prefix"
            | "--permission-mode"
            | "--dangerously-skip-permissions"
            | "--effort"
            | "--no-session-persistence"
            | "--forward-subagent-text"
            | "--prompt-suggestions"
            | "--exec"
            | "--remote"
            | "--teleport"
            | "--rc"
            | "-w"
            | "--tmux"
            // One inline settings object per launch (the typed one): a PTY
            // launch keeps only the last `--settings` it is given.
            | "--settings"
            | "-h"
            | "--help"
            | "-v"
            | "--version"
    )
}

/// What a launch profile sets, typed. Empty strings and `false` mean "not
/// set": the CLI's own default (or the launch dialog's choice) applies.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaunchOptions {
    /// `--model`: pins every launch's model, over the dialog's choice.
    pub model: String,
    /// `--fallback-model`: used when the main model is busy.
    pub fallback_model: String,
    /// `--agent`: the session's main agent.
    pub agent: String,
    /// `--add-dir`: more directories Claude may read and edit.
    pub add_dirs: Vec<String>,
    /// `--allowed-tools` / `--disallowed-tools` rules, as one string each.
    pub allowed_tools: String,
    pub disallowed_tools: String,
    /// `--append-system-prompt`.
    pub append_system_prompt: String,
    /// `--chrome` (`Some(true)`) / `--no-chrome` (`Some(false)`).
    pub chrome: Option<bool>,
    /// `--safe-mode`: start without hooks, plugins, skills or MCP servers of
    /// your own (Workspacer's skills fall back to their instruction line).
    pub safe_mode: bool,
    /// `--debug[=filter]`: `Some("")` is debug with no filter.
    pub debug: Option<String>,
    /// The inline `--settings` object's `env` block, then its other keys.
    pub env: BTreeMap<String, String>,
    pub settings: Map<String, Value>,
    /// Every other argument, in order.
    pub raw: Vec<String>,
}

impl LaunchOptions {
    /// Read a profile's argv. Never fails: what it cannot type stays in `raw`.
    pub fn parse(args: &[String]) -> Self {
        let mut options = Self::default();
        let mut i = 0;
        // A value-taking flag's value: `--flag=value` or the next argument.
        let value = |i: &mut usize, inline: Option<&str>| -> Option<String> {
            match inline {
                Some(value) => Some(value.to_owned()),
                None => {
                    let next = args.get(*i + 1)?;
                    *i += 1;
                    Some(next.clone())
                }
            }
        };
        // A variadic flag's values: everything up to the next flag.
        let values = |i: &mut usize, inline: Option<&str>| -> Vec<String> {
            if let Some(value) = inline {
                return vec![value.to_owned()];
            }
            let mut out = Vec::new();
            while let Some(next) = args.get(*i + 1).filter(|a| !a.starts_with('-')) {
                out.push(next.clone());
                *i += 1;
            }
            out
        };
        while i < args.len() {
            let arg = args[i].as_str();
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
                _ => (arg, None),
            };
            let start = i;
            let typed = match flag {
                "--model" => value(&mut i, inline).map(|v| options.model = v),
                "--fallback-model" => value(&mut i, inline).map(|v| options.fallback_model = v),
                "--agent" => value(&mut i, inline).map(|v| options.agent = v),
                "--append-system-prompt" => {
                    value(&mut i, inline).map(|v| options.append_system_prompt = v)
                }
                "--add-dir" => {
                    let dirs = values(&mut i, inline);
                    (!dirs.is_empty()).then(|| options.add_dirs.extend(dirs))
                }
                "--allowedTools" | "--allowed-tools" | "--disallowedTools"
                | "--disallowed-tools" => {
                    let rules = values(&mut i, inline).join(" ");
                    let field = if flag.contains("isallowed") {
                        &mut options.disallowed_tools
                    } else {
                        &mut options.allowed_tools
                    };
                    (!rules.is_empty()).then(|| {
                        if !field.is_empty() {
                            field.push(' ');
                        }
                        field.push_str(&rules);
                    })
                }
                "--chrome" if inline.is_none() => {
                    options.chrome = Some(true);
                    Some(())
                }
                "--no-chrome" if inline.is_none() => {
                    options.chrome = Some(false);
                    Some(())
                }
                "--safe-mode" if inline.is_none() => {
                    options.safe_mode = true;
                    Some(())
                }
                "--debug" | "-d" => {
                    options.debug = Some(inline.unwrap_or("").to_owned());
                    Some(())
                }
                "--settings" => {
                    // Only an inline object is typed; a settings file stays raw.
                    let parsed = value(&mut i, inline).and_then(|v| {
                        serde_json::from_str::<Value>(&v)
                            .ok()
                            .and_then(|v| v.as_object().cloned())
                    });
                    match parsed {
                        Some(mut object)
                            if options.settings.is_empty() && options.env.is_empty() =>
                        {
                            match object.remove("env") {
                                Some(Value::Object(env)) => {
                                    for (key, value) in env {
                                        let value = match value {
                                            Value::String(s) => s,
                                            other => other.to_string(),
                                        };
                                        options.env.insert(key, value);
                                    }
                                }
                                Some(other) => {
                                    object.insert("env".into(), other);
                                }
                                None => {}
                            }
                            options.settings = object;
                            Some(())
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            if typed.is_none() {
                i = start;
                options.raw.push(args[i].clone());
            }
            i += 1;
        }
        options
    }

    /// The argv these options give, typed flags first, then `raw`.
    pub fn args(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut pair = |flag: &str, value: &str| {
            if !value.trim().is_empty() {
                out.extend([flag.to_owned(), value.trim().to_owned()]);
            }
        };
        pair("--model", &self.model);
        pair("--fallback-model", &self.fallback_model);
        pair("--agent", &self.agent);
        pair("--allowed-tools", &self.allowed_tools);
        pair("--disallowed-tools", &self.disallowed_tools);
        // Not trimmed: a prompt's own whitespace is the user's.
        if !self.append_system_prompt.trim().is_empty() {
            out.extend([
                "--append-system-prompt".to_owned(),
                self.append_system_prompt.clone(),
            ]);
        }
        let dirs: Vec<&String> = self
            .add_dirs
            .iter()
            .filter(|d| !d.trim().is_empty())
            .collect();
        if !dirs.is_empty() {
            out.push("--add-dir".into());
            out.extend(dirs.into_iter().map(|d| d.trim().to_owned()));
        }
        match self.chrome {
            Some(true) => out.push("--chrome".into()),
            Some(false) => out.push("--no-chrome".into()),
            None => {}
        }
        if self.safe_mode {
            out.push("--safe-mode".into());
        }
        match self.debug.as_deref() {
            Some("") => out.push("--debug".into()),
            Some(filter) => out.push(format!("--debug={filter}")),
            None => {}
        }
        if let Some(settings) = self.settings_json() {
            out.extend(["--settings".into(), settings]);
        }
        out.extend(self.raw.iter().cloned());
        out
    }

    /// The inline `--settings` JSON, `None` when there is nothing to set.
    pub fn settings_json(&self) -> Option<String> {
        let mut object = self.settings.clone();
        let env: Map<String, Value> = self
            .env
            .iter()
            .filter(|(k, _)| !k.trim().is_empty())
            .map(|(k, v)| (k.trim().to_owned(), Value::String(v.clone())))
            .collect();
        if !env.is_empty() {
            object.insert("env".into(), Value::Object(env));
        }
        (!object.is_empty()).then(|| Value::Object(object).to_string())
    }

    /// Whether an environment switch is on (`1`/`true`).
    pub fn env_on(&self, name: &str) -> bool {
        self.env
            .get(name)
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "True"))
    }

    /// Turn an environment switch on (`1`) or remove it.
    pub fn set_env_switch(&mut self, name: &str, on: bool) {
        if on {
            self.env.insert(name.into(), "1".into());
        } else {
            self.env.remove(name);
        }
    }

    pub fn code_mode(&self) -> bool {
        self.env_on(CODE_MODE_ENV)
    }

    /// Problems that stop these options from being saved.
    pub fn check(&self) -> Result<()> {
        for arg in &self.raw {
            if arg.starts_with('-') && owned_flag(arg) {
                bail!(
                    "{} is set by each launch, not a profile; remove it from the extra arguments",
                    arg.split_once('=').map_or(arg.as_str(), |(f, _)| f)
                );
            }
        }
        for name in self.env.keys() {
            ensure!(
                !name.is_empty()
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && !name.starts_with(|c: char| c.is_ascii_digit()),
                "{name:?} is not an environment variable name"
            );
        }
        Ok(())
    }

    /// Notes about how these options behave in Workspacer, for the pane.
    pub fn notes(&self) -> Vec<&'static str> {
        let mut notes = Vec::new();
        if self.code_mode() {
            notes.push(
                "Code Mode is experimental. Claude Code documents it for interactive terminal sessions; Workspacer's chat runs Claude headless, so check a new session's tools for \"REPL\" to see whether it came on. Resuming a Code Mode session needs this profile again.",
            );
            if !self.model.is_empty() && !self.model.starts_with("claude-") {
                notes.push(
                    "Code Mode needs a full model name (such as claude-opus-5-5), not an alias.",
                );
            }
        }
        if !self.model.is_empty() {
            notes.push("A pinned model replaces the model chosen when launching.");
        }
        if self.safe_mode {
            notes.push(
                "Safe mode skips your hooks, plugins and MCP servers; Workspacer's skills still load from their instruction line.",
            );
        }
        notes
    }
}

/// Environment lines as the pane edits them: `NAME=value`, one per line;
/// blank lines and `#` comments are skipped.
/// The Settings box's text for a profile's settings: pretty JSON, or empty.
pub fn settings_text(settings: &Map<String, Value>) -> String {
    if settings.is_empty() {
        String::new()
    } else {
        serde_json::to_string_pretty(&Value::Object(settings.clone())).unwrap_or_default()
    }
}

/// Reads the Settings box: one JSON object (empty text is none) whose keys
/// all have values. `env` is refused because the Environment box owns it.
pub fn parse_settings_text(text: &str) -> Result<Map<String, Value>> {
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let Ok(Value::Object(settings)) = serde_json::from_str::<Value>(text) else {
        bail!("Settings must be one JSON object, like {{\"outputStyle\": \"Explanatory\"}}");
    };
    if let Some((key, _)) = settings.iter().find(|(_, v)| v.is_null()) {
        bail!("Give the setting \"{key}\" a value (it is null)");
    }
    ensure!(
        !settings.contains_key("env"),
        "Put environment variables in the Environment box, not under \"env\""
    );
    Ok(settings)
}

/// Adds `key` (with a null value for the user to fill in) to the Settings
/// box's text. `None` when the text is not one JSON object.
pub fn with_setting_key(text: &str, key: &str) -> Option<String> {
    let mut settings = if text.trim().is_empty() {
        Map::new()
    } else {
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(settings)) => settings,
            _ => return None,
        }
    };
    settings.entry(key.to_string()).or_insert(Value::Null);
    serde_json::to_string_pretty(&Value::Object(settings)).ok()
}

pub fn parse_env_lines(text: &str) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            bail!("{line:?} needs the form NAME=value");
        };
        env.insert(name.trim().to_owned(), value.trim().to_owned());
    }
    Ok(env)
}

pub fn env_lines(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Extra arguments as the pane edits them: one argument per line, so a value
/// with spaces never needs quoting.
pub fn parse_arg_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_settings_box_round_trips_and_refuses_what_it_cannot_launch() {
        assert!(parse_settings_text("  ").unwrap().is_empty());
        let settings = parse_settings_text(r#"{"outputStyle":"Explanatory"}"#).unwrap();
        assert_eq!(
            parse_settings_text(&settings_text(&settings)).unwrap(),
            settings
        );
        assert_eq!(settings_text(&Map::new()), "");
        for bad in ["[1]", "{", r#"{"x":null}"#, r#"{"env":{"A":"1"}}"#] {
            assert!(parse_settings_text(bad).is_err(), "{bad} must be refused");
        }
        let added = with_setting_key(&settings_text(&settings), "model").unwrap();
        let added: Value = serde_json::from_str(&added).unwrap();
        assert_eq!(added, json!({"outputStyle":"Explanatory","model":null}));
        assert!(with_setting_key("not json", "model").is_none());
    }

    #[test]
    fn typed_flags_round_trip_and_unknown_ones_stay_raw_in_order() {
        let argv = args(&[
            "--model",
            "claude-opus-5-5",
            "--add-dir",
            "/srv/shared",
            "/srv/docs",
            "--allowedTools",
            "Bash(git *)",
            "Edit",
            "--no-chrome",
            "--betas",
            "x-1",
            "--debug=hooks,mcp",
            "--settings",
            r#"{"env":{"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE":"1"},"outputStyle":"Explanatory"}"#,
            "--strict-mcp-config",
        ]);
        let options = LaunchOptions::parse(&argv);
        assert_eq!(options.model, "claude-opus-5-5");
        assert_eq!(options.add_dirs, ["/srv/shared", "/srv/docs"]);
        assert_eq!(options.allowed_tools, "Bash(git *) Edit");
        assert_eq!(options.chrome, Some(false));
        assert_eq!(options.debug.as_deref(), Some("hooks,mcp"));
        assert!(options.code_mode());
        assert_eq!(options.settings["outputStyle"], "Explanatory");
        assert_eq!(options.raw, ["--betas", "x-1", "--strict-mcp-config"]);
        // Same options from the regenerated argv.
        assert_eq!(LaunchOptions::parse(&options.args()), options);
        assert!(options.check().is_ok());
    }

    #[test]
    fn switches_write_one_inline_settings_object() {
        let mut options = LaunchOptions::default();
        assert!(options.args().is_empty());
        options.set_env_switch(CODE_MODE_ENV, true);
        options
            .env
            .insert("MAX_THINKING_TOKENS".into(), "32000".into());
        let argv = options.args();
        assert_eq!(argv[0], "--settings");
        let settings: Value = serde_json::from_str(&argv[1]).unwrap();
        assert_eq!(
            settings,
            json!({"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "1", "MAX_THINKING_TOKENS": "32000"}})
        );
        options.set_env_switch(CODE_MODE_ENV, false);
        options.env.clear();
        assert!(options.args().is_empty());
    }

    #[test]
    fn launcher_owned_flags_and_bad_names_are_refused() {
        for owned in [
            "--print",
            "-p",
            "--session-id",
            "--resume=abc",
            "--permission-mode",
            "--dangerously-skip-permissions",
            "--output-format",
            "--effort",
        ] {
            let options = LaunchOptions::parse(&args(&[owned]));
            assert!(options.check().is_err(), "{owned} should be refused");
        }
        // A value that merely looks like a flag name is fine.
        let options = LaunchOptions::parse(&args(&["--betas", "print"]));
        assert!(options.check().is_ok());
        let mut options = LaunchOptions::default();
        options.env.insert("1BAD".into(), "x".into());
        assert!(options.check().is_err());
    }

    #[test]
    fn a_settings_file_and_a_second_settings_object_stay_raw() {
        let argv = args(&[
            "--settings",
            "team.json",
            "--settings",
            r#"{"env":{"A":"1"}}"#,
            "--settings",
            r#"{"env":{"B":"2"}}"#,
        ]);
        let options = LaunchOptions::parse(&argv);
        assert_eq!(options.env.get("A").map(String::as_str), Some("1"));
        assert_eq!(
            options.raw,
            [
                "--settings",
                "team.json",
                "--settings",
                r#"{"env":{"B":"2"}}"#
            ]
        );
        // Kept, but not saved: only one settings object reaches a launch.
        assert!(options.check().is_err());
        // A typed flag missing its value is kept as written.
        let options = LaunchOptions::parse(&args(&["--model"]));
        assert_eq!(options.raw, ["--model"]);
        assert!(options.model.is_empty());
    }

    #[test]
    fn env_and_arg_lines_parse_like_the_pane_shows_them() {
        let env = parse_env_lines("# comment\nA=1\n\n B = two words \n").unwrap();
        assert_eq!(env_lines(&env), "A=1\nB=two words");
        assert!(parse_env_lines("NOVALUE").is_err());
        assert_eq!(
            parse_arg_lines("--betas\n  x-1 \n\n--strict-mcp-config"),
            ["--betas", "x-1", "--strict-mcp-config"]
        );
    }

    #[test]
    fn profiles_keep_claude_rows_default_first() {
        let reply = json!([
            {"id": "a", "name": "Work", "extraArgs": ["--model", "opus"], "isDefault": false},
            {"id": "c", "name": "Codex", "provider": "codex", "isDefault": false},
            {"id": "default", "name": "Default", "isDefault": true},
        ]);
        let profiles = Profiles::parse(&reply).unwrap();
        assert_eq!(
            profiles.0.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["default", "a"]
        );
        assert_eq!(profiles.default_profile().unwrap().id, "default");
        assert_eq!(profiles.get("a").unwrap().extra_args, ["--model", "opus"]);
        assert!(Profiles::parse(&json!("nope")).is_none());
        assert_eq!(profiles.1, ShareOutcome::default());
        let copied = share_outcome(&json!({"id":"w","shared":true,"copied":["CLAUDE.md"]}));
        let after_add =
            Profiles::parse(&json!({"profiles": reply, "shareOutcome": copied})).unwrap();
        assert_eq!(after_add.0.len(), 2);
        assert_eq!(after_add.1.copied, ["CLAUDE.md"]);
        assert!(!after_add.1.not_shared);
        // An older hub answers the row alone: it made a separate profile.
        assert_eq!(share_outcome(&json!({"id":"w"}))["notShared"], true);
        // Not an object (a relay's odd answer) reads as not shared, never a panic.
        assert_eq!(share_outcome(&json!(true))["notShared"], true);
        let (method, params) = ProfileChange::SetDefault { id: "a".into() }.call();
        assert_eq!(method, crate::kernel::methods::PROFILES_UPDATE);
        assert_eq!(params["updates"]["isDefault"], true);
    }

    #[test]
    fn new_profiles_name_their_folder_and_ask_to_share_only_when_chosen() {
        assert_eq!(
            suggested_config_dir(" Work Account! "),
            "~/.claude-work-account"
        );
        assert_eq!(suggested_config_dir("??"), "~/.claude-profile");
        let shared = ProfileChange::Add {
            name: "Work".into(),
            config_dir: "~/.claude-work".into(),
            share_assets: true,
        };
        let (method, params) = shared.call();
        assert_eq!(method, crate::kernel::methods::PROFILES_ADD);
        assert_eq!(
            params,
            json!({"name":"Work","configDir":"~/.claude-work","init":{"shareAssets":true}})
        );
        let (_, separate) = ProfileChange::Add {
            name: "Solo".into(),
            config_dir: String::new(),
            share_assets: false,
        }
        .call();
        assert_eq!(separate, json!({"name":"Solo"}));
    }

    #[test]
    fn notes_explain_code_mode_and_pinned_models() {
        let mut options = LaunchOptions::default();
        assert!(options.notes().is_empty());
        options.set_env_switch(CODE_MODE_ENV, true);
        options.model = "opus".into();
        let notes = options.notes();
        assert!(notes.iter().any(|n| n.contains("full model name")));
        assert!(notes.iter().any(|n| n.contains("pinned model")));
    }
}

/// What Claude Code accepts at launch, as researched against CLI 2.1.337 and
/// its docs (code.claude.com/docs/en: cli-reference, settings, env-vars,
/// code-mode, …): flags a profile may add (launcher-owned ones left out),
/// settings keys for the inline `--settings` object, and environment
/// variables a settings `env` block can set (launch-environment-only ones left
/// out). Each entry names its source page, or "binary only" for options the
/// CLI accepts but does not document.
pub mod catalog {
    use serde::Deserialize;
    use std::sync::OnceLock;

    #[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "lowercase")]
    pub enum Kind {
        Flag,
        Setting,
        Env,
    }

    #[derive(Clone, Debug, Deserialize)]
    pub struct Entry {
        pub kind: Kind,
        pub name: String,
        /// Value syntax, type or allowed values; empty when it takes none.
        #[serde(default)]
        pub value: String,
        pub about: String,
        #[serde(default)]
        pub experimental: bool,
        /// Worth showing before anything is searched.
        #[serde(default)]
        pub recommended: bool,
        #[serde(default)]
        pub source: String,
    }

    #[derive(Deserialize)]
    struct Catalog {
        #[serde(rename = "cliVersion")]
        cli_version: String,
        entries: Vec<Entry>,
    }

    fn load() -> &'static Catalog {
        static CATALOG: OnceLock<Catalog> = OnceLock::new();
        CATALOG.get_or_init(|| {
            serde_json::from_str(include_str!("../../assets/claude/launch-catalog.json"))
                .expect("the bundled launch catalog parses")
        })
    }

    /// The CLI version the catalog was checked against.
    pub fn cli_version() -> &'static str {
        &load().cli_version
    }

    pub fn entries() -> &'static [Entry] {
        &load().entries
    }

    /// Entries matching every word of `query` (name or description, any
    /// case), best first: name matches before description matches,
    /// experimental and recommended ones first among equals. An empty query
    /// lists the recommended entries.
    pub fn search(query: &str, limit: usize) -> Vec<&'static Entry> {
        let words: Vec<String> = query
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        let mut hits: Vec<(u8, &Entry)> = entries()
            .iter()
            .filter_map(|entry| {
                if words.is_empty() {
                    return entry.recommended.then_some((0, entry));
                }
                let name = entry.name.to_ascii_lowercase();
                let about = entry.about.to_ascii_lowercase();
                if !words.iter().all(|w| name.contains(w) || about.contains(w)) {
                    return None;
                }
                let rank = if words.iter().all(|w| name.contains(w)) {
                    0
                } else {
                    1
                };
                Some((rank, entry))
            })
            .collect();
        hits.sort_by_key(|(rank, e)| (*rank, !e.experimental, !e.recommended, e.name.len()));
        hits.into_iter().take(limit).map(|(_, e)| e).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_bundled_catalog_knows_code_mode_and_leaves_owned_flags_out() {
            assert!(!cli_version().is_empty());
            let code = search("code mode", 5);
            assert!(
                code.iter()
                    .any(|e| e.kind == Kind::Env && e.name == super::super::CODE_MODE_ENV)
            );
            assert!(
                entries()
                    .iter()
                    .filter(|e| e.kind == Kind::Flag)
                    .all(|e| !super::super::owned_flag(&e.name))
            );
            assert!(!search("", 200).is_empty());
            assert!(
                search("fallback model", 3)
                    .iter()
                    .any(|e| e.name == "--fallback-model")
            );
        }
    }
}
