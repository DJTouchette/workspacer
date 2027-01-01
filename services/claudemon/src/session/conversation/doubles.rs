//! Items that an older engine added to a saved chat once more.
//!
//! An engine from before Claude's and Codex's chats were saved still saves to a
//! chat that is there already. As it resumes such a session it reads the
//! provider's file into its log, and so all of that a second time into the
//! chat, without the ids that would tell it from what is there. After an update
//! those items are taken out, where the file has them: what of it the chat
//! lacks is then read from there as always.

use std::collections::HashSet;
use std::path::Path;

use super::file::{for_each_line, record_id, FileReader};
use super::stored::{decode, source_of};
use super::ConversationItem;
use crate::session::launch_preamble::SEPARATOR;
use crate::store::chats::Unnamed;

/// Shorter than this, words from the middle of others prove nothing.
const PROOF: usize = 16;

/// An item that may be there twice.
pub(crate) struct Replayed {
    pub(super) id: u64,
    pub(super) item: ConversationItem,
    run: u64,
}

/// Of the items without a stored id, those an older engine added: it left out
/// also the ids that this one would have stored.
pub(super) fn replayed(rows: Vec<Unnamed>) -> Vec<Replayed> {
    let items = rows.into_iter().filter_map(|row| {
        Some(Replayed {
            id: row.id,
            item: decode(&row.kind, &row.body).ok()?,
            run: row.after,
        })
    });
    let mut items: Vec<_> = items.collect();
    let named = |one: &&Replayed| source_of(&one.item).is_some();
    let runs: HashSet<u64> = items.iter().filter(named).map(|one| one.run).collect();
    items.retain(|one| runs.contains(&one.run));
    items
}

/// Which of `items` are in the file at `path`, by their ids in the chat
/// (blocking, for as long as the file is long).
pub(super) fn in_file(
    items: &[Replayed],
    path: &Path,
    mut reader: Box<dyn FileReader>,
) -> std::io::Result<HashSet<u64>> {
    if items.is_empty() {
        return Ok(HashSet::new());
    }
    let (mut ids, mut messages) = (HashSet::new(), HashSet::new());
    // Every message behind a space, which none has in it.
    let mut all = String::new();
    // Not looked over first, so it also tells what was taken back since.
    let len = std::fs::metadata(path)?.len();
    for_each_line(path, 0, len, |line, end| {
        for item in reader.read(line, end).items {
            ids.extend(source_of(&item).map(|id| record_id(&id)));
            if let Some(text) = text_of(&item) {
                // Sent behind the instructions of its session, or not.
                let told = text.match_indices(SEPARATOR);
                let told = told.map(|(at, _)| words(&text[at + SEPARATOR.len()..]));
                messages.extend(told.map(|words| record_id(&words)));
                let words = words(text);
                messages.insert(record_id(&words));
                all.push(' ');
                all.push_str(&words);
            }
        }
        true
    })?;
    let mut there = HashSet::new();
    // A reply can be in the chat in pieces, each under an id of its own.
    let same = |a: &Replayed, b: &Replayed| {
        let reply = |one: &Replayed| matches!(one.item, ConversationItem::AssistantText { .. });
        let thought = |one: &Replayed| matches!(one.item, ConversationItem::Reasoning { .. });
        reply(a) && reply(b) || thought(a) && thought(b)
    };
    for message in items.chunk_by(same) {
        let said: String = message
            .iter()
            .filter_map(|one| text_of(&one.item))
            .collect();
        let said = words(&said);
        let is_whole = !said.is_empty() && messages.contains(&record_id(&said));
        for one in message {
            let named = || source_of(&one.item).is_some_and(|id| ids.contains(&record_id(&id)));
            let part = text_of(&one.item)
                .map(words)
                .filter(|part| !part.is_empty());
            // To look through all of it is left for last.
            let is_part = || {
                part.is_some_and(|part| {
                    messages.contains(&record_id(&part))
                        || same(one, one) && all.contains(&format!(" {part}"))
                        || part.len() >= PROOF && all.contains(&part)
                })
            };
            if is_whole || named() || is_part() {
                there.insert(one.id);
            }
        }
    }
    Ok(there)
}

fn text_of(item: &ConversationItem) -> Option<&str> {
    match item {
        ConversationItem::UserMessage { text, .. }
        | ConversationItem::AssistantText { text, .. }
        | ConversationItem::Reasoning { text, .. } => Some(text),
        _ => None,
    }
}

/// `text` without its white space.
fn words(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}
