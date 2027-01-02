//! How much a session was used: its prompts, its tool calls and its first
//! prompt, counted as they enter its chat.
//!
//! That is the one place all drivers pass, and a replay does not
//! ([`super::source`]), so each counts once however often an agent is resumed
//! or heard again. The totals are saved with the chat, in the same
//! transaction, and are never less than what it holds: one that was cut (a
//! Codex revert) goes on from its total.
//!
//! Claude's driver counts for itself (`UseTally`), and its chats are left out.

use super::{ConversationItem, ConversationStore, SessionUse, TailLog};
use crate::store::chats::{owner, About};
use crate::store::history::clip_prompt;

/// Takes a session's totals; `false` when the engine has no row of it.
pub(super) type KeepUse = Box<dyn Fn(&str, &SessionUse) -> bool + Send + Sync>;

pub(super) fn numbers(used: &SessionUse) -> (u64, u64) {
    (used.prompts, used.tool_calls)
}

/// `used` is at least `other`.
pub(super) fn raise(used: &mut SessionUse, other: SessionUse) {
    used.prompts = used.prompts.max(other.prompts);
    used.tool_calls = used.tool_calls.max(other.tool_calls);
    if other.first_prompt.is_some() {
        // That of the saved chat is the earlier one.
        used.first_prompt = other.first_prompt;
    }
}

/// What a saved chat says of it.
pub(super) fn of_chat(about: &About) -> SessionUse {
    let first = about.first_prompt.as_deref();
    let first = first.and_then(|body| super::stored::decode("user_message", body).ok());
    SessionUse {
        prompts: about.prompts,
        tool_calls: about.tool_calls,
        first_prompt: first.and_then(|item| match item {
            ConversationItem::UserMessage { text, .. } => clip_prompt(&text),
            _ => None,
        }),
    }
}

impl SessionUse {
    /// What was taken back was used all the same.
    pub(super) fn at_least(&mut self, before: SessionUse) {
        self.prompts = self.prompts.max(before.prompts);
        self.tool_calls = self.tool_calls.max(before.tool_calls);
        self.first_prompt = self.first_prompt.take().or(before.first_prompt);
    }
}

impl TailLog {
    pub(super) fn count(&mut self, items: &[ConversationItem]) {
        for item in items {
            match item {
                ConversationItem::UserMessage { text, .. } => {
                    if self.used.prompts == 0 {
                        self.used.first_prompt = clip_prompt(text);
                    }
                    self.used.prompts += 1;
                }
                ConversationItem::ToolUse { .. } => self.used.tool_calls += 1,
                _ => {}
            }
        }
    }
}

impl TailLog {
    /// `items`, which it had, are to enter again or to make room for others.
    pub(super) fn uncount(&mut self, items: &[ConversationItem]) {
        for item in items {
            let counted = match item {
                ConversationItem::UserMessage { .. } => &mut self.used.prompts,
                ConversationItem::ToolUse { .. } => &mut self.used.tool_calls,
                _ => continue,
            };
            *counted = counted.saturating_sub(1);
        }
    }
}

impl ConversationStore {
    /// Where the totals go as they grow. Set once, before any chat is opened.
    pub fn set_use_store(&self, keep: impl Fn(&str, &SessionUse) -> bool + Send + Sync + 'static) {
        let _ = self.use_store.set(Box::new(keep));
    }

    /// Say what the session of the chat `key` was used for, its log not
    /// locked. `false` when nobody has a row of it.
    pub(super) fn tell_use(&self, key: &str, used: &SessionUse) -> bool {
        if !owner(key).1.is_empty() || *used == SessionUse::default() {
            return true;
        }
        self.use_store.get().is_none_or(|keep| keep(key, used))
    }
}

#[cfg(test)]
mod tests;
