//! The ACP agents the hub starts (`acp.agents`), as Settings shows and
//! changes them. Environment values never come here: a read keeps their names
//! only, and a change carries just the ones typed for it.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// One configured agent, without the values of its environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpAgent {
    pub id: String,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// The arguments cannot be typed one per line (one has a line break, is
    /// empty or is not text): the form leaves them alone.
    pub args_fixed: bool,
    /// The names of its environment variables, sorted.
    pub env: Vec<String>,
}

/// A value the user typed that no log may show.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<hidden>")
    }
}

/// One change to the list, made on the hub's current one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpChange {
    Save {
        /// Empty: a new agent, whose id comes from its name.
        id: String,
        name: String,
        command: String,
        /// `None` leaves them as they are.
        args: Option<Vec<String>>,
        /// Variables to set; those not named keep their value.
        set: Vec<(String, Secret)>,
        /// Variables to remove.
        unset: Vec<String>,
    },
    Remove {
        id: String,
    },
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().map(str::trim).unwrap_or_default()
}

/// What Settings may know of `acp.agents`: names of variables, no values. An
/// entry without an id cannot be started or named, and is left out.
pub(crate) fn snapshot(config: &Value) -> Value {
    let rows = config["acp"]["agents"].as_array().into_iter().flatten();
    let agents = rows.filter(|row| !text(row, "id").is_empty()).map(|row| {
        let id = text(row, "id");
        let args: Vec<&str> = row["args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let typed = |arg: &Value| {
            arg.as_str()
                .is_some_and(|arg| parse_args(arg) == [arg.to_owned()])
        };
        let args_fixed = match &row["args"] {
            Value::Null => false,
            Value::Array(all) => !all.iter().all(typed),
            _ => true,
        };
        let env: BTreeSet<&String> = row["env"]
            .as_object()
            .into_iter()
            .flat_map(Map::keys)
            .collect();
        json!({
            "id": id,
            "name": if text(row, "name").is_empty() { id } else { text(row, "name") },
            "command": text(row, "command"),
            "args": args,
            "argsFixed": args_fixed,
            "env": env,
        })
    });
    Value::Array(agents.collect())
}

/// Read [`snapshot`] back.
pub(crate) fn parse(rows: &Value) -> Vec<AcpAgent> {
    let list = |value: &Value| -> Vec<String> {
        let items = value.as_array().into_iter().flatten();
        items.filter_map(Value::as_str).map(str::to_owned).collect()
    };
    let rows = rows.as_array().into_iter().flatten();
    rows.map(|row| AcpAgent {
        id: text(row, "id").to_owned(),
        name: text(row, "name").to_owned(),
        command: text(row, "command").to_owned(),
        args: list(&row["args"]),
        args_fixed: row["argsFixed"] == true,
        env: list(&row["env"]),
    })
    .collect()
}

/// `name` as an id no other agent has: `Gemini CLI` is `gemini-cli`.
fn new_id(name: &str, rows: &[Value]) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = match slug.trim_end_matches('-') {
        "" => "agent",
        slug => slug,
    };
    let taken = |id: &str| rows.iter().any(|row| text(row, "id") == id);
    if !taken(slug) {
        return slug.to_owned();
    }
    (2..)
        .map(|n| format!("{slug}-{n}"))
        .find(|id| !taken(id))
        .expect("the range has no end")
}

impl AcpChange {
    /// The whole `acp.agents` list with the change made. The hub replaces the
    /// list on save, so every other entry goes back as it was read, with
    /// whatever this client does not know in it.
    pub(crate) fn apply(&self, config: &Value) -> Result<Value> {
        let mut rows = match &config["acp"]["agents"] {
            Value::Null => Vec::new(),
            Value::Array(rows) => rows.clone(),
            _ => bail!("acp.agents in the hub's config.yaml is not a list; correct it there first"),
        };
        let find = |rows: &[Value], id: &str| {
            rows.iter()
                .position(|row| text(row, "id") == id)
                .with_context(|| "This agent is no longer in the hub's list")
        };
        match self {
            Self::Remove { id } => {
                // Every entry of that id: a second one would take its place.
                find(&rows, id)?;
                rows.retain(|row| text(row, "id") != id);
            }
            Self::Save {
                id,
                name,
                command,
                args,
                set,
                unset,
            } => {
                let at = if id.is_empty() {
                    rows.push(json!({"id": new_id(name, &rows)}));
                    rows.len() - 1
                } else {
                    find(&rows, id)?
                };
                let row = rows[at]
                    .as_object_mut()
                    .context("The hub's entry for this agent is not editable")?;
                row.insert("name".into(), json!(name));
                row.insert("command".into(), json!(command));
                if let Some(args) = args {
                    row.insert("args".into(), json!(args));
                }
                let mut env = match row.remove("env") {
                    Some(Value::Object(env)) => env,
                    _ => Map::new(),
                };
                env.retain(|key, _| !unset.contains(key));
                for (key, value) in set {
                    env.insert(key.clone(), json!(value.0));
                }
                if !env.is_empty() {
                    row.insert("env".into(), Value::Object(env));
                }
            }
        }
        Ok(Value::Array(rows))
    }
}

/// Arguments typed one per line: each line is one argument, spaces and quotes
/// included, because no shell reads them.
pub fn parse_args(text: &str) -> Vec<String> {
    let lines = text.lines().map(str::trim);
    lines.filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// Environment variables typed `NAME=value`, one per line.
pub fn parse_env(text: &str) -> Result<Vec<(String, Secret)>> {
    let mut env: Vec<(String, Secret)> = Vec::new();
    for (at, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Never the line itself: it may be the secret.
        let bad = || format!("Environment line {} must be NAME=value", at + 1);
        let (name, value) = line.split_once('=').with_context(bad)?;
        let name = name.trim();
        ensure!(
            !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            bad()
        );
        env.retain(|(known, _)| known != name);
        env.push((name.to_owned(), Secret::new(value.trim())));
    }
    Ok(env)
}

/// Why the hub would refuse `command`: it starts a name on its PATH, an
/// absolute path or one under the home directory, never a relative one.
pub fn command_problem(command: &str) -> Option<&'static str> {
    let command = command.trim();
    let drive = command.as_bytes().get(1) == Some(&b':');
    let rooted = command.starts_with(['/', '~', '\\']) || drive;
    if command.is_empty() {
        Some("Enter the command that starts the agent")
    } else if !rooted && (command.contains(['/', '\\']) || command == "." || command == "..") {
        Some("Use a command name, an absolute path or one that starts with ~/")
    } else {
        None
    }
}

/// What a tested agent answered (`launch.models` with `test`): the models it
/// offers, none when it leaves the choice to itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tested {
    pub models: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(id: &str, set: &str, unset: &[&str]) -> AcpChange {
        AcpChange::Save {
            id: id.into(),
            name: "Gemini CLI".into(),
            command: "gemini".into(),
            args: Some(parse_args("--acp\n  a b \n\n")),
            set: parse_env(set).unwrap(),
            unset: unset.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn a_change_touches_one_agent_and_keeps_what_it_does_not_know() {
        let config = json!({"acp": {"agents": [
            {"id": "gemini-cli", "command": "old", "env": {"KEY": "s3cret", "OLD": "1"}, "future": 1},
            {"id": "other", "command": "x", "args": "broken", "env": {"A": "b"}},
            {"command": "no id"},
        ]}});
        let changed = save("gemini-cli", "NEW=a=b", &["OLD"])
            .apply(&config)
            .unwrap();
        assert_eq!(
            changed[0],
            json!({"id": "gemini-cli", "name": "Gemini CLI", "command": "gemini",
                "args": ["--acp", "a b"], "env": {"KEY": "s3cret", "NEW": "a=b"}, "future": 1})
        );
        assert_eq!(changed[1], config["acp"]["agents"][1]);
        assert_eq!(changed[2], config["acp"]["agents"][2]);
        // A new one gets an id of its own from its name.
        let added = save("", "", &[]).apply(&config).unwrap();
        assert_eq!(added[3]["id"], "gemini-cli-2");
        assert!(added[3].get("env").is_none());
        assert_eq!(new_id(" ¿? ", &[]), "agent");
        let removed = AcpChange::Remove {
            id: "gemini-cli".into(),
        };
        assert_eq!(removed.apply(&config).unwrap().as_array().unwrap().len(), 2);
        let gone = AcpChange::Remove { id: "gone".into() };
        assert!(gone.apply(&config).is_err());
        assert!(
            save("", "", &[])
                .apply(&json!({"acp": {"agents": "x"}}))
                .is_err()
        );
    }

    #[test]
    fn arguments_that_do_not_fit_one_per_line_are_left_alone() {
        for (args, fixed) in [
            (json!(["--acp", "two words"]), false),
            (Value::Null, false),
            (json!(["-c", "one\ntwo"]), true),
            (json!(["--profile", ""]), true),
            (json!([" x"]), true),
            (json!(["--port", 8080]), true),
            (json!("--acp"), true),
        ] {
            let config = json!({"acp": {"agents": [{"id": "g", "command": "g", "args": args}]}});
            assert_eq!(parse(&snapshot(&config))[0].args_fixed, fixed, "{args}");
            let mut change = save("g", "", &[]);
            let AcpChange::Save { args: sent, .. } = &mut change else {
                unreachable!()
            };
            *sent = None;
            assert_eq!(change.apply(&config).unwrap()[0]["args"], args);
        }
    }

    #[test]
    fn a_relative_command_is_refused_before_it_is_saved() {
        for ok in ["gemini", "/opt/a", "~/bin/a", "C:\\a\\b.exe"] {
            assert_eq!(command_problem(ok), None, "{ok}");
        }
        for bad in ["", " ", "./a", "bin/a", "..", "a\\b"] {
            assert!(command_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn values_of_the_environment_are_never_read_nor_logged() {
        let config = json!({"acp": {"agents": [
            {"id": "g", "command": "g", "env": {"B": "s3cret", "A": "s3cret"}}, {"command": "x"}]}});
        let read = snapshot(&config);
        assert!(!read.to_string().contains("s3cret"));
        let agents = parse(&read);
        assert_eq!(agents.len(), 1);
        assert_eq!(
            (agents[0].name.as_str(), &agents[0].env[..]),
            ("g", &["A".to_owned(), "B".into()][..])
        );
        assert!(!format!("{:?}", save("g", "KEY=s3cret", &[])).contains("s3cret"));
        let error = parse_env("A=1\nsk-s3cret").unwrap_err().to_string();
        assert_eq!(error, "Environment line 2 must be NAME=value");
        assert!(parse_env("1A=x").is_err() && parse_env("A B=x").is_err());
        assert_eq!(parse_env("A=1\nA=2\n").unwrap().len(), 1);
    }
}
