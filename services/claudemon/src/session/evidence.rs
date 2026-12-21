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
//! exists), and a file merely not found where nobody knows it should be is
//! not proof of disuse. When unsure, the session is kept.
//!
//! The look is taken once, when a session stops or is restored at boot, and
//! remembered on the row ([`SessionState::never_written`]), so listing
//! sessions never touches the disk.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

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

/// Project folders read per root before the look gives up as unsure.
const MAX_PROJECT_FOLDERS: usize = 20_000;

/// Look for the transcripts of `states`, in one pass over the transcript
/// roots however many there are. Blocking.
pub fn look(states: &[SessionState]) -> Vec<Trace> {
    let mut wanted: HashMap<String, Option<PathBuf>> = HashMap::new();
    let mut roots = transcript::allowed_roots();
    for state in states {
        for name in file_names(state) {
            wanted.insert(name, None);
        }
        let root = state.config_root.as_deref().map(str::trim).unwrap_or("");
        if !root.is_empty() {
            let root = PathBuf::from(root).join("projects");
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    let mut complete = true;
    for root in &roots {
        complete &= scan(root, &mut wanted);
    }
    states
        .iter()
        .map(|state| {
            let recorded = state.transcript_path.as_deref().map(Path::new);
            let mut sure = complete && (state.config_root.is_some() || recorded.is_some());
            if let Some(path) = recorded {
                match std::fs::metadata(path) {
                    Ok(_) => return Trace::Found(path.to_path_buf()),
                    Err(err) => sure &= gone(&err),
                }
            }
            if let Some(path) =
                file_names(state).find_map(|name| wanted.get(&name).cloned().flatten())
            {
                return Trace::Found(path);
            }
            if sure {
                Trace::Absent
            } else {
                Trace::Unsure
            }
        })
        .collect()
}

/// The same question of a session that is no longer in memory, asked of its
/// history row. Blocking.
pub fn row_unused(row: &HistoryRow) -> bool {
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
    state.never_written = look(std::slice::from_ref(&state)) == [Trace::Absent];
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

/// Fill in the `wanted` files found in `root`'s project folders. `false`
/// when some of it could not be read.
fn scan(root: &Path, wanted: &mut HashMap<String, Option<PathBuf>>) -> bool {
    let folders = match std::fs::read_dir(root) {
        Ok(folders) => folders,
        Err(err) => return gone(&err),
    };
    let mut complete = true;
    for (seen, folder) in folders.enumerate() {
        let Ok(folder) = folder else {
            complete = false;
            continue;
        };
        if seen >= MAX_PROJECT_FOLDERS {
            return false;
        }
        let files = match std::fs::read_dir(folder.path()) {
            Ok(files) => files,
            Err(err) => {
                complete &= gone(&err);
                continue;
            }
        };
        for file in files {
            let Ok(file) = file else {
                complete = false;
                continue;
            };
            let name = file.file_name();
            if let Some(found) = name.to_str().and_then(|name| wanted.get_mut(name)) {
                found.get_or_insert_with(|| file.path());
            }
        }
    }
    complete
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
        let project = root.join("projects/-somewhere-else");
        std::fs::create_dir_all(&project).unwrap();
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
