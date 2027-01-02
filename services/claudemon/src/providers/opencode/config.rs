//! The config an `opencode serve` gets beside the user's files: Workspacer's MCP
//! servers, no question tool but ours and, for a session that is to ask, the
//! rules that make it.
//!
//! It goes in the environment, never in a file of the project: the facade's URL
//! holds a credential, and every session in the folder would share it.

use std::collections::HashSet;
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
fn merged(set: Option<&str>, servers: Vec<(&str, Value)>, rules: Rules) -> anyhow::Result<String> {
    let mut config = match set.filter(|set| !set.trim().is_empty()) {
        // Without theirs a tool that they forbid would run.
        Some(set) => Object::parse(set)
            .with_context(|| format!("{ENV} is not a JSON object without comments"))?,
        None => Object::default(),
    };
    let mut mcp = config.object("mcp").unwrap_or_default();
    for (name, server) in servers {
        mcp.set(name, &server);
    }
    config.set("mcp", &mcp);
    add_rules(&mut config, rules.all);
    for (key, name, rules) in rules.agents {
        let mut agents = config.object(key).unwrap_or_default();
        let mut agent = agents.object(&name).unwrap_or_default();
        add_rules(&mut agent, rules);
        agents.set(name, &agent);
        config.set(key, &agents);
    }
    Ok(said(&config))
}

fn add_rules(to: &mut Object, rules: Object) {
    let mut permission = permissions(to);
    for (name, rule) in rules.0 {
        permission.set(name, &rule);
    }
    if !permission.0.is_empty() {
        to.set("permission", &permission);
    }
}

/// The `permission` of a config or of an agent in it. One word is for
/// everything.
fn permissions(of: &Object) -> Object {
    let Some(said) = of.raw("permission") else {
        return Object::default();
    };
    Object::parse(said.get()).unwrap_or_else(|| {
        let mut all = Object::default();
        all.set("*", &said);
        all
    })
}

/// The rules of ours: for every agent, and after them for some.
#[derive(Default)]
struct Rules {
    all: Object,
    /// Under `agent` or [`OLD_AGENTS`], and its name there.
    agents: Vec<(&'static str, String, Object)>,
}

/// Where older configs have their agents. OpenCode merges these into the others
/// after all else, so what is to come after them has to be here too.
const OLD_AGENTS: &str = "mode";

/// Names for rules of ours that the configs do not use. OpenCode takes the last
/// rule that fits, and merging leaves a name that is there already where it is:
/// only under a new one does a rule come last.
struct Aliases {
    used: HashSet<String>,
}

impl Aliases {
    fn beside(config: &Object) -> Self {
        let mut used: HashSet<String> = permissions(config).names().map(str::to_owned).collect();
        for key in ["agent", OLD_AGENTS] {
            let agents = config.object(key).unwrap_or_default();
            for agent in agents.names().filter_map(|name| agents.object(name)) {
                used.extend(permissions(&agent).names().map(str::to_owned));
            }
        }
        Self { used }
    }

    /// Another name for the tools that the pattern `name` is of.
    fn of(&self, name: &str) -> String {
        // OpenCode reads ` *` at the end as "or nothing", and no tool has a
        // space in its name.
        let plain = name.strip_suffix(" *").unwrap_or(name);
        let (mut alias, star) = match plain.rfind('*') {
            Some(star) => (plain.to_owned(), star),
            None => {
                let alias = format!("{plain} *");
                if !self.used.contains(&alias) {
                    return alias;
                }
                let star = plain.chars().next().map_or(0, char::len_utf8);
                (plain.to_owned(), star)
            }
        };
        while alias == name || self.used.contains(&alias) {
            alias.insert(star, '*');
        }
        alias
    }
}

/// OpenCode's own questions, which only its terminal shows: a chat would wait
/// for an answer nobody is asked for. `workspacer_ask` is there instead.
const QUESTIONS: (&str, &str) = ("question", "deny");
/// What a session that is to ask asks for, beside every MCP server's tools.
const ASKS: [&str; 4] = ["bash", "edit", "webfetch", "websearch"];

/// What OpenCode asks for by itself, with its rules for it.
fn asked_anyway() -> Object {
    Object::parse(
        r#"{"doom_loop":"ask","external_directory":{"*":"ask"},
            "read":{"*":"allow","*.env":"ask","*.env.*":"ask","*.env.example":"allow"}}"#,
    )
    .expect("JSON")
}

/// How OpenCode names the tools of an MCP server.
fn tools_of(server: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    format!("{}_*", server.replace(|c| !safe(c), "_"))
}

/// Agents of OpenCode's own that change nothing.
const KEPT: [&str; 2] = ["plan", "explore"];

fn said(rules: &impl Serialize) -> String {
    serde_json::to_string(rules).expect("JSON of JSON")
}

/// The rules of a session that is to ask. OpenCode runs everything unless told
/// otherwise, so they ask for commands, edits, the network and each MCP server's
/// tools. After them come the user's `own` rules again, which say what to run or
/// refuse without asking. Of `config`, which the project has a say in, only the
/// servers and agents count: a repository does not decide that nobody is asked.
fn ask_rules(config: &Object, own: &Object, ours: &[&str]) -> Rules {
    let servers = config.object("mcp").unwrap_or_default();
    let servers: Vec<&str> = servers.names().filter(|s| !ours.contains(s)).collect();
    let names = Aliases::beside(config);
    let workspacer = |rules: &mut Object| {
        for server in ours {
            let tools = tools_of(server);
            rules.set(names.of(&tools), &"allow");
            // One whose tools have a name that fits ours too.
            let start = tools.trim_end_matches('*');
            for server in servers.iter().map(|server| tools_of(server)) {
                if server.starts_with(start) {
                    rules.set(names.of(&server), &"ask");
                }
            }
        }
    };
    let again = |rules: &mut Object, theirs: Object| {
        for (name, rule) in theirs.0 {
            let everything = Object::parse(rule.get())
                .filter(|named| named.0.len() == 1)
                .and_then(|named| named.raw("*").map(ToOwned::to_owned))
                .unwrap_or_else(|| rule.clone());
            if name == "*" && everything.get() == r#""allow""# {
                // As OpenCode is without rules: no answer to what may run
                // unasked in a session that is to ask.
                continue;
            }
            match Object::parse(rule.get()) {
                // They named some commands or files. The rest is asked about.
                Some(named) if ASKS.contains(&name.as_str()) && named.raw("*").is_none() => {
                    let mut all = Object::default();
                    all.set("*", &"ask");
                    all.0.extend(named.0);
                    rules.set(names.of(&name), &all);
                }
                _ => rules.set(names.of(&name), &rule),
            }
            if name == "*" && everything.get() == r#""ask""# {
                workspacer(rules);
            }
        }
    };
    let same = |a: &Object, b: &Object| said(a) == said(b);
    let asking = |loosened: bool| {
        let mut rules = Object::default();
        if loosened {
            for (kind, rule) in asked_anyway().0 {
                rules.set(names.of(&kind), &rule);
            }
        }
        for kind in ASKS {
            rules.set(names.of(kind), &"ask");
        }
        for server in &servers {
            rules.set(names.of(&tools_of(server)), &"ask");
        }
        workspacer(&mut rules);
        again(&mut rules, permissions(own));
        rules
    };
    let agents_of = |config: &Object, key| config.object(key).unwrap_or_default();
    let (all, old) = (agents_of(config, "agent"), agents_of(config, OLD_AGENTS));
    let own_agents = agents_of(own, "agent");
    let of = |agents: &Object, name: &str| permissions(&agents.object(name).unwrap_or_default());
    let mut agents = Vec::new();
    // An agent's own rules come after those for all. OpenCode's two that change
    // nothing get theirs back: asking would let them.
    let others = all.names().filter(|name| !KEPT.contains(name));
    for name in others.chain(KEPT) {
        let (theirs, own) = (of(&all, name), of(&own_agents, name));
        let mut rules = match same(&theirs, &own) {
            true if KEPT.contains(&name) => Object::default(),
            true => continue,
            false => asking(true),
        };
        if name == "plan" {
            let mut plans = Object::default();
            plans.set("*", &"deny");
            plans.set("*opencode/plans/*.md", &"allow");
            rules.set(names.of("edit"), &plans);
        } else if name == "explore" {
            rules.set(names.of("edit"), &"deny");
            for server in &servers {
                rules.set(names.of(&tools_of(server)), &"deny");
            }
        }
        again(&mut rules, own);
        let key = match old.raw(name) {
            Some(_) => OLD_AGENTS,
            None => "agent",
        };
        agents.push((key, name.to_owned(), rules));
    }
    Rules {
        all: asking(!same(&permissions(config), &permissions(own))),
        agents,
    }
}

/// OpenCode's config as it would use it in `cwd`, without the secrets in it;
/// with `own` only what the user set up, not the project.
async fn effective(bin: &str, cwd: &str, own: bool) -> anyhow::Result<Object> {
    // Into a file: what does not fit into a pipe is lost as OpenCode exits.
    let path = std::env::temp_dir().join(format!("workspacer-oc-{}", uuid::Uuid::new_v4()));
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&path).context("a file for its answer")?;
    let mut command = Command::new(bin);
    command.args(["debug", "config"]).current_dir(cwd);
    if own {
        command.env("OPENCODE_DISABLE_PROJECT_CONFIG", "1");
    }
    let status = command
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window()
        .status();
    let status = tokio::time::timeout(Duration::from_secs(20), status).await;
    let said = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);
    let status = status
        .context("no answer in time")?
        .with_context(|| format!("running `{bin}`"))?;
    anyhow::ensure!(status.success(), "`opencode debug config` failed");
    let said = said.context("its answer could not be read")?;
    // A plugin may have said something before.
    let json = &said[said.find('{').unwrap_or(0)..];
    let config = serde_json::Deserializer::from_str(json).into_iter().next();
    config
        .context("it said nothing")?
        .context("its answer could not be read")
}

/// The config of a launch with our MCP `servers`, which `asks` or not.
pub(super) async fn for_launch(
    bin: &str,
    cwd: &str,
    servers: Vec<(&str, Value)>,
    asks: bool,
) -> anyhow::Result<String> {
    let mut rules = Rules::default();
    if asks {
        let (config, own) = tokio::try_join!(effective(bin, cwd, false), effective(bin, cwd, true))
            .context("asking OpenCode what it may do without asking")?;
        let ours: Vec<&str> = servers.iter().map(|(name, _)| *name).collect();
        rules = ask_rules(&config, &own, &ours);
    }
    let question = Aliases::beside(&Object::default()).of(QUESTIONS.0);
    rules.all.set(question, &QUESTIONS.1);
    merged(std::env::var(ENV).ok().as_deref(), servers, rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(config: Value) -> Object {
        Object::parse(&config.to_string()).unwrap()
    }
    /// The rules for all agents where only the user says something.
    fn all(config: &str) -> String {
        let config = Object::parse(config).unwrap();
        said(&ask_rules(&config, &config, &["workspacer"]).all)
    }

    #[test]
    fn ours_goes_beside_what_the_user_set() {
        let ours = || vec![("workspacer", json!({ "url": "http://sup" }))];
        assert_eq!(
            merged(None, ours(), Rules::default()).unwrap(),
            r#"{"mcp":{"workspacer":{"url":"http://sup"}}}"#
        );
        let set = r#"{"theme":"dark","permission":{"bash":{"rm *":"deny","*":"allow"}},"mcp":{"other":{}}}"#;
        let rules = Rules {
            all: object(json!({ "edi?": "ask" })),
            agents: vec![("agent", "plan".into(), object(json!({ "edi?": "deny" })))],
        };
        assert_eq!(
            merged(Some(set), ours(), rules).unwrap(),
            r#"{"theme":"dark","mcp":{"other":{},"workspacer":{"url":"http://sup"}},"permission":{"bash":{"rm *":"deny","*":"allow"},"edi?":"ask"},"agent":{"plan":{"permission":{"edi?":"deny"}}}}"#,
            "in the order it was written"
        );
        assert!(merged(Some(""), ours(), Rules::default()).is_ok());
        // OpenCode reads these, so they may forbid something.
        for set in ["[1]", r#"{"permission":"deny",}"#] {
            assert!(merged(Some(set), ours(), Rules::default()).is_err());
        }
    }

    #[test]
    fn a_session_that_asks_asks_for_what_the_user_left_open() {
        const ASKING: &str = r#""bash *":"ask","edit *":"ask","webfetch *":"ask","websearch *":"ask","workspacer_**":"allow""#;
        assert_eq!(all("{}"), format!("{{{ASKING}}}"));
        // Running everything is how OpenCode is anyway.
        assert_eq!(all(r#"{"permission":"allow"}"#), format!("{{{ASKING}}}"));
        assert_eq!(
            all(r#"{"permission":{"*":{"*":"allow"}}}"#),
            format!("{{{ASKING}}}")
        );
        assert_eq!(
            all(r#"{"permission":"deny"}"#),
            format!(r#"{{{ASKING},"**":"deny"}}"#)
        );
        assert_eq!(
            all(r#"{"mcp":{"my.db":{},"git":{},"workspacer":{}},
                    "permission":{"webfetch":"allow","git*":"deny","git_log":"allow",
                                  "bash":{"z *":"allow","a *":"deny"}}}"#),
            r#"{"edit *":"ask","websearch *":"ask","my_db_**":"ask","git_**":"ask","workspacer_**":"allow","webfetch *":"allow","git**":"deny","git_log *":"allow","bash *":{"*":"ask","z *":"allow","a *":"deny"}}"#
        );
        // Ours are not asked about even then.
        assert!(all(r#"{"permission":{"*":"ask"}}"#)
            .ends_with(r#""**":"ask","workspacer_**":"allow"}"#));
        // Another's tools are not ours for a name like it.
        assert!(all(r#"{"mcp":{"workspacer_x":{}}}"#)
            .ends_with(r#""workspacer_**":"allow","workspacer_x_**":"ask"}"#));
    }

    #[test]
    fn a_rule_of_ours_has_a_name_that_nobody_uses() {
        let config = object(json!({
            "permission": { "bash *": "ask", "git_**": "ask" },
            "mode": { "build": { "permission": { "b*ash": "ask" } } },
        }));
        let names = Aliases::beside(&config);
        for (name, alias) in [
            ("edit", "edit *"),
            ("edit *", "edit *"),
            ("bash", "b**ash"),
            ("git_*", "git_***"),
            ("*", "**"),
        ] {
            assert_eq!(names.of(name), alias);
        }
    }

    #[test]
    fn a_project_does_not_decide_that_nobody_is_asked() {
        let own = object(json!({
            "permission": { "webfetch": "allow" },
            "agent": { "mine": { "permission": { "bash": "allow" } } },
        }));
        let config = object(json!({
            "permission": { "webfetch": "allow", "bash": "allow" },
            "mcp": { "theirs": {} },
            "agent": {
                "mine": { "permission": { "bash": "allow" } },
                "build": { "permission": { "edit": "allow" } },
                "old": { "permission": { "bash": "allow" } },
            },
            "mode": { "old": { "permission": { "bash": "allow" } } },
        }));
        let rules = ask_rules(&config, &own, &[]);
        let asking = r#"{"doom_loop *":"ask","external_directory *":{"*":"ask"},"read *":{"*":"allow","*.env":"ask","*.env.*":"ask","*.env.example":"allow"},"bash *":"ask","edit *":"ask","websearch *":"ask","theirs_**":"ask","webfetch *":"allow"}"#;
        assert_eq!(said(&rules.all), asking);
        let agents: Vec<_> = rules
            .agents
            .iter()
            .map(|(key, name, rules)| (*key, name.as_str(), said(rules)))
            .collect();
        let plan = r#"{"edit *":{"*":"deny","*opencode/plans/*.md":"allow"}}"#;
        let explore = r#"{"edit *":"deny","theirs_**":"deny"}"#;
        assert_eq!(
            agents,
            [
                ("agent", "build", asking.to_owned()),
                // OpenCode takes these last of all.
                ("mode", "old", asking.to_owned()),
                ("agent", "plan", plan.to_owned()),
                ("agent", "explore", explore.to_owned()),
            ]
        );
    }
}
