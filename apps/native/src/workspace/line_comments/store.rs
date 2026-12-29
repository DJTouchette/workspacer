//! Comments on this device, one private file per hub beside the settings:
//! they are drafts, and no other client can show them yet.
use super::LineComment;
use crate::sessions::kept_drafts::write_private;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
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
    comments_of(&read(path).unwrap_or_default())
}

fn comments_of(stored: &BTreeMap<String, Place>) -> Comments {
    stored
        .iter()
        .map(|(place, kept)| {
            let mut comments: Vec<_> = kept.comments.iter().filter_map(comment_of).collect();
            super::sort(&mut comments);
            (place.clone(), comments)
        })
        .filter(|(_, comments)| !comments.is_empty())
        .collect()
}

fn comment_of(value: &serde_json::Value) -> Option<LineComment> {
    LineComment::deserialize(value)
        .ok()
        .filter(LineComment::valid)
}

/// One comment that this window changed from `base` to `mine` while another
/// wrote `theirs`: each change is kept, and `mine` wins over the same one.
fn merge(base: &LineComment, mine: &LineComment, theirs: &LineComment) -> LineComment {
    let mut merged = theirs.clone();
    if mine.body != base.body {
        merged.body = mine.body.clone();
    }
    // It was sent as one of them read. What reads otherwise still waits.
    merged.sent_at = if mine.body == theirs.body {
        match mine.sent_at == base.sent_at {
            true => theirs.sent_at,
            false => mine.sent_at,
        }
    } else if merged.body == mine.body {
        mine.sent_at
    } else {
        theirs.sent_at
    };
    merged.posting = if mine.body == theirs.body {
        // Settled here, it may be out again with another window's review.
        let newer = mine.posting.is_none() && theirs.posting != base.posting;
        match mine.posting == base.posting || newer {
            true => theirs.posting.clone(),
            false => mine.posting.clone(),
        }
    } else if merged.body == mine.body {
        mine.posting.clone()
    } else {
        theirs.posting.clone()
    };
    let found = |c: &LineComment| (c.lines, c.view.clone(), c.outdated, c.repeated);
    if found(mine) != found(base) {
        (merged.lines, merged.view, merged.outdated, merged.repeated) = found(mine);
    }
    merged
}

/// The comments of one place as they are to be stored: `base` is what this
/// window last read or wrote, `now` what it has, `stored` what is there.
fn merged(
    base: &[LineComment],
    now: &[LineComment],
    stored: Vec<serde_json::Value>,
) -> serde_json::Result<Vec<serde_json::Value>> {
    let named = |all: &[LineComment], id: &str| all.iter().find(|c| c.id == id).cloned();
    let mut kept = Vec::new();
    let mut there = Vec::new();
    for value in stored {
        // One this version cannot read is another's to keep.
        let Some(theirs) = comment_of(&value) else {
            kept.push(value);
            continue;
        };
        there.push(theirs.id.clone());
        match (named(base, &theirs.id), named(now, &theirs.id)) {
            // Deleted here.
            (Some(_), None) => {}
            (None, None) => kept.push(value),
            (Some(base), Some(mine)) => {
                kept.push(serde_json::to_value(merge(&base, &mine, &theirs))?)
            }
            (None, Some(mine)) => kept.push(serde_json::to_value(mine)?),
        }
    }
    for mine in now.iter().filter(|mine| !there.contains(&mine.id)) {
        // Gone from the file, it was deleted there. That it moved, or was
        // sent, does not bring it back; words written since do, and so does
        // finding out that it was never sent.
        let deleted = named(base, &mine.id).is_some_and(|base| {
            mine.body == base.body && !(base.sent_at.is_some() && mine.sent_at.is_none())
        });
        if !deleted {
            kept.push(serde_json::to_value(mine)?);
        }
    }
    Ok(kept)
}

/// Write what changed from `before` to `now`, comment by comment: another
/// window of the app may have written others since, to the same session too.
/// Returns what the file holds then.
pub fn save(path: &Path, before: &Comments, now: &Comments, at: i64) -> anyhow::Result<Comments> {
    let nothing = Comments::new();
    let mut before = before;
    let mut stored = match read(path) {
        Ok(stored) => stored,
        Err(error) => {
            // Writing over it would lose what someone may still get back.
            eprintln!("Review comments could not be read ({error}); set the file aside");
            std::fs::rename(path, path.with_extension("json.unreadable"))?;
            // What it lacks now was not deleted.
            before = &nothing;
            BTreeMap::new()
        }
    };
    let places: BTreeSet<&String> = before.keys().chain(now.keys()).collect();
    for place in places {
        let of = |all: &Comments| all.get(place).cloned().unwrap_or_default();
        let (base, mine) = (of(before), of(now));
        if base == mine {
            continue;
        }
        let there = stored.remove(place).unwrap_or_default();
        let comments = merged(&base, &mine, there.comments)?;
        if !comments.is_empty() {
            stored.insert(place.clone(), Place { at, comments });
        }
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
            _ => Ok(Comments::new()),
        };
    }
    write_private(path, &bytes)?;
    Ok(comments_of(&stored))
}

#[cfg(test)]
mod tests {
    use super::super::tests::comment;
    use super::*;
    use crate::workspace::line_comments::Posting;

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
    fn two_windows_on_one_session_keep_each_others_comments() {
        let path = scratch("same-session");
        let of = |comments: &[LineComment]| Comments::from([("a".to_owned(), comments.to_vec())]);
        let [one, two, three] =
            [("1", 1), ("2", 2), ("3", 3)].map(|(id, line)| comment(id, "a.rs", line, id));
        let start = of(&[one.clone(), two.clone()]);
        save(&path, &Comments::new(), &start, 1).unwrap();
        // One window sends the first, deletes the second and adds a third.
        let mut sent = one.clone();
        sent.sent_at = Some(5);
        let theirs = of(&[sent.clone(), three.clone()]);
        assert_eq!(save(&path, &start, &theirs, 2).unwrap(), theirs);
        // The other, not knowing, finds both on other lines and adds one.
        let mut moved = one.clone();
        (moved.lines, moved.outdated) = ((9, 9), true);
        let mut also = two.clone();
        also.lines = (8, 8);
        let four = comment("4", "a.rs", 4, "4");
        let mine = of(&[moved.clone(), also, four.clone()]);
        let after = save(&path, &start, &mine, 3).unwrap();
        moved.sent_at = Some(5);
        assert_eq!(after, of(&[three.clone(), four.clone(), moved.clone()]));
        assert_eq!(load(&path), after);
        // A stale window's own words are not lost, and wait to be sent.
        let mut written = one.clone();
        written.body = "rewritten".into();
        let mut again = two.clone();
        again.body = "still wanted".into();
        let mine = of(&[written.clone(), again.clone()]);
        let after = save(&path, &start, &mine, 4).unwrap();
        let rewritten = after["a"].iter().find(|c| c.id == "1").unwrap();
        assert_eq!(
            (rewritten.body.as_str(), rewritten.sent_at),
            ("rewritten", None)
        );
        assert_eq!(rewritten.lines, (9, 9), "where the other found it");
        assert!(after["a"].contains(&again));
        // Deleting what one knows of leaves what one does not.
        let after = save(&path, &start, &Comments::new(), 5).unwrap();
        assert_eq!(after, of(&[three, four]));
    }

    #[test]
    fn a_settled_review_does_not_clear_a_newer_one() {
        let sent = |request: Option<&str>| {
            let mut all = one("pr:x", "Why?");
            all.get_mut("pr:x").unwrap()[0].posting = request.map(|request| Posting {
                request: request.into(),
                nth: 0,
            });
            all
        };
        let path = scratch("posting");
        save(&path, &Comments::new(), &sent(Some("new")), 1).unwrap();
        let kept = save(&path, &sent(Some("old")), &sent(None), 2).unwrap();
        assert_eq!(kept, sent(Some("new")));
        let kept = save(&path, &kept, &sent(None), 3).unwrap();
        assert_eq!(kept, sent(None));
    }

    #[test]
    fn a_file_broken_meanwhile_deletes_nothing() {
        let path = scratch("broken-later");
        let before = one("a", "mine");
        put(&path, b"{broken");
        let mut now = before.clone();
        now.get_mut("a")
            .unwrap()
            .push(comment("2", "b.rs", 1, "new"));
        assert_eq!(save(&path, &before, &now, 1).unwrap(), now);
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
