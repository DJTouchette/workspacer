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
use workspacer_kernel::remote::{parse_pull_request, Kind, PrRef};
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
        ConversationItem::AssistantText { timestamp, .. }
        // `/review <address>`
        | ConversationItem::SlashCommand { timestamp, .. } => (None, timestamp.as_ref()),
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
    let Some(host) = command_of(input).and_then(|command| made_by(&command)) else {
        return Vec::new();
    };
    // `gh` names the one that is there already in the same way.
    let is_there = |line: &str| {
        line.contains("already exists")
            && (line.contains("pull request") || line.contains("merge request"))
    };
    if content.lines().any(is_there) {
        return Vec::new();
    }
    // It prints the address alone in a line, and last.
    let made = content.lines().rev().find_map(|line| {
        let line = line.trim();
        let is_address = (line.starts_with("https://") || line.starts_with("http://"))
            && !line.contains(|c: char| c.is_whitespace() || c == '#' || c == '?');
        is_address.then(|| parse_pull_request(line, Some(host)))?
    });
    let by = By {
        who: Who::Agent,
        session: None,
        tool_use_id: Some(id.clone()),
    };
    let made = made.map(|pr| {
        let how = (by, Via::Tool);
        pull_request(&pr, PullRequestAction::Created, how, timestamp.as_ref())
    });
    made.into_iter().collect()
}

/// The shell command a tool call ran, as the providers spell it.
fn command_of(input: &Value) -> Option<String> {
    let named = ["command", "cmd", "CommandLine"];
    match named.iter().find_map(|name| input.get(name))? {
        Value::String(command) => Some(command.clone()),
        Value::Array(words) => {
            let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
            match &words[..] {
                [_, .., flag, command] if runs_a_command(flag) => Some((*command).to_owned()),
                _ => Some(words.join(" ")),
            }
        }
        _ => None,
    }
}

/// Of a shell: `bash -lc '...'`.
fn runs_a_command(flag: &str) -> bool {
    matches!(flag, "-c" | "-lc" | "-ic" | "-Command")
}

/// The kind of server `command` makes one pull request on. `None` where it makes
/// none, or may print the address of another: it makes several, or has `gh` or
/// `glab` do something else as well (`gh pr view || gh pr create`).
fn made_by(command: &str) -> Option<Kind> {
    if !command.contains("gh") && !command.contains("glab") {
        return None;
    }
    let mut all = Vec::new();
    hosted_commands(command, 0, &mut all);
    match all[..] {
        [Some(kind)] => Some(kind),
        _ => None,
    }
}

/// Each `gh` and `glab` in `command`: the kind of server where it makes a pull
/// request, else `None`.
fn hosted_commands(command: &str, depth: u8, all: &mut Vec<Option<Kind>>) {
    for words in simple_commands(&without_heredocs(command)) {
        if let Some(at) = words.iter().position(|word| runs_a_command(word)) {
            let is_shell =
                ["sh", "bash", "zsh", "pwsh", "powershell"].contains(&program(&words[0]));
            if let Some(inner) = words.get(at + 1).filter(|_| is_shell && depth < 3) {
                hosted_commands(inner, depth + 1, all);
                continue;
            }
        }
        // `GH_TOKEN=x`, `then` and the like may come first.
        let mut rest = words.iter().skip_while(|word| {
            let name = word.split('=').next().unwrap_or(word);
            let is_set = name.len() < word.len()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            is_set || BEFORE.contains(&word.as_str())
        });
        let (kind, noun) = match rest.next().map(|word| program(word)) {
            Some("gh") => (Kind::Github, "pr"),
            Some("glab") => (Kind::Gitlab, "mr"),
            _ => continue,
        };
        all.push(makes_one(rest, noun).then_some(kind));
    }
}

/// What a command may begin with.
const BEFORE: [&str; 13] = [
    "if", "then", "else", "elif", "while", "until", "do", "!", "{", "env", "time", "exec",
    "command",
];

fn program(word: &str) -> &str {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// Whether `gh` or `glab` with `words` makes a pull request.
fn makes_one<'a>(mut words: impl Iterator<Item = &'a String>, noun: &str) -> bool {
    let mut said = Vec::new();
    while let Some(word) = words.next() {
        match word.as_str() {
            // It only says what it would do, or leaves it to the browser.
            "--dry-run" | "--dry-run=true" | "--web" | "--web=true" | "-w" => return false,
            // Before or behind either word.
            "-R" | "--repo" => drop(words.next()),
            word if !word.starts_with('-') => said.push(word),
            _ => {}
        }
    }
    matches!(said[..], [of, "create" | "new", ..] if of == noun)
}

/// `command` without the texts that are in it (`<<'EOF'`).
fn without_heredocs(command: &str) -> String {
    let command = command.replace("\\\n", " ");
    let mut lines = command.lines();
    let mut all = String::new();
    while let Some(line) = lines.next() {
        all.push_str(line);
        all.push('\n');
        let Some((_, rest)) = line.split_once("<<") else {
            continue;
        };
        let end = rest.trim_start_matches('-').trim_start();
        let end = match end.chars().next() {
            Some(quote @ ('\'' | '"')) => end[1..].split(quote).next(),
            _ => end
                .trim_start_matches('\\')
                .split(|c: char| c.is_whitespace() || ";|&()<>".contains(c))
                .next(),
        };
        // It may be something else: `1 << 2`, or a word of a text.
        let end = end.filter(|end| !end.is_empty());
        let mut behind = lines.clone();
        if end.is_some_and(|end| behind.any(|line| line.trim() == end)) {
            lines = behind;
        }
    }
    all
}

/// The words of each command in a line of shell, without their quotes. What is
/// in quotes is one word; nothing is filled in.
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    let (mut all, mut words): (Vec<Vec<String>>, Vec<String>) = Default::default();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (Some('"') | None, '\\') => {
                // A Windows path has them too.
                let next = chars.next();
                let word = word.get_or_insert_default();
                if next.is_some_and(|next| next.is_alphanumeric()) {
                    word.push('\\');
                }
                word.extend(next);
            }
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, ';' | '|' | '&' | '\n' | '(' | ')' | '`') => {
                words.extend(word.take());
                all.push(std::mem::take(&mut words));
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, '#') if word.is_none() => {
                // A comment.
                chars.by_ref().find(|c| *c == '\n');
                all.push(std::mem::take(&mut words));
            }
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    all.push(words);
    all.retain(|words| !words.is_empty());
    all
}

// ── What a search finds them by ──────────────────────────────────────────

/// The words of a linked item.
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
        ConversationItem::Ticket { key, title, .. } => with(key, title),
        ConversationItem::Agent { label, .. } => label.clone(),
        _ => return None,
    })
}

/// Whether `item`, which has all of `looked_for`, is only mentioned, and its
/// address has that too: then the message with the address is found already.
/// `shop#12` is in no address.
pub(crate) fn is_told_by_message(item: &ConversationItem, looked_for: &Words) -> bool {
    let (ConversationItem::PullRequest {
        linked,
        action: PullRequestAction::Mentioned,
        ..
    }
    | ConversationItem::Ticket {
        linked,
        action: TicketAction::Mentioned,
        ..
    }) = item
    else {
        return false;
    };
    looked_for.all_in_text(&linked.link.target)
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

    /// Read what the saved part of the chat `key` names, before its lock is held
    /// for anybody who has something to say (blocking).
    pub(super) fn know_names(&self, key: &str) {
        let stands = |log: &TailLog| (log.epoch, log.held_from());
        let at = self.logs.get(key).and_then(|log| {
            let is_older = log.saved.as_ref()?.older.is_some();
            is_older.then(|| stands(&log))
        });
        let Some((epoch, below)) = at else { return };
        let Some(read) = self.named_in_store(key, 0..below) else {
            return;
        };
        let mut log = self
            .logs
            .get_mut(key)
            .filter(|log| stands(log) == (epoch, below));
        if let Some(saved) = log.as_mut().and_then(|log| log.saved.as_mut()) {
            let mut named = Named::default();
            named.add(&read);
            saved.named = StoredNames { below, named };
        }
    }

    /// What the store's part of `log` names (blocking, but [`Self::know_names`]
    /// read it; what the log let go of since is a small read, and all of it is
    /// only read here after a cut).
    fn stored_names(&self, key: &str, log: &mut TailLog) -> Named {
        let held_from = log.held_from();
        let Some(saved) = log.saved.as_mut().filter(|saved| saved.older.is_some()) else {
            return Named::default();
        };
        let stored = &mut saved.named;
        if stored.below < held_from {
            // One that cannot be read is not tried again with every link.
            let read = self.named_in_store(key, stored.below..held_from);
            stored.named.add(&read.unwrap_or_default());
            stored.below = held_from;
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
