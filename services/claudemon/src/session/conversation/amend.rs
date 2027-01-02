//! Changes in the middle of a chat, where the provider's file says so: the
//! result of a call that the user said something after, a rewind in one of
//! several files, and a file that is another session's.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::claude_file::still_there;
use super::file::{for_each_line, record_id, TakenBack};
use super::stored::{call_source, source_of};
use super::turns::Changes;
use super::{ConversationItem, ConversationStore};
use crate::store::chats::owner;

impl ConversationStore {
    /// Put the `result` of a call in front of the next message of the user, if
    /// the chat or what is `new` in it has one already. Whether it has: else it
    /// goes behind `new`, like everything else (blocking).
    pub(super) fn answer(
        &self,
        key: &str,
        result: &ConversationItem,
        new: &mut Vec<ConversationItem>,
    ) -> bool {
        let ConversationItem::ToolResult { tool_use_id, .. } = result else {
            return false;
        };
        let source = call_source(tool_use_id);
        // A model may use an id again.
        let is_it = |item: &ConversationItem| source_of(item).as_deref() == Some(&source);
        let is_next = |item: &ConversationItem| {
            matches!(
                item,
                ConversationItem::UserMessage { .. } | ConversationItem::SlashCommand { .. }
            )
        };
        let put = |new: &mut Vec<ConversationItem>, from: usize| {
            let next = new[from..].iter().position(is_next);
            next.map(|at| new.insert(from + at, result.clone()))
                .is_some()
        };
        if let Some(at) = new.iter().rposition(is_it) {
            return put(new, at);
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
            if since.ids.first() != Some(&call) {
                return false;
            }
            let Some(at) = since.items.iter().position(is_next) else {
                return put(new, 0);
            };
            let mut items = vec![result.clone()];
            if !self.is_importing(key) {
                items = self.with_derived(key, &since.items[..at], items);
            }
            let mut were = vec![0; items.len()];
            items.extend_from_slice(&since.items[at..]);
            were.extend_from_slice(&since.ids[at..]);
            self.keep_news_of(key, Some(since.ids[at]), (&mut items, &mut were), 0);
            let changes = Changes {
                from: Some(since.ids[at]),
                items,
                were,
                as_was: true,
                over: None,
                of_over: 0,
                writing: None,
            };
            let mut place = self.saved_place(key).unwrap_or_default();
            if self.change(key, &since, changes, &mut place) {
                return true;
            }
        }
    }

    /// The user went back to before the message `back`, if the chat has it.
    /// What was said after it in another conversation stays, and what is still
    /// `there` in one (blocking).
    pub(super) fn go_back(&self, key: &str, back: &TakenBack, there: &HashSet<u64>) {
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
                let is_of = |id: &str| {
                    let id = record_id(id);
                    !there.contains(&id) && with.is_none_or(|with| with.contains(&id))
                };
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
            if kept.len() == since.ids.len() {
                return;
            }
            let changes = Changes {
                from: Some(id),
                items: kept.iter().map(|at| since.items[*at].clone()).collect(),
                were: kept.iter().map(|at| since.ids[*at]).collect(),
                as_was: kept.last() == Some(&(since.ids.len() - 1)),
                over: None,
                of_over: 0,
                writing: None,
            };
            let ends_earlier = !changes.as_was;
            let mut place = self.saved_place(key).unwrap_or_default();
            if self.change(key, &since, changes, &mut place) {
                if let Some(mut log) = self.logs.get_mut(key).filter(|_| ends_earlier) {
                    log.beside.cut();
                }
                return;
            }
        }
    }

    /// The transcript at `path` is another session's: what the chat has of it
    /// goes, but not what is in one of `its` own too (blocking).
    pub(crate) fn leave(&self, key: &str, path: &Path, its: &[PathBuf]) -> std::io::Result<()> {
        let there = still_there(its)?;
        let with = Arc::new(still_there(&[path.to_owned()])?);
        let mut said = Vec::new();
        for_each_line(path, 0, u64::MAX, |line, _| {
            let row: Value = serde_json::from_slice(line).unwrap_or_default();
            let (uuid, at) = (row["uuid"].as_str(), row["timestamp"].as_str());
            let uuid =
                uuid.filter(|uuid| row["type"] == "user" && !there.contains(&record_id(uuid)));
            said.extend(uuid.map(|uuid| TakenBack {
                uuid: uuid.to_owned(),
                at: at.map(str::to_owned),
                with: Some(with.clone()),
            }));
            true
        })?;
        // Only an open chat is changed.
        let opens = !self.logs.contains_key(key);
        if opens {
            self.open_chat(key, "claude", None, self.load_chat(key));
        }
        for message in &said {
            self.go_back(key, message, &there);
        }
        if opens {
            self.forget(key);
        }
        Ok(())
    }

    fn stored(&self, key: &str, source: &str, of: (&str, Option<&str>)) -> Option<u64> {
        let (session_id, agent_id) = owner(key);
        let found = (self.saver()?.db).find(session_id, agent_id, source, of);
        found.ok().flatten()
    }
}
