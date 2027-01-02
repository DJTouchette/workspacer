//! The config an `opencode serve` gets beside the user's files: Workspacer's MCP
//! servers, no question tool but ours and, for a session that is to ask, the
//! rules that make it.
//!
//! It goes in the environment, never in a file of the project: the facade's URL
//! holds a credential, and every session in the folder would share it.

use std::process::Stdio;
use std::time::Duration;

use anyhow::Context;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde::ser::{Serialize, Serializer};
use serde_json::value::{to_raw_value, RawValue};
use serde_json::Value;
use tokio::process::Command;

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;

pub(super) const ENV: &str = "OPENCODE_CONFIG_CONTENT";

/// A JSON object in the order it was written. Of OpenCode's rules the last that
/// fits counts.
#[derive(Default)]
struct Object(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Object;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Object, A::Error> {
                let mut object = Object::default();
                while let Some(entry) = map.next_entry()? {
                    object.0.push(entry);
                }
                Ok(object)
            }
        }
        from.deserialize_map(Entries)
    }
}

impl Serialize for Object {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}

impl Object {
    fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
    fn raw(&self, key: &str) -> Option<&RawValue> {
        let entry = self.0.iter().rev().find(|(name, _)| name == key)?;
        Some(&entry.1)
    }
    /// The object at `key`.
    fn object(&self, key: &str) -> Option<Self> {
        Self::parse(self.raw(key)?.get())
    }
    fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(name, _)| name.as_str())
    }
    fn set(&mut self, key: impl Into<String>, value: &impl Serialize) {
        let key = key.into();
        self.0.retain(|(name, _)| *name != key);
        let value = to_raw_value(value).expect("JSON of JSON");
        self.0.push((key, value));
    }
}

/// What the user `set` in [`ENV`], with our MCP `servers` and the `rules` in it.
fn merged(set: Option<&str>, servers: Vec<(&str, Value)>, rules: Object) -> String {
    let mut config = match set.map(Object::parse) {
        Some(Some(config)) => config,
        None => Object::default(),
        Some(None) => {
            tracing::warn!("{ENV} is not a JSON object; OpenCode starts without it");
            Object::default()
        }
    };
    let mut mcp = config.object("mcp").unwrap_or_default();
    for (name, server) in servers {
        mcp.set(name, &server);
    }
    config.set("mcp", &mcp);
    let mut permission = config.object("permission").unwrap_or_default();
    for (name, rule) in rules.0 {
        permission.set(name, &rule);
    }
    if !permission.0.is_empty() {
        config.set("permission", &permission);
    }
    serde_json::to_string(&config).expect("JSON of JSON")
}

/// Another name for the tool or tools `name` is of, which the letter at `at`
/// does not tell apart from it.
fn alias(name: &str, at: usize) -> String {
    format!("{}?{}", &name[..at], &name[at + 1..])
}

/// OpenCode's own questions, which only its terminal shows: a chat would wait
/// for an answer nobody is asked for. `workspacer_ask` is there instead.
const QUESTIONS: (&str, &str) = ("question", "deny");

/// The rules of a session that is to ask. OpenCode runs everything unless told
/// otherwise, so they ask for what its user's `config` says nothing about:
/// commands, edits, the network, and each MCP server's tools. Ours never ask.
fn ask_rules(config: &Object) -> Object {
    let mut rules = Object::default();
    let theirs = match config.raw("permission") {
        None => Object::default(),
        Some(said) => match Object::parse(said.get()) {
            Some(theirs) => theirs,
            // One word for everything: they decided. Ours would replace it.
            None => {
                rules.set("*", &said);
                return rules;
            }
        },
    };
    if theirs.raw("*").is_some() {
        return rules;
    }
    for kind in ["bash", "edit", "webfetch", "websearch"] {
        match theirs.raw(kind).map(|rule| Object::parse(rule.get())) {
            None => rules.set(kind, &"ask"),
            // They named some commands or files. The rest is asked about, which
            // a rule before theirs has to say. Ours come after, and a name that
            // is theirs already stays where it is: so theirs are said again,
            // under another name for the same.
            Some(Some(named)) if named.raw("*").is_none() => {
                let mut all = Object::default();
                all.set("*", &"ask");
                all.0.extend(named.0);
                rules.set(alias(kind, kind.len() - 1), &all);
            }
            Some(_) => {}
        }
    }
    let servers = config.object("mcp").unwrap_or_default();
    for name in servers.names() {
        if ["workspacer", "workspacer_ask"].contains(&name) {
            continue;
        }
        // How OpenCode names a server's tools.
        let safe = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        let prefix = format!("{}_", name.replace(|c| !safe(c), "_"));
        // Theirs again after it, as above.
        rules.set(format!("{prefix}*"), &"ask");
        for (name, rule) in theirs.0.iter().filter(|(n, _)| n.starts_with(&prefix)) {
            rules.set(alias(name, prefix.len() - 1), rule);
        }
    }
    rules
}

/// OpenCode's config as it would use it in `cwd`, without the secrets in it.
async fn effective(bin: &str, cwd: &str) -> anyhow::Result<Object> {
    let output = Command::new(bin)
        .args(["debug", "config"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window()
        .output();
    let output = tokio::time::timeout(Duration::from_secs(20), output)
        .await
        .context("no answer in time")?
        .with_context(|| format!("running `{bin}`"))?;
    anyhow::ensure!(output.status.success(), "`opencode debug config` failed");
    serde_json::from_slice(&output.stdout).context("its answer could not be read")
}

/// The config of a launch with our MCP `servers`, which `asks` or not.
pub(super) async fn for_launch(
    bin: &str,
    cwd: &str,
    servers: Vec<(&str, Value)>,
    asks: bool,
) -> anyhow::Result<String> {
    let mut rules = if asks {
        let config = effective(bin, cwd).await;
        ask_rules(&config.context("asking OpenCode what it may do without asking")?)
    } else {
        Object::default()
    };
    rules.set(QUESTIONS.0, &QUESTIONS.1);
    Ok(merged(std::env::var(ENV).ok().as_deref(), servers, rules))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rules(config: Value) -> String {
        rules_of(&config.to_string())
    }
    fn rules_of(config: &str) -> String {
        serde_json::to_string(&ask_rules(&Object::parse(config).unwrap())).unwrap()
    }

    #[test]
    fn ours_goes_beside_what_the_user_set() {
        let ours = || vec![("workspacer", json!({ "url": "http://sup" }))];
        assert_eq!(
            merged(None, ours(), Object::default()),
            r#"{"mcp":{"workspacer":{"url":"http://sup"}}}"#
        );
        let set = r#"{"theme":"dark","permission":{"bash":{"rm *":"deny","*":"allow"}},"mcp":{"other":{}}}"#;
        let rules = Object::parse(r#"{"edit":"ask"}"#).unwrap();
        assert_eq!(
            merged(Some(set), ours(), rules),
            r#"{"theme":"dark","mcp":{"other":{},"workspacer":{"url":"http://sup"}},"permission":{"bash":{"rm *":"deny","*":"allow"},"edit":"ask"}}"#,
            "in the order it was written"
        );
        assert!(merged(Some("[1]"), ours(), Object::default()).contains("http://sup"));
    }

    #[test]
    fn a_session_that_asks_asks_for_what_the_user_left_open() {
        assert_eq!(
            rules(json!({})),
            r#"{"bash":"ask","edit":"ask","webfetch":"ask","websearch":"ask"}"#
        );
        assert_eq!(
            rules_of(
                r#"{"mcp":{"my.db":{},"git":{},"workspacer":{}},
                    "permission":{"webfetch":"allow","edit":{"*":"deny"},"git_log":"allow",
                                  "bash":{"z *":"allow","a *":"deny"}}}"#
            ),
            r#"{"bas?":{"*":"ask","z *":"allow","a *":"deny"},"websearch":"ask","my_db_*":"ask","git_*":"ask","git?log":"allow"}"#
        );
        // Everything is decided.
        assert_eq!(rules(json!({ "permission": "deny" })), r#"{"*":"deny"}"#);
        let every = json!({ "*": "deny", "bash": "allow" });
        assert_eq!(rules(json!({ "permission": every })), "{}");
    }
}
