//! What Copilot's subagents say, into chats of their own.
//!
//! Every frame of a subagent's is on the turn's stdout too, tagged with a
//! top-level `agentId` (v1.0.81 and v1.0.129): the task it was given as
//! `user.message`, then the same frames a session of its own would write. The
//! parent's chat leaves them out (see [`translate`]), this puts them in the
//! child's. A subagent lives in its turn's process, so it is a source of that
//! process's life, with a count of its own frames.

use std::collections::HashMap;

use serde_json::Value;

use super::{child_agent_id, message_id, time_of, translate, TextReconciler};
use crate::daemon::api::valid_session_id;
use crate::providers::{apply_updates, AgentUpdate, UsageAcc};
use crate::session::conversation::Step;
use crate::session::state::SessionMode;
use crate::session::{ConversationStore, SessionStore};

pub(super) struct Children {
    conv: ConversationStore,
    session_id: String,
    /// The turn's process.
    life: String,
    /// By `agentId`.
    heard: HashMap<String, Child>,
    /// Has no row of theirs: what they say changes their chats alone.
    nobody: SessionStore,
}

struct Child {
    conv: ConversationStore,
    key: String,
    text: TextReconciler,
    mode: SessionMode,
    acc: UsageAcc,
}

impl Children {
    pub(super) fn new(conv: &ConversationStore, session_id: &str, life: String) -> Self {
        Self {
            conv: conv.clone(),
            session_id: session_id.to_owned(),
            life,
            heard: HashMap::new(),
            nobody: SessionStore::new(),
        }
    }

    /// One frame of the turn's output, whoever's it is.
    pub(super) async fn hear(&mut self, event: &Value) {
        let ty = event["type"].as_str().unwrap_or_default();
        let Some(agent_id) = child_agent_id(event, ty).filter(|id| valid_session_id(id)) else {
            return;
        };
        if !self.heard.contains_key(agent_id) {
            let opened = self.conv.open_child(&self.session_id, agent_id, "copilot");
            let key = opened.await;
            let child = Child {
                conv: self.conv.from_source(&key, &self.life),
                key,
                text: TextReconciler::default(),
                mode: SessionMode::Responding,
                acc: UsageAcc::default(),
            };
            self.heard.insert(agent_id.to_owned(), child);
        }
        let Some(child) = self.heard.get_mut(agent_id) else {
            return;
        };
        child.conv.begin(Step::Said);
        child.conv.happened_at(time_of(event));
        let updates = child.updates(event);
        if !updates.is_empty() {
            let (mode, acc) = (&mut child.mode, &mut child.acc);
            apply_updates(&self.nobody, &child.conv, &child.key, updates, mode, acc);
        }
        child.conv.end();
    }

    /// What a turn said before this engine joined it was told again.
    pub(super) fn caught_up(&self) {
        for child in self.heard.values() {
            child.conv.caught_up();
        }
    }
}

/// The turn is over, and they with it.
impl Drop for Children {
    fn drop(&mut self) {
        // The next engine hears the rest.
        if crate::agent_shim::detaching() {
            return;
        }
        for child in self.heard.values() {
            self.conv.close_child(&child.key);
        }
    }
}

impl Child {
    /// `event` as it would be in a session of its own.
    fn updates(&mut self, event: &Value) -> Vec<AgentUpdate> {
        let data = &event["data"];
        if event["type"] == "user.message" {
            let text = data["content"].as_str().filter(|text| !text.is_empty());
            let text = text.map(|text| match data["messageId"].as_str() {
                Some(id) => AgentUpdate::UserMessage {
                    id: id.to_owned(),
                    text: text.to_owned(),
                },
                None => AgentUpdate::UserText(text.to_owned()),
            });
            return text.into_iter().collect();
        }
        let mut own = event.clone();
        if let Some(own) = own.as_object_mut() {
            own.remove("agentId");
        }
        let mut updates = translate(&own);
        if let Some(tail) = self.text.observe(&own) {
            updates.extend(message_id(data));
            updates.push(AgentUpdate::AssistantText(tail));
        }
        updates
    }
}

#[cfg(test)]
mod tests;
