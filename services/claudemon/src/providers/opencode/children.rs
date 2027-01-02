//! What OpenCode's subagents say, into chats of their own.
//!
//! A subagent is a session of its own on the same server, and `/event` tells
//! of every session there (v1.19.6). What makes one a subagent is its
//! `parentID`: ours, or that of another subagent of ours. Any other session
//! (one begun in the attached terminal) is none of ours. Its messages keep
//! their ids like the parent's, so [`Taken`] tells what its chat lacks.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;

use super::{child_activity, get, take_in_missed, Taken};
use crate::daemon::api::valid_session_id;
use crate::providers::{apply_updates, AgentUpdate, UsageAcc};
use crate::session::state::SessionMode;
use crate::session::{ConversationStore, SessionStore};

pub(super) struct Children {
    session_id: String,
    /// The OpenCode sessions of the parent and of every subagent known.
    family: HashSet<String>,
    /// Those whose chat was added to by this driver.
    chats: HashMap<String, Child>,
    /// Set while it is found out what they said before this driver listened.
    earlier: Option<Earlier>,
    /// Has no row of theirs: what they say changes their chats alone.
    nobody: SessionStore,
}

/// What the server has of the subagents, asked for beside the driver, which
/// waits for none of it.
struct Earlier {
    found: mpsc::Receiver<Found>,
    /// Those that need not wait: all they said is known.
    known: HashSet<String>,
    /// What the others say meanwhile.
    waiting: Vec<(String, Value)>,
}

pub(super) struct Found {
    id: String,
    messages: Vec<Value>,
    busy: bool,
}

/// How long the server may take for one answer.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);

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
            earlier: None,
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
            if let Some(earlier) =
                (self.earlier.as_mut()).filter(|_| event["type"] == "session.created")
            {
                earlier.known.insert(theirs.to_owned());
            }
        }
        let mut rows = child_activity(event, theirs);
        let is_ours = self.family.contains(theirs);
        if !is_ours {
            rows.retain(|update| !matches!(update, AgentUpdate::Subagent(_)));
        }
        let earlier = self.earlier.as_mut();
        if let Some(earlier) = earlier.filter(|earlier| !earlier.known.contains(theirs)) {
            earlier.waiting.push((theirs.to_owned(), event.clone()));
            return rows;
        }
        if !is_ours {
            return rows;
        }
        rows.splice(0..0, self.hear(conv, event, theirs).await);
        rows
    }

    /// Put what a subagent says into its chat. Returns the rows of its own.
    async fn hear(
        &mut self,
        conv: &ConversationStore,
        event: &Value,
        theirs: &str,
    ) -> Vec<AgentUpdate> {
        let child = self.chat(conv, theirs).await;
        // A subagent of its own has a row beside its.
        let (started, said) = apart(child.taken.event(event));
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
        started
    }

    /// [`Self::hear`] what had to wait, when it was not known to be ours yet.
    async fn hear_held(
        &mut self,
        conv: &ConversationStore,
        event: &Value,
        theirs: &str,
    ) -> Vec<AgentUpdate> {
        let mut rows = child_activity(event, theirs);
        rows.retain(|update| matches!(update, AgentUpdate::Subagent(_)));
        rows.extend(self.hear(conv, event, theirs).await);
        rows
    }

    /// Find out what the subagents of the session said while nobody listened.
    /// Also of those whose chat is there: it may end in the middle.
    pub(super) fn catch_up(&mut self, client: &reqwest::Client, base: &str) {
        let (tell, found) = mpsc::channel(1);
        let parents = self.family.iter().cloned().collect();
        tokio::spawn(look_for(client.clone(), base.to_owned(), parents, tell));
        self.earlier = Some(Earlier {
            found,
            known: HashSet::new(),
            waiting: Vec::new(),
        });
    }

    /// The next subagent [`Self::catch_up`] found, `None` once after the last.
    pub(super) async fn found(&mut self) -> Option<Found> {
        match &mut self.earlier {
            Some(earlier) => earlier.found.recv().await,
            None => std::future::pending().await,
        }
    }

    /// Put into its chat what it lacks of `found`, and what was said since.
    /// Returns the rows of its own subagents.
    pub(super) async fn take_in(
        &mut self,
        conv: &ConversationStore,
        found: Option<Found>,
    ) -> Vec<AgentUpdate> {
        let mut rows = Vec::new();
        let Some(Found { id, messages, busy }) = found else {
            let waiting = self.earlier.take().map(|earlier| earlier.waiting);
            for (id, event) in waiting.unwrap_or_default() {
                if self.family.contains(&id) {
                    rows.extend(self.hear_held(conv, &event, &id).await);
                }
            }
            return rows;
        };
        self.family.insert(id.clone());
        let mut waiting = Vec::new();
        if let Some(earlier) = &mut self.earlier {
            if !earlier.known.insert(id.clone()) {
                return rows;
            }
            let all = std::mem::take(&mut earlier.waiting).into_iter();
            (waiting, earlier.waiting) = all.partition(|(whose, _)| *whose == id);
        }
        let missed = (self.chat(conv, &id).await).taken.missed(&messages, busy);
        let (started, said): (Vec<_>, Vec<_>) = (missed.into_iter())
            .partition(|(update, _)| matches!(update, AgentUpdate::Subagent(_)));
        rows.extend(started.into_iter().map(|(update, _)| update));
        if let Some(child) = self.chats.get_mut(&id) {
            let (key, mode, acc) = (&child.key, &mut child.mode, &mut child.acc);
            take_in_missed(&self.nobody, conv, key, said, mode, acc);
        }
        for (_, event) in waiting {
            rows.extend(self.hear_held(conv, &event, &id).await);
        }
        if !busy {
            self.close(conv, &id);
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

/// Tell every session that descends from `parents`. Best-effort, like
/// [`super::ServerNow`].
async fn look_for(
    client: reqwest::Client,
    base: String,
    mut parents: Vec<String>,
    tell: mpsc::Sender<Found>,
) {
    let ask = async |path: String| {
        let answer = get(&client, format!("{base}/session/{path}"));
        tokio::time::timeout(ANSWER_LIMIT, answer).await.ok()?
    };
    let mut seen: HashSet<String> = parents.iter().cloned().collect();
    while let Some(parent) = parents.pop() {
        let children = ask(format!("{parent}/children")).await;
        let children = children.as_ref().and_then(Value::as_array);
        for child in children.into_iter().flatten() {
            let id = child["id"].as_str().filter(|id| valid_session_id(id));
            let Some(id) = id.filter(|_| child["parentID"] == parent.as_str()) else {
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            parents.push(id.to_owned());
            // Before its messages: one that ends in between says so.
            let status = ask("status".to_owned()).await.unwrap_or_default();
            let busy = matches!(status[id]["type"].as_str(), Some("busy" | "retry"));
            let messages = match ask(format!("{id}/message")).await {
                Some(Value::Array(messages)) => messages,
                _ => Vec::new(),
            };
            let id = id.to_owned();
            // The driver is gone.
            if tell.send(Found { id, messages, busy }).await.is_err() {
                return;
            }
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
