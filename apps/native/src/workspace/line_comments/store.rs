//! Comments on this device, one private file per hub beside the settings:
//! they are drafts, and no other client can show them yet.
use super::LineComment;
use crate::sessions::kept_drafts::write_private;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Most places with comments kept; past this the least recently changed go.
const MAX_PLACES: usize = 256;
/// The largest file read or written. What the limits on comments allow is
/// far below this for any review one can read.
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Comments by where they belong: a session's id, or whatever else the page
/// names the place by.
pub type Comments = BTreeMap<String, Vec<LineComment>>;

#[derive(Default, Serialize, Deserialize)]
struct Place {
    /// When it last changed (ms since the epoch).
    #[serde(default)]
    at: i64,
    /// Read one by one: a comment another version wrote differently costs
    /// that comment, not the file.
    #[serde(default)]
    comments: Vec<serde_json::Value>,
}

/// Where this device keeps the comments made on one hub.
pub fn path(settings: &Path, scope: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    settings
        .with_file_name("native-review-comments")
        .join(format!("{:x}.json", Sha256::digest(scope.as_bytes())))
}

fn read(path: &Path) -> anyhow::Result<BTreeMap<String, Place>> {
    let file = match std::fs::File::open(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        file => file?,
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= MAX_BYTES, "the file is too large");
    Ok(serde_json::from_slice(&bytes)?)
}

/// The comments kept in `path`. A file that cannot be read has none, and is
/// set aside by the next [`save`].
pub fn load(path: &Path) -> Comments {
    read(path)
        .unwrap_or_default()
        .into_iter()
        .map(|(place, kept)| {
            let comments = kept
                .comments
                .into_iter()
                .filter_map(|value| serde_json::from_value::<LineComment>(value).ok())
                .filter(LineComment::valid)
                .collect();
            (place, comments)
        })
        .filter(|(_, comments): &(_, Vec<_>)| !comments.is_empty())
        .collect()
}

/// Write what changed from `before` to `now`. Other places stay as the file
/// has them: another window of the app may have written those.
pub fn save(path: &Path, before: &Comments, now: &Comments, at: i64) -> anyhow::Result<()> {
    let mut stored = match read(path) {
        Ok(stored) => stored,
        Err(error) => {
            // Writing over it would lose what someone may still get back.
            eprintln!("Review comments could not be read ({error}); set the file aside");
            std::fs::rename(path, path.with_extension("json.unreadable"))?;
            BTreeMap::new()
        }
    };
    for place in before.keys().filter(|place| !now.contains_key(*place)) {
        stored.remove(place);
    }
    for (place, comments) in now {
        if before.get(place) == Some(comments) {
            continue;
        }
        if comments.is_empty() {
            stored.remove(place);
            continue;
        }
        let comments = comments
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?;
        stored.insert(place.clone(), Place { at, comments });
    }
    let bytes = loop {
        let bytes = serde_json::to_vec(&stored)?;
        if stored.len() <= MAX_PLACES && bytes.len() as u64 <= MAX_BYTES {
            break bytes;
        }
        // The least recently changed goes; the only one is never dropped
        // without a word.
        anyhow::ensure!(stored.len() > 1, "there are too many to keep");
        let oldest = stored.iter().min_by_key(|(_, place)| place.at);
        if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
            stored.remove(&oldest);
        }
    };
    if stored.is_empty() {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    write_private(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::super::tests::comment;
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wks-comments-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        path(&dir.join("native-settings.json"), "hub")
    }

    fn one(place: &str, body: &str) -> Comments {
        Comments::from([(place.to_owned(), vec![comment("1", "a.rs", 3, body)])])
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn comments_come_back_and_only_the_user_can_read_them() {
        let path = scratch("private");
        assert!(load(&path).is_empty());
        let now = one("a", "why?");
        save(&path, &Comments::new(), &now, 1).unwrap();
        assert_eq!(load(&path), now);
        assert_ne!(path, super::path(&path, "another hub"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        // The last one deleted leaves no file.
        save(&path, &now, &Comments::from([("a".into(), vec![])]), 2).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_save_leaves_what_another_window_wrote() {
        let path = scratch("merge");
        let mine = one("a", "mine");
        save(&path, &Comments::new(), &mine, 1).unwrap();
        save(&path, &Comments::new(), &one("b", "theirs"), 2).unwrap();
        save(&path, &mine, &Comments::new(), 3).unwrap();
        assert_eq!(load(&path), one("b", "theirs"));
    }

    #[test]
    fn a_broken_or_huge_file_has_no_comments_and_is_set_aside() {
        for (name, bytes) in [
            ("broken", b"{broken".to_vec()),
            ("huge", vec![b' '; MAX_BYTES as usize + 1]),
        ] {
            let path = scratch(name);
            put(&path, &bytes);
            assert!(load(&path).is_empty());
            let now = one("a", "new");
            save(&path, &Comments::new(), &now, 1).unwrap();
            assert_eq!(load(&path), now);
            let aside = path.with_extension("json.unreadable");
            assert_eq!(std::fs::metadata(aside).unwrap().len(), bytes.len() as u64);
        }
    }

    #[test]
    fn a_comment_that_makes_no_sense_is_left_out() {
        let path = scratch("partial");
        let good = serde_json::to_value(comment("1", "a.rs", 3, "x")).unwrap();
        let bad = |key: &str, value: serde_json::Value| {
            let mut bad = good.clone();
            bad[key] = value;
            bad
        };
        let comments = serde_json::json!([
            good,
            bad("lines", serde_json::json!([9, 2])),
            bad("body", serde_json::json!("x".repeat(9_000))),
            bad("view", serde_json::json!({"kind": "from the future"})),
            7,
        ]);
        let file = serde_json::json!({"a": {"at": 1, "comments": comments}, "b": {}});
        put(&path, file.to_string().as_bytes());
        assert_eq!(load(&path), one("a", "x"));
    }

    #[test]
    fn the_file_is_bounded() {
        let path = scratch("bounded");
        save(&path, &Comments::new(), &one("old", "x"), 1).unwrap();
        let many: Comments = (0..MAX_PLACES)
            .flat_map(|n| one(&format!("s{n}"), "x"))
            .collect();
        save(&path, &Comments::new(), &many, 2).unwrap();
        assert_eq!(load(&path), many);
    }
}
