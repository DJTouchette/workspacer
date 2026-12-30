//! Project commands: the named commands saved for a project folder and run
//! from the app with a button. The hub keeps them in its config
//! (`scripts.<path>`, `[{name, command}]`, the map the retired Electron app
//! wrote and `script:<name>` in a project's worktree setup reads), takes them
//! from its owner only, and runs one by name (`terminals.run`): this client
//! never sends a command's text to be run, and nothing is read from the
//! repository.
use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};

use super::projects::{resolve_key, same_dir};

pub const MAX_NAME_CHARS: usize = 40;
/// The config section, by project folder.
pub(crate) const SECTION: &str = "scripts";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectCommand {
    pub name: String,
    pub command: String,
}

impl ProjectCommand {
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
        }
    }
}

/// What the hub holds for one project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    pub commands: Vec<ProjectCommand>,
    /// It also holds something `commands` cannot say, which saving them
    /// would lose: such a project's commands are only edited in the file.
    pub odd: bool,
}

impl Saved {
    /// What another spelling of the same folder holds.
    pub(crate) fn join(&mut self, other: Saved) {
        self.odd |= other.odd
            || (!self.commands.is_empty()
                && !other.commands.is_empty()
                && self.commands != other.commands);
        if self.commands.is_empty() {
            self.commands = other.commands;
        }
    }
}

/// One `scripts` entry.
pub fn parse(entry: &Value) -> Saved {
    let commands = rows(entry);
    let held = match entry {
        Value::Null => 0,
        Value::Array(rows) => rows.len(),
        Value::Object(map) => map.len(),
        _ => 1,
    };
    let odd = commands.len() != held
        || (commands.iter()).any(|command| command.command.contains(['\n', '\r']));
    Saved { commands, odd }
}

fn rows(entry: &Value) -> Vec<ProjectCommand> {
    entry
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|saved| {
            let text = |key: &str| {
                saved[key]
                    .as_str()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
            };
            Some(ProjectCommand::new(text("name")?, text("command")?))
        })
        .collect()
}

/// The commands as typed, trimmed and without the blank rows; the error is
/// the user's to fix.
pub fn normalized(commands: Vec<ProjectCommand>) -> Result<Vec<ProjectCommand>> {
    let mut kept: Vec<ProjectCommand> = Vec::new();
    for typed in commands {
        let row = ProjectCommand::new(typed.name.trim(), typed.command.trim());
        if row.name.is_empty() && row.command.is_empty() {
            continue;
        }
        ensure!(
            !row.name.is_empty(),
            "Give the command “{}” a name",
            row.command
        );
        ensure!(
            !row.command.is_empty(),
            "“{}” has no command to run",
            row.name
        );
        ensure!(
            row.name.chars().count() <= MAX_NAME_CHARS && !row.name.contains(char::is_control),
            "Use a command name of at most {MAX_NAME_CHARS} characters"
        );
        ensure!(
            !kept.iter().any(|other| other.name == row.name),
            "Two commands are named “{}”",
            row.name
        );
        kept.push(row);
    }
    Ok(kept)
}

/// The commands `config` holds for `dir`.
pub(crate) fn of(config: &Value, dir: &str) -> Saved {
    let mut saved = Saved::default();
    let map = config[SECTION].as_object();
    for (key, entry) in map.into_iter().flatten() {
        if same_dir(key, dir) {
            saved.join(parse(entry));
        }
    }
    saved
}

/// The `scripts` part of a save that gives `dir` these commands: its own
/// entries only, since the hub merges the map by folder. Fields this client
/// does not know stay on a command that keeps its name.
pub(crate) fn patch(config: &Value, dir: &str, commands: &[ProjectCommand]) -> Value {
    let empty = Map::new();
    let map = config[SECTION].as_object().unwrap_or(&empty);
    let mut keys: Vec<String> = map
        .keys()
        .filter(|key| same_dir(key, dir))
        .cloned()
        .collect();
    if keys.is_empty() {
        keys.push(resolve_key(map, dir));
    }
    let entry = |key: &str| -> Value {
        commands
            .iter()
            .map(|command| {
                let mut saved = map
                    .get(key)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|saved| saved["name"].as_str().map(str::trim) == Some(&command.name))
                    .filter(|saved| saved.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                saved["name"] = json!(command.name);
                saved["command"] = json!(command.command);
                saved
            })
            .collect()
    };
    Value::Object(
        keys.into_iter()
            .map(|key| {
                let value = entry(&key);
                (key, value)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_commands_are_trimmed_and_checked() {
        let typed = |rows: &[(&str, &str)]| {
            normalized(
                rows.iter()
                    .map(|(name, command)| ProjectCommand::new(*name, *command))
                    .collect(),
            )
        };
        assert_eq!(
            typed(&[(" dev ", " npm run dev "), ("", " "), ("test", "make test")]).unwrap(),
            [
                ProjectCommand::new("dev", "npm run dev"),
                ProjectCommand::new("test", "make test")
            ]
        );
        let long = "x".repeat(MAX_NAME_CHARS + 1);
        for (rows, why) in [
            (&[("", "make")][..], "a name"),
            (&[("dev", " ")], "no command"),
            (&[("dev", "a"), ("dev ", "b")], "Two commands"),
            (&[(&long, "a")], "at most"),
        ] {
            let error = typed(rows).unwrap_err().to_string();
            assert!(error.contains(why), "{error}");
        }
    }

    #[test]
    fn a_save_changes_one_folder_and_keeps_what_it_does_not_know() {
        let config = json!({"scripts": {
            "/work/app": [{"name": "dev", "command": "old", "icon": "play"}, {"name": "gone", "command": "x"}],
            "/work/other": [{"name": "deploy", "command": "make deploy"}],
        }});
        assert_eq!(of(&config, "/work/app/").commands.len(), 2);
        assert_eq!(of(&config, "/work"), Saved::default());
        let commands = [
            ProjectCommand::new("dev", "npm run dev"),
            ProjectCommand::new("test", "make"),
        ];
        assert_eq!(
            patch(&config, "/work/app/", &commands),
            json!({"/work/app": [
                {"name": "dev", "command": "npm run dev", "icon": "play"},
                {"name": "test", "command": "make"},
            ]})
        );
        assert_eq!(patch(&config, "/work/app", &[]), json!({"/work/app": []}));
        assert_eq!(patch(&json!({}), "/new", &[]), json!({"/new": []}));
    }

    #[test]
    fn an_entry_saving_would_cut_short_is_odd() {
        let dev = json!([{"name": "dev", "command": "npm run dev"}]);
        for (scripts, odd) in [
            (json!({"/a": dev}), false),
            (json!({"/a": []}), false),
            (json!({"/a": {}}), false),
            (json!({"/a": dev, "/a/": []}), false),
            (json!({"/a": dev, "/a/": dev}), false),
            (json!({"/a": dev, "/b": {"build": "make"}}), false),
            (json!({"/a": {"build": "make"}}), true),
            (json!({"/a": "make"}), true),
            (json!({"/a": [{"name": "dev"}]}), true),
            (json!({"/a": [{"name": "dev", "command": "a\nb"}]}), true),
            (
                json!({"/a": dev, "/a/": [{"name": "x", "command": "y"}]}),
                true,
            ),
        ] {
            assert_eq!(of(&json!({"scripts": scripts}), "/a").odd, odd, "{scripts}");
        }
    }
}
