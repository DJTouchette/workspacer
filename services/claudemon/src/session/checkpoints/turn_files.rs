//! The files that a turn changed and no tool call named, for its chat.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::Instant;

use super::git::{self, Skip};
use super::{ActiveTurn, ConversationStore, Ended, READ_BUDGET};
use crate::session::conversation::changed_files::{absolute, folder_items, Changed};
use crate::session::conversation::FileChange;

/// How long the chat may take to have what its agent wrote of its last calls.
const UNTIL_READ: Duration = Duration::from_secs(2);

/// Put into the chat of `id` what changed in the turn `ended` and no tool
/// named.
pub(super) async fn tell(conv: &ConversationStore, id: &str, ended: &Ended) -> Result<(), Skip> {
    let turn = &ended.turn;
    let no_chat = || Skip::new("the session has no chat");
    let deadline = Instant::now() + READ_BUDGET;
    let (before, after) = (&ended.before, &ended.after);
    let changes = turn.repo.changes(before, after, true, deadline).await?;
    conv.until_read(id, UNTIL_READ).await;
    // A session can be over by now, and its chat only in the store.
    let has_chat = |conv: &ConversationStore| conv.position(id).is_some() || conv.has_saved(id);
    if !has_chat(conv) {
        return Err(no_chat());
    }
    let (top, cwd) = (turn.repo.top.clone(), PathBuf::from(&turn.cwd));
    // The next turn may be at work already.
    let during_it = turn.started_at..ended.taken_at;
    let (chat, of) = (conv.clone(), id.to_owned());
    let files = tokio::task::spawn_blocking(move || {
        unnamed(changes, &chat.named(&of, during_it), &top, &cwd)
    });
    let files = files.await.map_err(|err| Skip::new(err.to_string()))?;
    // It would begin one.
    if !has_chat(conv) {
        return Err(no_chat());
    }
    conv.put_beside(id, folder_items(files, ended.shared, Some(during(turn))));
    Ok(())
}

/// A time in `turn` that is neither before the message it began with nor after
/// the one that came next: both can be a moment off.
fn during(turn: &ActiveTurn) -> String {
    let end = turn.ended_at.unwrap_or_else(super::now_ms);
    let at = end - ((end - turn.started_at) / 2).clamp(0, 1_000);
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(at) * 1_000_000);
    let at = at.unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    at.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// `changes`, relative to `top`, without those that tools `named` already, with
/// the names the session in `cwd` has for them.
fn unnamed(
    changes: Vec<git::FileChange>,
    named: &[Changed],
    top: &Path,
    cwd: &Path,
) -> Vec<Changed> {
    let whole = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let real_top = whole(top);
    // What tools left each file as.
    let mut left: HashMap<PathBuf, FileChange> = HashMap::new();
    for file in named {
        if let Some(old) = &file.old_path {
            left.insert(real(Path::new(old)), FileChange::Deleted);
        }
        left.insert(real(Path::new(&file.path)), file.change);
        // Written through a link, or with other capitals than it has on the
        // disk: git names the file itself.
        if let Ok(itself) = std::fs::canonicalize(&file.path) {
            left.entry(itself).or_insert(file.change);
        }
    }
    // The real path of the repository is not what the session calls it where a
    // link leads there.
    let below = whole(cwd).strip_prefix(&real_top).map(Path::to_path_buf);
    let below = below.unwrap_or_default();
    let called = cwd.ancestors().nth(below.components().count());
    let called = called.filter(|called| whole(called) == real_top);
    // Or the link leads right to a folder in it.
    let is_below = whole(cwd) == real_top.join(&below);
    let spelled = |path: &str| {
        let whole = match Path::new(path).strip_prefix(&below) {
            Ok(rest) if is_below => cwd.join(rest),
            _ => called.unwrap_or(top).join(path),
        };
        absolute(&whole.to_string_lossy(), None)
    };
    let left_as = |path: &str| left.get(&real(&real_top.join(path))).copied();
    let gone = |path: &str| {
        let is_told = left_as(path) == Some(FileChange::Deleted);
        (!is_told).then(|| Changed::new(spelled(path), FileChange::Deleted))
    };
    let files = changes.iter().filter_map(|file| {
        let old_path = file.old_path.as_deref().filter(|old| !is_on_the_way(old));
        if is_on_the_way(&file.path) {
            return old_path.filter(|_| file.status == "renamed").and_then(gone);
        }
        let change = match file.status {
            "deleted" => return gone(&file.path),
            "added" | "copied" => FileChange::Added,
            "renamed" if old_path.is_none() => FileChange::Added,
            "renamed" => FileChange::Renamed,
            _ => FileChange::Modified,
        };
        if left_as(&file.path).is_some_and(|left| left != FileChange::Deleted) {
            // Git takes a file that a command removed and a like one that a
            // tool wrote for the same.
            return old_path.and_then(gone);
        }
        let old_path = old_path.filter(|_| change == FileChange::Renamed);
        if old_path.is_some_and(|old| left_as(old) == Some(FileChange::Deleted)) {
            return Some(Changed::new(spelled(&file.path), FileChange::Added));
        }
        Some(Changed {
            path: spelled(&file.path),
            old_path: old_path.map(spelled),
            change,
        })
    });
    files.collect()
}

/// Whether `path` is what Claude calls a file while it writes it, before it puts
/// it in its place: `<file>.tmp.<pid>.<12 hex digits>` (2.1.358), or the time in
/// ms at the end (older ones). A snapshot may have been taken just then.
fn is_on_the_way(path: &str) -> bool {
    let mut parts = path.rsplitn(4, '.');
    let (Some(last), Some(pid), Some("tmp"), Some(file)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let is_hex = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c);
    (12..=13).contains(&last.len())
        && last.bytes().all(is_hex)
        && !pid.is_empty()
        && pid.bytes().all(|c| c.is_ascii_digit())
        && !file.is_empty()
}

/// `path` without links, as far as it is there.
fn real(path: &Path) -> PathBuf {
    let mut rest: Vec<OsString> = Vec::new();
    let mut there = path;
    loop {
        // Of a link itself, its own place counts: it is what changed.
        let folder = there.parent().filter(|_| rest.is_empty());
        if let Some(name) = there.file_name().filter(|_| folder.is_some()) {
            rest.push(name.to_owned());
            there = folder.unwrap_or(there);
            continue;
        }
        if let Ok(mut real) = std::fs::canonicalize(there) {
            real.extend(rest.iter().rev());
            return real;
        }
        match (there.parent(), there.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                there = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}
