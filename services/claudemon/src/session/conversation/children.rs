//! Chats of subagents whose driver hears what they say (Copilot, OpenCode).
//!
//! Such a chat is saved like its session's own, under [`child_chat`], and read
//! with `GET /sessions/:id/subagents/:agent/conversation`. Nobody is told of
//! its items: it is read when it is looked at. Where a provider keeps a file
//! of its subagents (Claude, Codex) their chats are imported from it instead.

use super::beside::{is_streamed, last_said};
use super::{child_chat, ConversationStore};
use crate::store::chats::owner;

impl ConversationStore {
    /// The driver of `session_id` is to push what its subagent `agent_id`
    /// says: its chat goes on where it was. Returns the chat's key.
    pub async fn open_child(&self, session_id: &str, agent_id: &str, provider: &str) -> String {
        let key = child_chat(session_id, agent_id);
        let (conv, session) = (self.clone(), session_id.to_owned());
        let (child, provider) = (key.clone(), provider.to_owned());
        let opened = tokio::task::spawn_blocking(move || {
            let chat = conv.load_chat(&child);
            // A delete comes before this, and is seen, or takes the log.
            let _step = conv.all_imports.step();
            if conv.deleted.contains_key(&session) {
                return;
            }
            let cwd = conv.cwd_of(&session);
            conv.open_log(&child, &provider, cwd.as_deref(), chat, false);
            // What it said last may have been saved, and its end not heard.
            if let Some(mut log) = conv.logs.get_mut(&child) {
                let last = last_said(&log.items);
                log.beside.writing = last.is_some_and(is_streamed);
            }
        });
        if let Err(err) = opened.await {
            tracing::warn!(session = %session_id, ?err, "a subagent's chat was not opened");
        }
        key
    }

    /// The subagent is done for now: its log goes once it is saved. One that
    /// is not saved stays until its session's goes.
    pub fn close_child(&self, key: &str) {
        self.writing.remove(key);
        // What it said last is a whole message.
        self.end_message(key, true);
        self.end_saved(key);
    }

    /// The chats of `session_id`'s subagents end with its own.
    pub(super) fn forget_children(&self, session_id: &str) {
        self.writing
            .retain(|key, _| owner(key).0 != session_id || owner(key).1.is_empty());
        let children: Vec<String> = (self.logs.iter())
            .filter(|log| {
                let (of, agent) = owner(log.key());
                // An import lets go of its log itself.
                let importing = log.saved.as_ref().is_some_and(|saved| saved.importing);
                of == session_id && !agent.is_empty() && !importing
            })
            .map(|log| log.key().clone())
            .collect();
        for key in children {
            if !self.end_saved(&key) {
                self.logs.remove(&key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::session::conversation::saving::tests::{engine, file, open, says, tool, LONG};
    use crate::session::conversation::ConversationItem;

    /// The engine stops between what a subagent says and the next thing it does.
    #[tokio::test]
    async fn a_link_in_what_was_said_last_is_kept_over_a_restart_and_once() {
        let path = file();
        {
            let conv = engine(&path);
            open(&conv, "s");
            let child = conv.open_child("s", "a", "opencode").await;
            conv.push(&child, vec![says("See https://github.com/o/r/pull/12")]);
            assert!(conv.flush_chats(LONG));
        }
        let conv = engine(&path);
        open(&conv, "s");
        for call in ["c1", "c2"] {
            let child = conv.open_child("s", "a", "opencode").await;
            conv.push(&child, vec![tool(call)]);
            let (_, items) = conv.snapshot(&child).unwrap();
            conv.close_child(&child);
            assert!(conv.flush_chats(LONG));
            let is_link = |item: &&ConversationItem| item.linked().is_some();
            assert_eq!(items.iter().filter(is_link).count(), 1, "{items:?}");
        }
    }
}
