//! Artifacts on disk, in `<data>/artifacts`:
//!
//! - `<id>/artifact.json`, `content.html` and its pictures;
//! - `.pictures/<session>/`: pictures a Session added and has not published;
//! - `server.json`: the port, kept so that addresses in old chats go on
//!   working, and the key of the owner's own pages.
//!
//! An id is random and long, and knowing it is what opens the page.
use super::picture::{self, Picture};
use crate::services::platform::{atomic_bytes, atomic_json};
use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

/// Bytes of an artifact's content, and of one picture.
pub(super) const CONTENT: usize = 2 * 1024 * 1024;
pub(super) const PICTURE: usize = 16 * 1024 * 1024;
/// Pictures a Session may have waiting to be published.
const WAITING: usize = 80;
/// How long they wait.
const KEPT: Duration = Duration::from_secs(7 * 24 * 3600);
/// Bytes of all artifacts together. They are never deleted to make room: they
/// are the user's, and the oldest may be the one they want.
const ALL: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Shot {
    pub name: String,
    pub caption: String,
    /// The heading it goes under where the hub lays pictures out itself.
    pub section: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Artifact {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub summary: String,
    /// The Session that published it last.
    pub session_id: String,
    /// Milliseconds since 1970.
    pub created_at: i64,
    pub updated_at: i64,
    /// How often it was published.
    pub revision: u32,
    pub pictures: Vec<Shot>,
}

/// What a Session publishes.
pub(super) struct New {
    pub id: Option<String>,
    pub title: String,
    pub kind: String,
    pub summary: String,
    pub session_id: String,
    pub content: String,
    pub pictures: Vec<Shot>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Server {
    pub port: u16,
    pub key: String,
}

pub(super) struct Store {
    root: PathBuf,
    writing: Mutex<()>,
}

pub(super) fn is_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn is_picture(name: &str) -> bool {
    name.starts_with("img-")
        && picture::mime(name).is_some()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
}
pub(super) fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}
fn size(folder: &Path) -> u64 {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| Some((entry.path(), entry.metadata().ok()?)))
        .map(|(path, meta)| {
            if meta.is_dir() {
                size(&path)
            } else {
                meta.len()
            }
        })
        .sum()
}
/// `text` on one line, at most `limit` characters of it.
pub(super) fn line(text: &str, limit: usize) -> String {
    let words: Vec<_> = text.split_whitespace().collect();
    words.join(" ").chars().take(limit).collect()
}

impl Store {
    pub(super) fn open(root: PathBuf) -> Result<Self> {
        let waiting = root.join(".pictures");
        std::fs::create_dir_all(&waiting)
            .with_context(|| format!("{} cannot be made", waiting.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        }
        let old = SystemTime::now() - KEPT;
        for entry in std::fs::read_dir(&waiting)?.flatten() {
            // A picture added changes its folder's time.
            if entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at < old)
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        Ok(Self {
            root,
            writing: Mutex::new(()),
        })
    }

    fn write(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn server(&self) -> Server {
        let mut server: Server = read(&self.root.join("server.json")).unwrap_or_default();
        if !is_id(&server.key) {
            server.key = new_id();
        }
        server
    }
    pub(super) fn keep_server(&self, server: &Server) -> Result<()> {
        let value = serde_json::to_value(server)?;
        atomic_json(&self.root.join("server.json"), &value, true)
    }

    /// Where a Session's pictures wait. Its id is no file name of ours.
    fn waiting_folder(&self, session: &str) -> PathBuf {
        let name = format!("{:x}", Sha256::digest(session.as_bytes()));
        self.root.join(".pictures").join(&name[..32])
    }

    /// The pictures `session` added and has not published, in order.
    pub(super) fn waiting(&self, session: &str) -> Vec<Shot> {
        read(&self.waiting_folder(session).join("pictures.json")).unwrap_or_default()
    }

    pub(super) fn add(
        &self,
        session: &str,
        bytes: &[u8],
        caption: &str,
        section: &str,
    ) -> Result<Shot> {
        if bytes.len() > PICTURE {
            bail!(
                "That picture is over {} MB; use a smaller one.",
                PICTURE >> 20
            );
        }
        let Picture {
            kind,
            width,
            height,
        } = picture::read(bytes).ok_or_else(|| {
            anyhow!("That is no picture an artifact can show: PNG, JPEG, WebP, GIF or SVG.")
        })?;
        let digest = format!("{:x}", Sha256::digest(bytes));
        let shot = Shot {
            name: format!("img-{}.{kind}", &digest[..10]),
            caption: line(caption, 300),
            section: line(section, 120),
            width,
            height,
        };
        let _writing = self.write();
        let folder = self.waiting_folder(session);
        let mut shots = self.waiting(session);
        // The same picture again takes its new caption, and its new place.
        shots.retain(|other| other.name != shot.name);
        if shots.len() >= WAITING {
            bail!("{WAITING} pictures are waiting already. Publish them first.");
        }
        shots.push(shot.clone());
        atomic_bytes(&folder.join(&shot.name), bytes, true)?;
        atomic_json(
            &folder.join("pictures.json"),
            &serde_json::to_value(&shots)?,
            true,
        )?;
        Ok(shot)
    }

    pub(super) fn get(&self, id: &str) -> Result<Artifact> {
        let unknown = || anyhow!("There is no artifact {id:?}; the user may have deleted it.");
        if !is_id(id) {
            return Err(unknown());
        }
        read(&self.root.join(id).join("artifact.json")).map_err(|_| unknown())
    }

    pub(super) fn content(&self, id: &str) -> Result<String> {
        self.get(id)?;
        Ok(std::fs::read_to_string(
            self.root.join(id).join("content.html"),
        )?)
    }

    /// A picture's bytes and type, when `id` has one of that name.
    pub(super) fn picture(&self, id: &str, name: &str) -> Option<(Vec<u8>, &'static str)> {
        if !is_id(id) || !is_picture(name) {
            return None;
        }
        let bytes = std::fs::read(self.root.join(id).join(name)).ok()?;
        Some((bytes, picture::mime(name)?))
    }

    /// Every artifact, the last published first.
    pub(super) fn list(&self) -> Vec<Artifact> {
        let entries = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten();
        let mut all: Vec<Artifact> = entries
            .filter_map(|entry| self.get(entry.file_name().to_str()?).ok())
            .collect();
        all.sort_by(|a, b| (b.updated_at, &b.id).cmp(&(a.updated_at, &a.id)));
        all
    }

    pub(super) fn bytes(&self) -> u64 {
        size(&self.root)
    }

    /// Publish a new artifact, or a new version of one. What the page needs is
    /// written before the page that needs it.
    pub(super) fn publish(&self, new: New) -> Result<Artifact> {
        let _writing = self.write();
        let before = new.id.as_deref().map(|id| self.get(id)).transpose()?;
        if self.bytes() > ALL {
            bail!(
                "Artifacts take up {} GB, which is the most they may. Ask the user to delete some: Settings, Artifacts, All artifacts.",
                ALL >> 30
            );
        }
        let id = before.as_ref().map_or_else(new_id, |a| a.id.clone());
        let folder = self.root.join(&id);
        std::fs::create_dir_all(&folder)?;
        let waiting = self.waiting_folder(&new.session_id);
        for shot in &new.pictures {
            let to = folder.join(&shot.name);
            if !to.exists() {
                let bytes = std::fs::read(waiting.join(&shot.name))
                    .with_context(|| format!("the picture {} is gone; add it again", shot.name))?;
                atomic_bytes(&to, &bytes, true)?;
            }
        }
        let now = chrono::Utc::now().timestamp_millis();
        let artifact = Artifact {
            id,
            title: new.title,
            kind: new.kind,
            summary: new.summary,
            session_id: new.session_id.clone(),
            created_at: before.as_ref().map_or(now, |a| a.created_at),
            updated_at: now,
            revision: before.as_ref().map_or(0, |a| a.revision) + 1,
            pictures: new.pictures,
        };
        atomic_bytes(&folder.join("content.html"), new.content.as_bytes(), true)?;
        atomic_json(
            &folder.join("artifact.json"),
            &serde_json::to_value(&artifact)?,
            true,
        )?;

        let used: BTreeSet<_> = artifact.pictures.iter().map(|s| s.name.as_str()).collect();
        for old in before.iter().flat_map(|a| &a.pictures) {
            if !used.contains(old.name.as_str()) {
                let _ = std::fs::remove_file(folder.join(&old.name));
            }
        }
        let mut left = self.waiting(&new.session_id);
        left.retain(|shot| {
            let keep = !used.contains(shot.name.as_str());
            if !keep {
                let _ = std::fs::remove_file(waiting.join(&shot.name));
            }
            keep
        });
        if waiting.exists() {
            atomic_json(
                &waiting.join("pictures.json"),
                &serde_json::to_value(&left)?,
                true,
            )?;
        }
        Ok(artifact)
    }

    pub(super) fn delete(&self, id: &str) -> Result<()> {
        let _writing = self.write();
        self.get(id)?;
        std::fs::remove_dir_all(self.root.join(id))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg(n: u32) -> Vec<u8> {
        format!("<svg id='{n}'/>").into_bytes()
    }
    fn new(id: Option<&str>, pictures: Vec<Shot>) -> New {
        New {
            id: id.map(str::to_owned),
            title: "T".into(),
            kind: "report".into(),
            summary: String::new(),
            session_id: "../one".into(),
            content: "<p>x".into(),
            pictures,
        }
    }

    #[test]
    fn a_picture_waits_for_its_page_and_leaves_with_it() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("artifacts")).unwrap();
        let one = store.add("../one", &svg(1), " First\nshot ", "").unwrap();
        let two = store.add("../one", &svg(2), "Second", "").unwrap();
        assert_eq!(one.caption, "First shot");
        assert_eq!(store.waiting("two"), vec![]);
        // Added again: a new caption, and last.
        store.add("../one", &svg(1), "Again", "").unwrap();
        let waiting = store.waiting("../one");
        assert_eq!(waiting.len(), 2);
        assert_eq!(waiting[1].caption, "Again");

        let made = store.publish(new(None, vec![waiting[1].clone()])).unwrap();
        assert_eq!(store.waiting("../one"), vec![two.clone()]);
        assert_eq!(store.picture(&made.id, &one.name).unwrap().0, svg(1));

        // The next version drops the first picture and takes the second.
        let again = store
            .publish(new(Some(&made.id), vec![two.clone()]))
            .unwrap();
        assert_eq!((again.revision, again.created_at), (2, made.created_at));
        assert!(store.picture(&made.id, &one.name).is_none());
        assert!(store.picture(&made.id, &two.name).is_some());
        assert_eq!(store.list(), vec![again]);

        store.delete(&made.id).unwrap();
        assert!(store.list().is_empty());
        assert!(store.publish(new(Some(&made.id), vec![])).is_err());
    }

    #[test]
    fn only_an_artifacts_own_pictures_can_be_read() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("artifacts")).unwrap();
        let made = store.publish(new(None, vec![])).unwrap();
        for name in [
            "artifact.json",
            "../server.json",
            "content.html",
            "img-/../a.png",
        ] {
            assert!(store.picture(&made.id, name).is_none(), "{name}");
        }
        for id in ["..", ".pictures", "", "../artifacts"] {
            assert!(store.get(id).is_err() && store.delete(id).is_err(), "{id}");
        }
        assert!(store.add("one", b"#!/bin/sh", "", "").is_err());
    }
}
