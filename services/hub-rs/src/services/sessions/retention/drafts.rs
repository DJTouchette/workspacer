//! What the user typed in the desktop app on this computer and has not sent:
//! message drafts, half-answered questions and comments on changes. The app
//! keeps them in files of its own beside its settings; the hub only reads
//! which sessions they are for.
use anyhow::{Context as _, Result};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

type Entries = BTreeMap<String, Value>;

/// The sessions with something unsent in any of the settings `folders`.
pub(super) fn sessions(folders: &[PathBuf]) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for folder in folders {
        // `draft:<session>` and `answers:<session>\0<question card>`.
        for (key, entry) in entries(&folder.join("native-drafts"))? {
            let named = key
                .strip_prefix("draft:")
                .or_else(|| key.strip_prefix("answers:")?.split('\0').next());
            let typed = entry
                .as_object()
                .is_none_or(|entry| entry.iter().any(|(key, value)| key != "at" && said(value)));
            if let Some(id) = named.filter(|_| typed) {
                ids.insert(id.to_owned());
            }
        }
        // By session, or by another place whose name no session has.
        for (place, entry) in entries(&folder.join("native-review-comments"))? {
            if said(&entry["comments"]) {
                ids.insert(place);
            }
        }
    }
    Ok(ids)
}

/// Whether there is any text or choice in `value`.
fn said(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(values) => values.iter().any(said),
        Value::Object(values) => values.values().any(said),
        _ => true,
    }
}

/// What every file in `folder` has: one per hub the app was used with.
fn entries(folder: &Path) -> Result<Vec<(String, Value)>> {
    let files = match std::fs::read_dir(folder) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        files => files.with_context(|| folder.display().to_string())?,
    };
    let mut entries = Vec::new();
    for file in files {
        let path = file?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let read = match std::fs::read(&path) {
            // Renamed away since: the app replaces them as it saves.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            read => read.map_err(anyhow::Error::from),
        };
        let read = read.and_then(|bytes| Ok(serde_json::from_slice::<Entries>(&bytes)?));
        entries.extend(read.with_context(|| path.display().to_string())?);
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_what_somebody_typed_counts_and_a_broken_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let folders = [dir.path().to_path_buf(), dir.path().join("none")];
        assert!(sessions(&folders).unwrap().is_empty());
        let drafts = dir.path().join("native-drafts");
        let comments = dir.path().join("native-review-comments");
        std::fs::create_dir_all(&drafts).unwrap();
        std::fs::create_dir_all(&comments).unwrap();
        let kept = json!({
            "new": {"at": 1, "text": "a new session"},
            "draft:typed": {"at": 1, "text": "half a"},
            "draft:blank": {"at": 1, "text": " ", "typed": [""]},
            "draft:attached": {"at": 1, "files": [{"name": "a.png", "path": "/a.png"}]},
            "answers:asked\0card 1": {"at": 1, "typed": ["", "yes"]},
            "answers:chosen\0card": {"at": 1, "picks": [[], [0]]},
            "answers:unanswered\0card": {"at": 1, "typed": ["", ""], "picks": [[]]},
        });
        std::fs::write(drafts.join("a.json"), kept.to_string()).unwrap();
        std::fs::write(drafts.join("b.json.tmp"), "{").unwrap();
        let kept = json!({
            "reviewed": {"at": 1, "comments": [{"body": "why?"}]},
            "read": {"at": 1, "comments": []},
        });
        std::fs::write(comments.join("a.json"), kept.to_string()).unwrap();
        let found = sessions(&folders).unwrap();
        let found: Vec<_> = found.iter().map(String::as_str).collect();
        assert_eq!(found, ["asked", "attached", "chosen", "reviewed", "typed"]);
        std::fs::write(drafts.join("b.json"), "{\"draft:x\":").unwrap();
        let error = sessions(&folders).unwrap_err();
        assert!(format!("{error:#}").contains("b.json"), "{error:#}");
    }
}
