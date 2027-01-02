//! `chats` in config.yaml: how long this machine keeps its chats and what the
//! tools in them returned, and where a chat is backed up before it expires.
//!
//! config-defaults.json has none of it: what is absent counts as the
//! defaults here, so an older version has nothing to write over.
use serde_json::Value;
use std::path::Path;

/// Days; 0 is forever.
pub const DEFAULT_KEEP_DAYS: u32 = 0;
pub const DEFAULT_TOOL_OUTPUT_DAYS: u32 = 90;
pub const MAX_DAYS: u32 = 36_500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keeping {
    pub keep_days: u32,
    pub tool_output_days: u32,
    /// Empty: a chat expires without a backup.
    pub backup_folder: String,
}

impl Default for Keeping {
    fn default() -> Self {
        Self {
            keep_days: DEFAULT_KEEP_DAYS,
            tool_output_days: DEFAULT_TOOL_OUTPUT_DAYS,
            backup_folder: String::new(),
        }
    }
}

/// What `config` says, or why it cannot be followed.
pub fn read(config: &Value) -> Result<Keeping, String> {
    match config.get("chats") {
        None | Some(Value::Null) => Ok(Keeping::default()),
        Some(section) => parse(section),
    }
}

/// As [`read`], of the section alone: also how `chats.setRetention` gives it.
pub fn parse(section: &Value) -> Result<Keeping, String> {
    if !section.is_object() {
        return Err("chats in the settings must be a group of settings".into());
    }
    let days = |key: &str, default: u32| {
        match &section[key] {
        Value::Null => Ok(default),
        value => value
            .as_u64()
            // A YAML writer may put 90 as 90.0.
            .or_else(|| {
                value
                    .as_f64()
                    .filter(|days| days.fract() == 0.0 && *days >= 0.0)
                    .map(|days| days as u64)
            })
            .and_then(|days| u32::try_from(days).ok())
            .filter(|days| *days <= MAX_DAYS)
            .ok_or_else(|| {
                format!(
                    "chats.{key} must be a whole number of days from 1 to {MAX_DAYS}, or 0 for forever"
                )
            }),
    }
    };
    let backup_folder = match &section["backupFolder"] {
        Value::Null => String::new(),
        Value::String(folder) => folder.clone(),
        _ => return Err("chats.backupFolder must be the full path of a folder".into()),
    };
    if !backup_folder.is_empty() && !Path::new(&backup_folder).is_absolute() {
        return Err("chats.backupFolder must be the full path of a folder".into());
    }
    Ok(Keeping {
        keep_days: days("keepDays", DEFAULT_KEEP_DAYS)?,
        tool_output_days: days("toolOutputDays", DEFAULT_TOOL_OUTPUT_DAYS)?,
        backup_folder,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chats_stay_and_tool_output_goes_after_90_days_until_the_user_chooses() {
        for config in [json!({}), json!({"chats": {}}), json!({"chats": null})] {
            let keeping = read(&config).unwrap();
            assert_eq!((keeping.keep_days, keeping.tool_output_days), (0, 90));
            assert_eq!(keeping.backup_folder, "");
        }
        let config = json!({"chats": {"keepDays": 365.0, "toolOutputDays": 0, "backupFolder": "", "later": 1}});
        let keeping = read(&config).unwrap();
        assert_eq!((keeping.keep_days, keeping.tool_output_days), (365, 0));
    }

    #[test]
    fn a_value_that_makes_no_sense_is_refused_and_never_taken_as_a_default() {
        for chats in [
            json!(5),
            json!([]),
            json!({"keepDays": -1}),
            json!({"keepDays": 1.5}),
            json!({"keepDays": "30"}),
            json!({"keepDays": true}),
            json!({"keepDays": 36501}),
            json!({"toolOutputDays": 1e30}),
            json!({"backupFolder": "backups"}),
            json!({"backupFolder": "~/backups"}),
            json!({"backupFolder": 3}),
        ] {
            read(&json!({"chats": chats})).expect_err(&chats.to_string());
        }
    }
}
