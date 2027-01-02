//! What the user typed in the desktop app on this computer and has not sent:
//! message drafts, half-answered questions and comments on changes; and the
//! chats it shows side by side. The app keeps them in files of its own beside
//! its settings; the hub only reads which sessions they are for.
use anyhow::{Context as _, Result};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

type Entries = BTreeMap<String, Value>;

/// The sessions with something unsent, named in something unsent, or in a
/// split, in any of the settings `folders`.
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
            // Sessions picked into the text with `@`.
            let refs = entry["refs"].as_array().into_iter().flatten();
            let picked = refs.filter_map(|picked| picked["kind"]["Session"]["key"].as_str());
            ids.extend(picked.map(str::to_owned));
        }
        // By session, or by another place whose name no session has.
        for (place, entry) in entries(&folder.join("native-review-comments"))? {
            if said(&entry["comments"]) {
                ids.insert(place);
            }
        }
        // By hub.
        for splits in file(&folder.join("native-splits.json"))?.values() {
            let splits = splits["all"].as_array().into_iter().flatten();
            let chats = splits
                .filter_map(|split| split["chats"].as_array())
                .flatten();
            ids.extend(chats.filter_map(Value::as_str).map(str::to_owned));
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
        // One renamed away since has none: the app replaces them as it saves.
        entries.extend(self::file(&path)?);
    }
    Ok(entries)
}

/// What the file at `path` has; nothing when there is none.
fn file(path: &Path) -> Result<Entries> {
    let read = match std::fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Entries::new()),
        read => read.map_err(anyhow::Error::from),
    };
    read.and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
        .with_context(|| path.display().to_string())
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
            "new": {"at": 1, "text": "as @a did", "refs": [
                {"kind": "Ticket", "label": "P-1"},
                {"kind": {"Session": {"key": "referred", "note": ""}}},
            ]},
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
        let splits = dir.path().join("native-splits.json");
        let kept = json!({"hub": {"all": [{"id": 1, "chats": ["split-a", "split-b"]}], "open": 1}});
        std::fs::write(&splits, kept.to_string()).unwrap();
        let found = sessions(&folders).unwrap();
        let found: Vec<_> = found.iter().map(String::as_str).collect();
        assert_eq!(
            found,
            [
                "asked", "attached", "chosen", "referred", "reviewed", "split-a", "split-b",
                "typed"
            ]
        );
        std::fs::write(&splits, "{").unwrap();
        assert!(sessions(&folders).is_err());
        std::fs::write(&splits, "{}").unwrap();
        std::fs::write(drafts.join("b.json"), "{\"draft:x\":").unwrap();
        let error = sessions(&folders).unwrap_err();
        assert!(format!("{error:#}").contains("b.json"), "{error:#}");
    }
}
