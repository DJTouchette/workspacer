//! The name a conversation read with no live log gives what it served, and
//! the name a bus `ready` gives what such a read would serve at its barrier.
//!
//! A read with no live log serves a replay of a file: a provider transcript,
//! a Codex rollout, a history copy. What it returns is fixed by which file
//! was chosen and what that file held, and the choice is fixed by the
//! session's row (whether it is resident and stopped, its spawn generation,
//! its recorded transcript, provider and transport). The name is derived from
//! exactly those: the row's facts as they stood before the read chose its
//! file, and the file's (path, length, mtime) taken before it was read. Two
//! equal names therefore mean the same row facts and the same file contents,
//! so the same reply; anything that could change the reply changes the name.
//!
//! A read that replayed nothing has no name: the reader cannot be told that
//! a file which did not exist still does not, and reads again.
//!
//! Nothing is stored per session but the path of the file the last such read
//! replayed, in a bounded memo, so the `ready` can name the same file without
//! choosing it again. A session the memo has no path for gets no name in its
//! `ready`, and its reader reads again.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use super::replay::ReplayKey;
use crate::session::{SessionMode, SessionStore};

/// Sessions whose replayed file is remembered for their `ready`.
pub(super) const IDLE_MEMO_CAP: usize = 1024;

/// What a session's row says about which file a read with no live log would
/// replay. Taken before the read chooses its file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowFacts {
    /// Resident, and if so whether stopped: the choice of file differs.
    class: u8,
    /// Bumped by every spawn and resume of the id.
    generation: u64,
    transcript_path: Option<String>,
    provider: String,
    transport: String,
}

impl RowFacts {
    pub fn of(store: &SessionStore, session_id: &str) -> Self {
        let row = store.get(session_id);
        Self {
            class: match &row {
                None => 0,
                Some(row) if row.mode == SessionMode::Stopped => 1,
                Some(_) => 2,
            },
            generation: store.spawn_generation(session_id),
            transcript_path: row.as_ref().and_then(|r| r.transcript_path.clone()),
            provider: row
                .as_ref()
                .map(|r| r.provider.as_str().to_string())
                .unwrap_or_default(),
            transport: row
                .as_ref()
                .map(|r| r.transport.as_str().to_string())
                .unwrap_or_default(),
        }
    }
}

/// The (path, length, mtime) of `path` now: taken before a replay reads it,
/// so a file that grows during the read is named as it was (and differs from
/// what a later look sees), never as newer than what was served.
pub fn stamp(path: &std::path::Path) -> Option<ReplayKey> {
    let meta = std::fs::metadata(path).ok()?;
    Some((
        path.to_string_lossy().into_owned(),
        meta.len(),
        meta.modified().ok()?,
    ))
}

/// The name of a reply served from `source` with the row as `facts`. Kept to
/// 53 bits, so a JavaScript reader compares it exactly.
pub fn idle_name(session_id: &str, facts: &RowFacts, source: &ReplayKey) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "conversation idle name v1".hash(&mut hasher);
    session_id.hash(&mut hasher);
    facts.hash(&mut hasher);
    source.hash(&mut hasher);
    hasher.finish() & ((1u64 << 53) - 1)
}

/// The path each session's last no-live-log read replayed, least recently
/// noted first, at most [`IDLE_MEMO_CAP`] sessions.
#[derive(Clone, Default)]
pub(super) struct IdleMemo(Arc<Mutex<IdleMemoInner>>);

#[derive(Default)]
struct IdleMemoInner {
    paths: HashMap<String, String>,
    order: VecDeque<String>,
}

impl IdleMemo {
    pub(super) fn note(&self, session_id: &str, path: &str) {
        let mut memo = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if memo
            .paths
            .insert(session_id.to_string(), path.to_string())
            .is_some()
        {
            memo.order.retain(|id| id != session_id);
        }
        memo.order.push_back(session_id.to_string());
        while memo.order.len() > IDLE_MEMO_CAP {
            if let Some(oldest) = memo.order.pop_front() {
                memo.paths.remove(&oldest);
            }
        }
    }

    pub(super) fn path(&self, session_id: &str) -> Option<String> {
        let memo = self.0.lock().unwrap_or_else(|p| p.into_inner());
        memo.paths.get(session_id).cloned()
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.0.lock().unwrap().paths.len()
    }
}
