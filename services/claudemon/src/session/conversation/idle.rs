//! The files saved chats were read from, by session. What a read with no live
//! log serves is named by the chat's revision, and a bus `ready` may give that
//! name only while the file has nothing beyond the chat. A session whose file
//! is not remembered gets no name in its `ready`, and its reader reads again.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Sessions whose file is remembered for their `ready`.
pub(super) const IDLE_MEMO_CAP: usize = 1024;

/// The files each session's chat was last read from, least recently noted
/// first, at most [`IDLE_MEMO_CAP`] sessions.
#[derive(Clone, Default)]
pub(super) struct IdleMemo(Arc<Mutex<IdleMemoInner>>);

#[derive(Default)]
struct IdleMemoInner {
    paths: HashMap<String, Vec<PathBuf>>,
    order: VecDeque<String>,
}

impl IdleMemo {
    pub(super) fn note(&self, session_id: &str, paths: &[PathBuf]) {
        let mut memo = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if memo
            .paths
            .insert(session_id.to_string(), paths.to_vec())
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

    pub(super) fn paths(&self, session_id: &str) -> Option<Vec<PathBuf>> {
        let memo = self.0.lock().unwrap_or_else(|p| p.into_inner());
        memo.paths.get(session_id).cloned()
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.0.lock().unwrap().paths.len()
    }
}
