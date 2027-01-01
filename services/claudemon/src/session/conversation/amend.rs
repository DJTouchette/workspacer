//! Changes in the middle of a chat, where the provider's file says so: the
//! result of a call that other things were said after, and a rewind in one of
//! several files.

use super::file::{record_id, TakenBack};
use super::stored::{call_source, source_of};
use super::turns::Changes;
use super::{ConversationItem, ConversationStore};
use crate::store::chats::owner;

impl ConversationStore {
    /// Put the `result` of a call behind it, and behind what else was called
    /// with it, if something was said after that. Whether it was: else it goes
    /// behind `new`, like everything else (blocking).
    pub(super) fn answer(
        &self,
        key: &str,
        result: &ConversationItem,
        new: &[ConversationItem],
    ) -> bool {
        let ConversationItem::ToolResult { tool_use_id, .. } = result else {
            return false;
        };
        let source = call_source(tool_use_id);
        // A model may use an id again.
        let is_it = |item: &ConversationItem| source_of(item).as_deref() == Some(&source);
        if new.iter().any(is_it) {
            return false;
        }
        loop {
            let held = self.logs.get(key).and_then(|log| {
                let at = log.items.iter().rposition(is_it)?;
                Some(log.item_ids[at])
            });
            let Some(call) = held.or_else(|| self.stored(key, &source, ("", None))) else {
                return false;
            };
            let Ok(since) = self.since(key, call - 1) else {
                return false;
            };
            let with_it = |item: &ConversationItem| {
                matches!(
                    item,
                    ConversationItem::ToolUse { .. }
                        | ConversationItem::ToolResult { .. }
                        | ConversationItem::Decision(_)
                )
            };
            let at = since.items.iter().take_while(|item| with_it(item)).count();
            if since.ids.first() != Some(&call) || at == since.items.len() {
                return false;
            }
            let items = [result.clone()].into_iter();
            let changes = Changes {
                from: Some(since.ids[at]),
                items: items.chain(since.items[at..].iter().cloned()).collect(),
                were: [0].iter().chain(&since.ids[at..]).copied().collect(),
                as_was: true,
                over: None,
            };
            let place = self.saved_place(key).unwrap_or_default();
            if self.change(key, &since, changes, &place) {
                return true;
            }
        }
    }

    /// The user went back to before the message `back`, if the chat has it.
    /// What was said after it in another conversation stays (blocking).
    pub(super) fn go_back(&self, key: &str, back: &TakenBack) {
        let is_it = |item: &ConversationItem| match item {
            ConversationItem::UserMessage {
                uuid, receipt_uuid, ..
            } => uuid.as_ref().or(receipt_uuid.as_ref()) == Some(&back.uuid),
            ConversationItem::SlashCommand { timestamp, .. } => {
                timestamp.is_some() && *timestamp == back.at
            }
            _ => false,
        };
        let source = format!("u:{}", back.uuid);
        let command = ("slash_command", back.at.as_deref());
        loop {
            let held = self.logs.get(key).and_then(|log| {
                let at = log.items.iter().position(is_it)?;
                Some(log.item_ids[at])
            });
            let Some(id) = held.or_else(|| self.stored(key, &source, command)) else {
                return;
            };
            let Ok(since) = self.since(key, id - 1) else {
                return;
            };
            // One that is gone, and soon from the store too.
            if since.ids.first() != Some(&id) {
                return;
            }
            // What does not say where it is from is from where the last one was.
            let mut goes = true;
            let mut stays = |item: &ConversationItem| {
                let with = back.with.as_ref();
                let is_of = |id: &str| with.is_none_or(|with| with.contains(&record_id(id)));
                goes = match item {
                    ConversationItem::UserMessage {
                        uuid: Some(uuid), ..
                    } => is_of(uuid),
                    ConversationItem::SlashCommand {
                        timestamp: Some(at),
                        ..
                    } => is_of(at),
                    // The CLI may have written it under an id of its own.
                    ConversationItem::UserMessage {
                        receipt_uuid: Some(sent),
                        ..
                    } => goes || is_of(sent),
                    _ => goes,
                };
                !goes
            };
            let kept = (0..since.ids.len()).filter(|at| stays(&since.items[*at]));
            let kept: Vec<usize> = kept.collect();
            let changes = Changes {
                from: Some(id),
                items: kept.iter().map(|at| since.items[*at].clone()).collect(),
                were: kept.iter().map(|at| since.ids[*at]).collect(),
                as_was: kept.last() == Some(&(since.ids.len() - 1)),
                over: None,
            };
            let place = self.saved_place(key).unwrap_or_default();
            if self.change(key, &since, changes, &place) {
                return;
            }
        }
    }

    fn stored(&self, key: &str, source: &str, of: (&str, Option<&str>)) -> Option<u64> {
        let (session_id, agent_id) = owner(key);
        let found = (self.saver()?.db).find(session_id, agent_id, source, of);
        found.ok().flatten()
    }
}
