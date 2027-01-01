//! What OpenCode's subagents say, into chats of their own.
//!
//! A subagent is a session of its own on the same server, and `/event` tells
//! of every session there (v1.19.6). What makes one a subagent is its
//! `parentID`: ours, or that of another subagent of ours. Any other session
//! (one begun in the attached terminal) is none of ours. Its messages keep
//! their ids like the parent's, so [`Taken`] tells what its chat lacks.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{child_activity, get, take_in_missed, Taken};
use crate::daemon::api::valid_session_id;
use crate::providers::{apply_updates, AgentUpdate, UsageAcc};
use crate::session::conversation::child_chat;
use crate::session::state::SessionMode;
use crate::session::{ConversationStore, SessionStore};

pub(super) struct Children {
    session_id: String,
    /// The OpenCode sessions of the parent and of every subagent known.
    family: HashSet<String>,
    /// Those whose chat was added to by this driver.
    chats: HashMap<String, Child>,
    /// Has no row of theirs: what they say changes their chats alone.
    nobody: SessionStore,
}

struct Child {
    key: String,
    taken: Taken,
    /// Its log is held: it is at work.
    open: bool,
    mode: SessionMode,
    acc: UsageAcc,
}

impl Children {
    pub(super) fn new(session_id: &str, oc_id: &str) -> Self {
        Self {
            session_id: session_id.to_owned(),
            family: HashSet::from([oc_id.to_owned()]),
            chats: HashMap::new(),
            nobody: SessionStore::new(),
        }
    }

    /// An event of the session `theirs`, which is not the parent's. Returns
    /// what it means for the parent: its subagents' rows, and a permission to
    /// ask for.
    pub(super) async fn event(
        &mut self,
        conv: &ConversationStore,
        event: &Value,
        theirs: &str,
    ) -> Vec<AgentUpdate> {
        let parent = event.pointer("/properties/info/parentID");
        let parent = parent.and_then(Value::as_str);
        if parent.is_some_and(|parent| self.family.contains(parent)) && valid_session_id(theirs) {
            self.family.insert(theirs.to_owned());
        }
        let mut rows = child_activity(event, theirs);
        if !self.family.contains(theirs) {
            rows.retain(|update| !matches!(update, AgentUpdate::Subagent(_)));
            return rows;
        }
        let child = self.chat(conv, theirs).await;
        // A subagent of its own has a row beside its.
        let (started, said) = apart(child.taken.event(event));
        rows.splice(0..0, started);
        if !said.is_empty() {
            self.open(conv, theirs).await;
            self.say(conv, theirs, said);
        }
        if matches!(
            event["type"].as_str(),
            Some("session.idle" | "session.error")
        ) {
            self.close(conv, theirs);
        }
        rows
    }

    /// Put into their chats what the subagents of the session said while
    /// nobody listened. `away`: this server ran meanwhile. Otherwise those
    /// whose chat is there are left as they are. Best-effort, like
    /// [`super::ServerNow`]. Returns the rows of their own subagents.
    pub(super) async fn catch_up(
        &mut self,
        conv: &ConversationStore,
        (client, base): (&reqwest::Client, &str),
        away: bool,
    ) -> Vec<AgentUpdate> {
        let status = get(client, format!("{base}/session/status")).await;
        let status = status.unwrap_or_default();
        let mut rows = Vec::new();
        let mut parents: Vec<String> = self.family.iter().cloned().collect();
        while let Some(parent) = parents.pop() {
            let children = get(client, format!("{base}/session/{parent}/children")).await;
            let children = children.as_ref().and_then(Value::as_array);
            for child in children.into_iter().flatten() {
                let Some(id) = child["id"].as_str().filter(|id| valid_session_id(id)) else {
                    continue;
                };
                if child["parentID"] != parent.as_str() {
                    continue;
                }
                let new = self.family.insert(id.to_owned());
                if new {
                    parents.push(id.to_owned());
                }
                let kind = status[id]["type"].as_str();
                let busy = matches!(kind, Some("busy" | "retry"));
                let whole = !away && !busy && conv.has_saved(&child_chat(&self.session_id, id));
                if !new || whole {
                    continue;
                }
                let messages = get(client, format!("{base}/session/{id}/message")).await;
                let Some(Value::Array(messages)) = messages else {
                    continue;
                };
                let missed = (self.chat(conv, id).await).taken.missed(&messages, busy);
                let (started, said): (Vec<_>, Vec<_>) = (missed.into_iter())
                    .partition(|(update, _)| matches!(update, AgentUpdate::Subagent(_)));
                rows.extend(started.into_iter().map(|(update, _)| update));
                if let Some(child) = self.chats.get_mut(id) {
                    let (key, mode, acc) = (&child.key, &mut child.mode, &mut child.acc);
                    take_in_missed(&self.nobody, conv, key, said, mode, acc);
                }
                if !busy {
                    self.close(conv, id);
                }
            }
        }
        rows
    }

    /// The chat of the subagent `id`, open from its first use on.
    async fn chat(&mut self, conv: &ConversationStore, id: &str) -> &mut Child {
        if !self.chats.contains_key(id) {
            let key = conv.open_child(&self.session_id, id, "opencode").await;
            let held = conv.snapshot(&key).unwrap_or_default().1;
            let child = Child {
                key,
                taken: Taken::in_chat(&held),
                open: true,
                mode: SessionMode::Responding,
                acc: UsageAcc::default(),
            };
            self.chats.insert(id.to_owned(), child);
        }
        self.chats.get_mut(id).expect("it was just put there")
    }

    /// It goes on after it was done: its parent gave it more to do.
    async fn open(&mut self, conv: &ConversationStore, id: &str) {
        if let Some(child) = self.chats.get_mut(id).filter(|child| !child.open) {
            conv.open_child(&self.session_id, id, "opencode").await;
            child.open = true;
        }
    }

    fn close(&mut self, conv: &ConversationStore, id: &str) {
        if let Some(child) = self.chats.get_mut(id) {
            child.open = false;
            conv.close_child(&child.key);
        }
    }

    fn say(&mut self, conv: &ConversationStore, id: &str, said: Vec<AgentUpdate>) {
        if let Some(child) = self.chats.get_mut(id) {
            let (mode, acc) = (&mut child.mode, &mut child.acc);
            apply_updates(&self.nobody, conv, &child.key, said, mode, acc);
        }
    }
}

/// The rows among `updates`, and what goes into the chat.
fn apart(updates: Vec<AgentUpdate>) -> (Vec<AgentUpdate>, Vec<AgentUpdate>) {
    let (rows, mut said): (Vec<_>, Vec<_>) =
        (updates.into_iter()).partition(|update| matches!(update, AgentUpdate::Subagent(_)));
    said.retain(|update| {
        !matches!(
            update,
            AgentUpdate::Busy
                | AgentUpdate::Idle
                | AgentUpdate::Interrupted
                | AgentUpdate::Usage { .. }
                | AgentUpdate::PermissionPending { .. }
        )
    });
    (rows, said)
}

#[cfg(test)]
mod tests;
