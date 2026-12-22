//! Whether a Claude session was ever used: the one rule behind the default
//! session list, the end of a terminal agent and `never_written`.
//!
//! Counts alone cannot answer it. A session driven over stream-json fires no
//! hooks, so for a long time nothing counted its prompts, and every such row
//! already on disk says 0/0 whatever was said in it. So a session is called
//! unused only when nothing on record says otherwise
//! ([`SessionState::conversation_recorded`]) AND no transcript exists where
//! its CLI would have written one. The CLI writes that file with the first
//! message, so a session without one has nothing to `--resume`. A recorded
//! path is not proof of use (a `SessionStart` hook names the file before it
//! exists), and a file merely not found where nobody knows it should be, or
//! under a config root that is not there right now, is not proof of disuse.
//! When unsure, the session is kept.
//!
//! The look is taken when a session stops or is restored at boot, and now and
//! then after that ([`LOOK_AGAIN`]), and remembered on the row
//! ([`SessionState::never_written`]), so listing sessions never touches the
//! disk.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;

use super::account_usage::root_projects_dir;
use super::state::{SessionMode, SessionState};
use super::transcript;
use crate::store::history::HistoryRow;

/// What a session was used for, as its driver counts it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionUse {
    pub prompts: u64,
    pub tool_calls: u64,
    pub first_prompt: Option<String>,
}

/// What a look for a session's transcript found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trace {
    Found(PathBuf),
    /// Nothing where its CLI writes: never written.
    Absent,
    /// Not found, but nothing says where it would have been, or a folder
    /// could not be read. Proves nothing.
    Unsure,
}

/// How long an answer that found no transcript stands before the recorder's
/// sweep looks again (a profile's folder may have come back).
pub const LOOK_AGAIN: Duration = Duration::from_secs(60 * 60);
/// Transcripts read per root before the look gives up as unsure.
const MAX_FILES: usize = 1_000_000;
/// How old a listing of the transcript folders may be for a session that is
/// no longer in memory: it stopped days ago, and a client that lists a whole
/// sidebar asks about many at once.
const LISTING_KEPT: Duration = Duration::from_secs(60);

/// Every transcript under one root, by file name, as last read.
struct Listing {
    read_at: Instant,
    files: HashMap<String, PathBuf>,
    /// Whether all of it could be read.
    complete: bool,
}

/// Look for the transcripts of `states`, in one pass over the transcript
/// roots however many there are. Blocking.
pub fn look(states: &[SessionState]) -> Vec<Trace> {
    let mut listed = HashMap::new();
    look_in(states, &mut listed, Duration::MAX)
}

/// [`look`], reading again only roots whose listing is older than `kept`.
fn look_in(
    states: &[SessionState],
    listed: &mut HashMap<PathBuf, Listing>,
    kept: Duration,
) -> Vec<Trace> {
    let mut roots = Vec::new();
    // By where it really is: profiles commonly link one `projects` folder.
    let mut add = |root: PathBuf| {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        if !roots.contains(&root) {
            roots.push(root);
        }
    };
    for root in transcript::allowed_roots() {
        add(root);
    }
    for state in states {
        if let Some(root) = state.config_root.as_deref() {
            add(root_projects_dir(root.trim()));
        }
    }
    for root in &roots {
        if listed.get(root).is_none_or(|l| l.read_at.elapsed() >= kept) {
            listed.insert(root.clone(), list(root));
        }
    }
    let complete = roots.iter().all(|root| listed[root].complete);
    states
        .iter()
        .map(|state| {
            let recorded = state.transcript_path.as_deref().map(Path::new);
            let mut sure = complete && (state.config_root.is_some() || recorded.is_some());
            if let Some(root) = state.config_root.as_deref() {
                sure &= root_projects_dir(root.trim())
                    .parent()
                    .is_some_and(Path::is_dir);
            }
            if let Some(path) = recorded {
                match std::fs::metadata(path) {
                    Ok(_) => return Trace::Found(path.to_path_buf()),
                    Err(err) => {
                        // `<root>/projects/<folder>/<id>.jsonl`
                        let root = path.ancestors().nth(3).or_else(|| path.parent());
                        sure &= gone(&err) && root.is_some_and(Path::is_dir);
                    }
                }
            }
            let found = file_names(state)
                .find_map(|name| roots.iter().find_map(|root| listed[root].files.get(&name)));
            match found {
                Some(path) => Trace::Found(path.clone()),
                None if sure => Trace::Absent,
                None => Trace::Unsure,
            }
        })
        .collect()
}

/// The same question of a session that is no longer in memory, asked of its
/// history row. Blocking. Concurrent callers share one read of the folders.
pub fn row_unused(row: &HistoryRow) -> bool {
    static LISTED: Lazy<Mutex<HashMap<PathBuf, Listing>>> = Lazy::new(Default::default);

    let mut state = SessionState::new(row.id.clone(), Some(row.cwd.clone()));
    state.provider = row.provider().into();
    state.mode = SessionMode::Stopped;
    state.config_root = row.config_root.clone();
    state.transcript_path = row.transcript_path.clone();
    state.user_prompts = row.user_prompts;
    state.tool_calls = row.tool_calls;
    state.first_prompt = row.first_prompt.clone();
    state.conversation_on_record = row.copy.is_some();
    if !state.provider.is_claude() || state.conversation_recorded() {
        return false;
    }
    let mut listed = LISTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let trace = look_in(std::slice::from_ref(&state), &mut listed, LISTING_KEPT);
    state.never_written = trace == [Trace::Absent];
    state.is_empty_stopped()
}

/// The transcript's file name under our id, and under the CLI's own when a
/// hook named it (an agent whose id was not pinned at launch).
fn file_names(state: &SessionState) -> impl Iterator<Item = String> + '_ {
    let recorded = state
        .transcript_path
        .as_deref()
        .and_then(|path| Path::new(path).file_name()?.to_str().map(str::to_owned));
    std::iter::once(format!("{}.jsonl", state.session_id)).chain(recorded)
}

fn gone(err: &std::io::Error) -> bool {
    matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// A link that leads nowhere right now does not prove its folder is empty.
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink())
}

/// List the transcripts in `root`'s project folders.
fn list(root: &Path) -> Listing {
    let mut listing = Listing {
        read_at: Instant::now(),
        files: HashMap::new(),
        complete: true,
    };
    let folders = match std::fs::read_dir(root) {
        Ok(folders) => folders,
        Err(err) => {
            listing.complete = gone(&err) && !is_link(root);
            return listing;
        }
    };
    for folder in folders {
        let Ok(folder) = folder else {
            listing.complete = false;
            continue;
        };
        let files = match std::fs::read_dir(folder.path()) {
            Ok(files) => files,
            Err(err) => {
                listing.complete &= gone(&err) && !is_link(&folder.path());
                continue;
            }
        };
        for file in files {
            let Ok(file) = file else {
                listing.complete = false;
                continue;
            };
            if listing.files.len() >= MAX_FILES {
                listing.complete = false;
                return listing;
            }
            if let Some(name) = file.file_name().to_str().filter(|n| n.ends_with(".jsonl")) {
                listing
                    .files
                    .entry(name.to_owned())
                    .or_insert_with(|| file.path());
            }
        }
    }
    listing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(id: &str, root: Option<&Path>, path: Option<&Path>) -> SessionState {
        let mut state = SessionState::new(id.into(), Some("/work/evidence".into()));
        state.config_root = root.map(|r| r.to_string_lossy().into_owned());
        state.transcript_path = path.map(|p| p.to_string_lossy().into_owned());
        state
    }

    #[test]
    fn only_a_missing_file_where_the_cli_writes_proves_disuse() {
        let root = crate::testtmp::dir().join(format!("evidence-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("projects/-somewhere-else")).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let project = root.join("projects/-somewhere-else");
        let id = |name: &str| format!("ev-{}-{name}", std::process::id());
        std::fs::write(project.join(format!("{}.jsonl", id("used"))), "{}\n").unwrap();
        std::fs::write(project.join(format!("{}.jsonl", id("theirs"))), "{}\n").unwrap();
        let missing = project.join(format!("{}.jsonl", id("named")));
        let moved = root.join(format!("{}.jsonl", id("theirs")));
        let traces = look(&[
            state(&id("used"), Some(&root), None),
            // The path a SessionStart hook recorded, the file never written.
            state(&id("named"), Some(&root), Some(&missing)),
            state(&id("unused"), Some(&root), None),
            // Nobody knows where this one would have written.
            state(&id("unknown"), None, None),
            // Under the CLI's own id, in another folder than recorded.
            state(&id("ours"), Some(&root), Some(&moved)),
        ]);
        assert_eq!(
            traces[0],
            Trace::Found(project.join(format!("{}.jsonl", id("used"))))
        );
        assert_eq!(traces[1], Trace::Absent);
        assert_eq!(traces[2], Trace::Absent);
        assert_eq!(traces[3], Trace::Unsure);
        assert_eq!(
            traces[4],
            Trace::Found(project.join(format!("{}.jsonl", id("theirs"))))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A profile whose folder is not there (an unmounted disk, a rename) may
    /// have written anything; so may one whose `projects` link is broken. A
    /// folder that is there and has no `projects` has written nothing.
    #[test]
    fn a_missing_root_proves_nothing() {
        let root = crate::testtmp::dir().join(format!("evidence-gone-{}", uuid::Uuid::new_v4()));
        let named = root.join("projects/-work/ev-gone.jsonl");
        let states = [
            state("ev-gone", Some(&root), None),
            state("ev-gone", None, Some(&named)),
        ];
        assert_eq!(look(&states), [Trace::Unsure, Trace::Unsure]);
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(look(&states), [Trace::Absent, Trace::Absent]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("away"), root.join("projects")).unwrap();
            assert_eq!(look(&states[..1]), [Trace::Unsure]);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// Asked about a sidebar's worth of sessions, the folders are read once.
    #[test]
    fn a_kept_listing_answers_without_reading_again() {
        let root = crate::testtmp::dir().join(format!("evidence-kept-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("projects/-work")).unwrap();
        let asked = [state("ev-kept", Some(&root), None)];
        let mut listed = HashMap::new();
        assert_eq!(look_in(&asked, &mut listed, LISTING_KEPT), [Trace::Absent]);
        let file = root.join("projects/-work/ev-kept.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        assert_eq!(look_in(&asked, &mut listed, LISTING_KEPT), [Trace::Absent]);
        let again = look_in(&asked, &mut listed, Duration::ZERO);
        assert!(matches!(&again[..], [Trace::Found(_)]), "{again:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A folder that cannot be read may hold the transcript.
    #[test]
    fn an_unreadable_root_proves_nothing() {
        let root = crate::testtmp::dir().join(format!("evidence-bad-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("projects")).unwrap();
        // A symlink loop fails to open whoever asks, root included.
        #[cfg(unix)]
        {
            let folder = root.join("projects/loop");
            std::os::unix::fs::symlink(&folder, &folder).unwrap();
            assert_eq!(look(&[state("ev-x", Some(&root), None)]), [Trace::Unsure]);
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
