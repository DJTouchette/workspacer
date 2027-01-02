//! The pull requests and tickets that what is said or done in a chat names, and
//! the rule that a chat names each thing once.
//!
//! What is looked at is narrow on purpose: whole messages, and what a command
//! that makes a pull request printed. Any other output of a tool may list a
//! hundred of them that the chat is not about.

use std::collections::HashMap;

use serde_json::Value;
use workspacer_kernel::agent_message::agent_message;
use workspacer_kernel::hub_blocks;
use workspacer_kernel::remote::{parse_pull_request, PrRef};
use workspacer_kernel::search_text::Words;
use workspacer_kernel::web_refs::{mentioned, pull_request_id, WebRef};

use super::decisions::now;
use super::linked::{By, Link, Linked, Opens, PullRequestAction, TicketAction, Via, Who};
use super::{search, ConversationItem, ConversationStore, TailLog};
use crate::store::chats::owner;

#[cfg(test)]
mod tests;

/// One message mentions no more than this many: it is a list, not a talk.
const MOST: usize = 50;

// ── What is named ────────────────────────────────────────────────────────

fn linked(id: String, url: String, by: By, via: Via, at: Option<&String>) -> Linked {
    Linked {
        id,
        link: Link {
            open: Opens::Url,
            target: url,
        },
        by,
        via,
        timestamp: at.cloned().or_else(now),
    }
}

fn pull_request(
    pr: &PrRef,
    action: PullRequestAction,
    (by, via): (By, Via),
    at: Option<&String>,
) -> ConversationItem {
    ConversationItem::PullRequest {
        repo: pr.repo.display(),
        number: pr.number,
        title: None,
        action,
        linked: linked(pull_request_id(pr), pr.url(), by, via, at),
    }
}

/// Those whose addresses are in `message` of the chat `key`.
pub(super) fn of_message(key: &str, message: &ConversationItem) -> Vec<ConversationItem> {
    // What Workspacer or a provider wrote as the user is no talk of theirs.
    let Some((who, text)) = search::said(message) else {
        return Vec::new();
    };
    let (sender, at) = match message {
        ConversationItem::UserMessage {
            text, timestamp, ..
        } => {
            let text = hub_blocks::strip_hub_blocks(text).unwrap_or(text);
            let sender = agent_message(text).map(|message| message.session.to_owned());
            (sender, timestamp.as_ref())
        }
        ConversationItem::AssistantText { timestamp, .. } => (None, timestamp.as_ref()),
        _ => return Vec::new(),
    };
    // Only the agent that started a subagent asks it for anything.
    let is_user = who == "user" && owner(key).1.is_empty();
    let by = By {
        who: if is_user { Who::User } else { Who::Agent },
        session: sender,
        tool_use_id: None,
    };
    let named = mentioned(&text, MOST).into_iter().map(|named| match named {
        WebRef::PullRequest(pr) => pull_request(
            &pr,
            PullRequestAction::Mentioned,
            (by.clone(), Via::Text),
            at,
        ),
        WebRef::Ticket(ticket) => ConversationItem::Ticket {
            linked: linked(
                WebRef::Ticket(ticket.clone()).id(),
                ticket.url,
                by.clone(),
                Via::Text,
                at,
            ),
            key: ticket.key,
            title: None,
            action: TicketAction::Mentioned,
        },
    });
    named.collect()
}

/// The pull requests that the command of `call` made, by its `result`.
pub(super) fn of_result(
    call: &ConversationItem,
    result: &ConversationItem,
) -> Vec<ConversationItem> {
    let (
        ConversationItem::ToolUse { id, input, .. },
        ConversationItem::ToolResult {
            content,
            is_error: false,
            timestamp,
            ..
        },
    ) = (call, result)
    else {
        return Vec::new();
    };
    let makes = command_of(input).map_or(0, |command| makes_pull_requests(&command));
    // `gh` names the one that is there already in the same way.
    if makes == 0 || content.contains("already exists") {
        return Vec::new();
    }
    // It prints the address alone in a line.
    let made = content
        .lines()
        .filter_map(|line| parse_pull_request(line.trim(), None).filter(|_| is_address(line)));
    let by = By {
        who: Who::Agent,
        session: None,
        tool_use_id: Some(id.clone()),
    };
    let made = made.take(makes).map(|pr| {
        let how = (by.clone(), Via::Tool);
        pull_request(&pr, PullRequestAction::Created, how, timestamp.as_ref())
    });
    made.collect()
}

fn is_address(line: &str) -> bool {
    let line = line.trim();
    (line.starts_with("https://") || line.starts_with("http://"))
        && !line.contains(char::is_whitespace)
}

/// The shell command a tool call ran, as the providers spell it.
fn command_of(input: &Value) -> Option<String> {
    match input.get("command").or_else(|| input.get("cmd"))? {
        Value::String(command) => Some(command.clone()),
        Value::Array(words) => {
            let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
            Some(words.join(" "))
        }
        _ => None,
    }
}

/// How often `command` says `gh pr create`, or the same for GitLab.
fn makes_pull_requests(command: &str) -> usize {
    let parts = command.split([';', '|', '&', '\n', '(', ')', '`']);
    parts.filter(|part| makes_one(part)).count()
}

fn makes_one(command: &str) -> bool {
    let word = |word: &str| -> String { word.trim_matches(['"', '\'']).to_owned() };
    let mut words = command.split_whitespace().map(word);
    let is_cli = |word: &String| {
        let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
        let name = name.strip_suffix(".exe").unwrap_or(name);
        matches!(name, "gh" | "glab")
    };
    if !words.any(|word| is_cli(&word)) {
        return false;
    }
    let words: Vec<String> = words.collect();
    // `-R owner/name` may be before either word.
    let noun = words.iter().position(|word| word == "pr" || word == "mr");
    let made = noun.is_some_and(|at| {
        let mut rest = words[at + 1..].iter();
        let verb = loop {
            match rest.next().map(String::as_str) {
                Some("-R" | "--repo") => drop(rest.next()),
                Some(flag) if flag.starts_with('-') => {}
                verb => break verb,
            }
        };
        at <= 2 && matches!(verb, Some("create" | "new"))
    });
    made && !words
        .iter()
        .any(|word| word == "--dry-run" || word == "--web" || word == "-w")
}

// ── What a search finds them by ──────────────────────────────────────────

/// The words of a linked item; `None` for one the message beside it has as
/// well.
pub(super) fn words(item: &ConversationItem) -> Option<String> {
    let with = |name: &str, more: &Option<String>| match more {
        Some(more) => format!("{name} {more}"),
        None => name.to_owned(),
    };
    Some(match item {
        ConversationItem::Board { title, summary, .. } => with(title, summary),
        ConversationItem::PullRequest {
            repo,
            number,
            title,
            ..
        } => with(&format!("{repo}#{number}"), title),
        ConversationItem::Ticket {
            key, title, action, ..
        } => {
            // The address in the message has `PROJ-7`, but not `o/r#12`.
            if *action == TicketAction::Mentioned && !key.contains('#') {
                return None;
            }
            with(key, title)
        }
        ConversationItem::Agent { label, .. } => label.clone(),
        _ => return None,
    })
}

/// Whether `item`, which has all of `looked_for`, is only mentioned, and that
/// by nothing but its repository: the message itself is found by that, and a
/// repository is in every address of a list.
pub(crate) fn is_told_by_message(item: &ConversationItem, looked_for: &Words) -> bool {
    let repo = match item {
        ConversationItem::PullRequest {
            repo,
            action: PullRequestAction::Mentioned,
            ..
        } => repo,
        ConversationItem::Ticket {
            key,
            action: TicketAction::Mentioned,
            ..
        } => key.split('#').next().unwrap_or(key),
        _ => return false,
    };
    looked_for.all_in_text(repo)
}

// ── Once in a chat ───────────────────────────────────────────────────────

/// The kinds a chat names once, as they are stored.
pub(super) const KINDS: [&str; 4] = ["board", "pull_request", "ticket", "agent"];

/// What a linked item is of.
type Thing = (&'static str, String);

/// What `item` is of, and how much it says of it: only one that says more is
/// news in the same chat. `None` for what may be said again (a file changes
/// again).
fn names(item: &ConversationItem) -> Option<(Thing, u64)> {
    let (kind, linked, says) = match item {
        ConversationItem::Board {
            linked, revision, ..
        } => (KINDS[0], linked, *revision),
        ConversationItem::PullRequest { linked, action, .. } => (KINDS[1], linked, *action as u64),
        ConversationItem::Ticket { linked, action, .. } => (KINDS[2], linked, *action as u64),
        ConversationItem::Agent { linked, .. } => (KINDS[3], linked, 0),
        _ => return None,
    };
    Some(((kind, linked.id.clone()), says))
}

/// What a chat names, and the most it says of each.
#[derive(Default, Clone)]
pub(super) struct Named(HashMap<Thing, u64>);

impl Named {
    /// Whether `item` says more than this. It does from then on.
    fn is_news(&mut self, item: &ConversationItem) -> bool {
        let Some((thing, says)) = names(item) else {
            return true;
        };
        match self.0.get_mut(&thing) {
            Some(said) if *said >= says => false,
            Some(said) => {
                *said = says;
                true
            }
            None => {
                self.0.insert(thing, says);
                true
            }
        }
    }

    fn add<'a>(&mut self, items: impl IntoIterator<Item = &'a ConversationItem>) {
        for item in items {
            self.is_news(item);
        }
    }
}

/// What the part of a chat names that is only in the store, as far as it was
/// read: everything below an id.
#[derive(Default)]
pub(super) struct StoredNames {
    below: u64,
    named: Named,
}

impl ConversationStore {
    /// Take out of `items`, which are about to go to the end of `log`, what the
    /// chat names already.
    pub(super) fn keep_news(
        &self,
        key: &str,
        log: &mut TailLog,
        items: &mut Vec<ConversationItem>,
    ) {
        if !items.iter().any(|item| names(item).is_some()) {
            return;
        }
        let mut named = self.stored_names(key, log);
        named.add(&log.items);
        items.retain(|item| named.is_news(item));
    }

    /// What the store's part of `log` names (blocking, a small read: each item
    /// is read once).
    fn stored_names(&self, key: &str, log: &mut TailLog) -> Named {
        let held_from = log.held_from();
        let Some(saved) = log.saved.as_mut().filter(|saved| saved.older.is_some()) else {
            return Named::default();
        };
        let stored = &mut saved.named;
        if stored.below < held_from {
            if let Some(read) = self.named_in_store(key, stored.below..held_from) {
                stored.named.add(&read);
                stored.below = held_from;
            }
        }
        stored.named.clone()
    }

    fn named_in_store(
        &self,
        key: &str,
        ids: std::ops::Range<u64>,
    ) -> Option<Vec<ConversationItem>> {
        self.saver()?.of_kinds(key, &KINDS, ids)
    }

    /// The same for new ones among `items`, which are to be in the chat from the
    /// item `from` on: `were` has 0 for a new one. Gives how many of the first
    /// `ends` are left (blocking).
    pub(super) fn keep_news_of(
        &self,
        key: &str,
        from: Option<u64>,
        (items, were): (&mut Vec<ConversationItem>, &mut Vec<u64>),
        ends: usize,
    ) -> usize {
        let is_new = |(item, was): (&ConversationItem, &u64)| *was == 0 && names(item).is_some();
        if !items.iter().zip(were.iter()).any(is_new) {
            return ends;
        }
        let from = from.unwrap_or(u64::MAX);
        let mut named = Named::default();
        let mut stored = 0..0;
        if let Some(log) = self.logs.get(key) {
            let held = log.item_ids.partition_point(|id| *id < from);
            named.add(&log.items[..held]);
            if log
                .saved
                .as_ref()
                .is_some_and(|saved| saved.older.is_some())
            {
                stored = 0..log.held_from().min(from);
            }
        }
        if !stored.is_empty() {
            named.add(&self.named_in_store(key, stored).unwrap_or_default());
        }
        let stays = items.iter().zip(were.iter()).filter(|(_, was)| **was != 0);
        named.add(stays.map(|(item, _)| item));
        let mut ends_then = ends;
        let (all, all_were) = (std::mem::take(items), std::mem::take(were));
        for (at, (item, was)) in all.into_iter().zip(all_were).enumerate() {
            if was != 0 || named.is_news(&item) {
                items.push(item);
                were.push(was);
            } else if at < ends {
                ends_then -= 1;
            }
        }
        ends_then
    }
}
