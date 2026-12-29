//! What the user typed and has not sent, kept on this device so a quit, a
//! crash or an update does not lose it: each session's composer draft with the
//! quotes and files above it, the half-typed answers to an agent's questions, and the first message of a
//! new session. One private file per hub, beside the settings.
use crate::workspace::references::Choice;
use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The first message on the New session form.
pub const NEW_SESSION: &str = "new";
const DRAFT: &str = "draft:";
const ANSWERS: &str = "answers:";
/// Most entries kept; past this the least recently changed go. A session
/// deleted from another client never says so here.
const MAX_ENTRIES: usize = 256;

/// A file attached to a draft, already at the hub.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeptFile {
    pub name: String,
    /// Where the hub stored it.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

impl KeptFile {
    /// Whether the hub may have removed it by `now`; a day early, so it is
    /// still there while the message is written.
    pub fn expired(&self, now: i64) -> bool {
        use workspacer_kernel::attachment::{KEPT_FOR_MS, stored_at};
        let stored = self.path.rsplit(['/', '\\']).next().and_then(stored_at);
        stored.is_some_and(|at| at + KEPT_FOR_MS - 24 * 60 * 60 * 1000 < now)
    }
}

/// One kept draft: `text` with its `quotes` and `files`, or a question card's answers by
/// question.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The quotes waiting above the text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quotes: Vec<String>,
    /// What was picked into the text with `#` and `@`, while it names it.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "known")]
    pub refs: Vec<Choice>,
    /// The files attached to it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<KeptFile>,
    /// The typed answer per question ("" = none). Never a secret one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub typed: Vec<String>,
    /// The options chosen per question.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub picks: Vec<Vec<usize>>,
}

/// The entries this build can read: one a later build wrote must not cost
/// every draft in the file.
fn known<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<Choice>, D::Error> {
    let entries = Vec::<serde_json::Value>::deserialize(from)?;
    let read = |entry| serde_json::from_value(entry).ok();
    Ok(entries.into_iter().filter_map(read).collect())
}

impl Kept {
    pub fn text(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.quotes.is_empty()
            && self.files.is_empty()
            && self.typed.iter().all(|t| t.trim().is_empty())
            && self.picks.iter().all(Vec::is_empty)
    }
}

/// Everything unsent, by [`draft_key`], [`answers_key`] or [`NEW_SESSION`].
pub type Drafts = BTreeMap<String, Kept>;

pub fn draft_key(session: &str) -> String {
    format!("{DRAFT}{session}")
}

/// The session a [`draft_key`] names.
pub fn draft_session(key: &str) -> Option<&str> {
    key.strip_prefix(DRAFT)
}

/// `card` names one question card within its session.
pub fn answers_key(session: &str, card: &str) -> String {
    format!("{ANSWERS}{session}\0{card}")
}

pub fn is_answers(key: &str) -> bool {
    key.starts_with(ANSWERS)
}

/// Whether `key` belongs to `session`: its draft or one of its cards.
pub fn of_session(key: &str, session: &str) -> bool {
    draft_session(key) == Some(session)
        || key
            .strip_prefix(ANSWERS)
            .and_then(|rest| rest.split_once('\0'))
            .is_some_and(|(id, _)| id == session)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    /// When it last changed (ms since the epoch).
    at: i64,
    #[serde(flatten)]
    kept: Kept,
}

/// Where this device keeps the drafts for one hub.
pub fn path(settings: &Path, scope: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    settings
        .with_file_name("native-drafts")
        .join(format!("{:x}.json", Sha256::digest(scope.as_bytes())))
}

fn read(path: &Path) -> BTreeMap<String, Stored> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn load(path: &Path) -> Drafts {
    read(path)
        .into_iter()
        .map(|(key, stored)| (key, stored.kept))
        .filter(|(_, kept)| !kept.is_empty())
        .collect()
}

/// Write what changed from `before` to `now`. Other entries stay as the file
/// has them: another window of the app may have written those.
pub fn save(path: &Path, before: &Drafts, now: &Drafts, at: i64) -> anyhow::Result<()> {
    let mut stored = read(path);
    for key in before.keys().filter(|key| !now.contains_key(*key)) {
        stored.remove(key);
    }
    for (key, kept) in now {
        if before.get(key) != Some(kept) {
            let kept = kept.clone();
            stored.insert(key.clone(), Stored { at, kept });
        }
    }
    while stored.len() > MAX_ENTRIES {
        let oldest = stored.iter().min_by_key(|(_, s)| s.at);
        let Some(oldest) = oldest.map(|(key, _)| key.clone()) else {
            break;
        };
        stored.remove(&oldest);
    }
    if stored.is_empty() {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    write_private(path, &serde_json::to_vec(&stored)?)
}

/// Replace `path` whole with a file only this user can read.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let dir = path.parent().context("no folder to keep it in")?;
    let mut create = std::fs::DirBuilder::new();
    create.recursive(true);
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        create.mode(0o700);
        open.mode(0o600);
    }
    create.create(dir)?;
    let staged = path.with_extension(format!("json.{}.tmp", std::process::id()));
    // Left by a crash: `create_new` keeps the mode ours, so it goes first.
    let _ = std::fs::remove_file(&staged);
    let written = open
        .open(&staged)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&staged, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    Ok(written?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wks-drafts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        path(&dir.join("native-settings.json"), "hub")
    }

    fn drafts(entries: &[(&str, &str)]) -> Drafts {
        entries
            .iter()
            .map(|(id, text)| (draft_key(id), Kept::text(text)))
            .collect()
    }

    #[test]
    fn drafts_come_back_and_only_the_user_can_read_them() {
        let path = scratch("private");
        let mut now = drafts(&[("a", "half a thought")]);
        let answers = Kept {
            typed: vec![String::new(), "because".into()],
            picks: vec![vec![1], vec![]],
            ..Default::default()
        };
        now.insert(answers_key("a", "card"), answers);
        save(&path, &Drafts::new(), &now, 1).unwrap();
        assert_eq!(load(&path), now);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        // Nothing left to keep: no file either.
        save(&path, &now, &Drafts::new(), 2).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_save_leaves_what_another_window_wrote() {
        let path = scratch("merge");
        let mine = drafts(&[("a", "mine")]);
        save(&path, &Drafts::new(), &mine, 1).unwrap();
        save(&path, &Drafts::new(), &drafts(&[("b", "theirs")]), 2).unwrap();
        // This window sent its draft; it never knew of the other's.
        save(&path, &mine, &Drafts::new(), 3).unwrap();
        assert_eq!(load(&path), drafts(&[("b", "theirs")]));
    }

    #[test]
    fn the_file_is_bounded_and_a_broken_one_is_no_drafts() {
        let path = scratch("bounded");
        let ids: Vec<String> = (0..MAX_ENTRIES + 3).map(|ix| format!("s{ix}")).collect();
        let many: Vec<(&str, &str)> = ids.iter().map(|id| (id.as_str(), "x")).collect();
        save(&path, &Drafts::new(), &drafts(&[("old", "x")]), 1).unwrap();
        save(&path, &Drafts::new(), &drafts(&many), 2).unwrap();
        assert_eq!(load(&path).len(), MAX_ENTRIES);
        assert!(!load(&path).contains_key(&draft_key("old")), "oldest first");
        std::fs::write(&path, b"{broken").unwrap();
        assert!(load(&path).is_empty());
    }

    /// A file from before references were kept, and one a later build wrote.
    #[test]
    fn older_and_newer_files_still_give_their_drafts() {
        let path = scratch("versions");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for file in [
            r#"{"draft:a":{"at":1,"text":"mine"}}"#,
            r#"{"draft:a":{"at":1,"text":"mine","refs":[{"kind":"Novel"}],"more":1}}"#,
        ] {
            std::fs::write(&path, file).unwrap();
            assert_eq!(load(&path), drafts(&[("a", "mine")]));
        }
    }

    #[test]
    fn a_file_the_hub_no_longer_keeps_is_expired() {
        let day = 24 * 60 * 60 * 1000;
        let file = |path: &str| KeptFile {
            path: path.into(),
            ..Default::default()
        };
        let image = file(&format!("/up/m-{day}-0123abcd.png"));
        assert!(!image.expired(29 * day) && image.expired(31 * day));
        assert!(!file("/up/plan.pdf").expired(i64::MAX));
    }

    #[test]
    fn an_entry_knows_its_session() {
        let card = answers_key("a", "card");
        assert!(of_session(&card, "a") && of_session(&draft_key("a"), "a"));
        assert!(!of_session(&card, "card") && !of_session(&draft_key("ab"), "a"));
        assert!(!of_session(NEW_SESSION, "a"));
    }
}
