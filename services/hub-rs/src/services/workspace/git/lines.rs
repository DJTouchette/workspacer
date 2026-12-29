//! `git.applyLines`: stage, unstage or discard some lines of one file.
//!
//! The client says which diff the user saw and which of its lines they
//! picked, never what to write. The diff is read again here; if it is still
//! the same text, the new contents are put together from the file's own bytes
//! and those lines, each checked against the bytes at its place. `git apply`
//! would do that part too, but it looks for a hunk elsewhere when it does not
//! fit, and converts line endings its own way. Git still writes the index,
//! from a patch that holds the whole file, so a change made to the index in
//! the meantime is refused under git's own lock.
use super::{
    PATCH_LIMIT, args, diff_args, exclusive, is_link, literal, operand, patch_end, repository, run,
    run_bytes,
    undo::{self, State},
    unstaged,
};
use crate::runtime::params::lenient;
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};
use workspacer_kernel::ProjectPath;

const CHANGED: &str =
    "The file changed since this diff was read. Load the diff again and pick the lines there.";

/// `git.applyLines { cwd, path, oldPath?, action, diff, lines }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ApplyLines {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    path: Option<String>,
    /// As `git.diff` was given it, for a staged rename.
    #[serde(deserialize_with = "lenient")]
    old_path: Option<String>,
    /// `stage`, `unstage` or `discard`.
    #[serde(deserialize_with = "lenient")]
    action: Option<String>,
    /// The `diff` that `git.diff` answered.
    #[serde(deserialize_with = "lenient")]
    diff: Option<String>,
    /// Which lines of that text, counted from 0.
    #[serde(deserialize_with = "lenient")]
    lines: Option<Vec<usize>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Stage,
    Unstage,
    Discard,
}

pub(super) async fn apply(params: ApplyLines) -> Result<Value> {
    let action = match params.action.as_deref() {
        Some("stage") => Action::Stage,
        Some("unstage") => Action::Unstage,
        Some("discard") => Action::Discard,
        _ => bail!("action must be stage, unstage or discard"),
    };
    let Some(lines) = params.lines else {
        bail!("lines must be a list of line numbers of the diff");
    };
    if lines.is_empty() {
        bail!("Pick at least one added or removed line.");
    }
    let (_, root) = repository(&params.cwd).await?;
    let _alone = exclusive(&root).await;
    let path = params.path.as_deref().unwrap_or("");
    if path.is_empty() {
        bail!("applying lines requires a file path");
    }
    let target = operand(&root, path)?;
    let file = root.join(&target);
    // Unstaging reads and writes the index alone.
    if action != Action::Unstage && is_link(&file) {
        bail!("A link can only be staged or discarded as a whole.");
    }
    if action != Action::Unstage && file.is_dir() {
        bail!("Lines are picked in one file, not in a folder.");
    }
    refuse_filters(&root, &target).await?;
    let entry = index_entry(&root, &target).await?;
    let untracked = action != Action::Unstage && entry == Entry::None;
    if untracked && unstaged(&root, &target).await? != Some('?') {
        bail!("{target} has no changes, or git ignores it.");
    }

    let seen = params.diff.as_deref().unwrap_or("");
    let diff = |extra: &[&str]| {
        diff_args(
            &root,
            path,
            params.old_path.as_deref(),
            action == Action::Unstage,
            untracked,
            extra,
        )
    };
    // As the user saw it, and with what git's own reading of it adds.
    let (plain, exact) = (diff(&[])?, diff(&["--full-index", "--no-textconv"])?);
    let (shown, exact) =
        tokio::try_join!(run_bytes(&root, &plain, b""), run_bytes(&root, &exact, b""))?;
    let shown_text = String::from_utf8_lossy(&shown);
    if shown_text != seen {
        // `git.diff` cuts a patch only when it is too long to send.
        let cut = patch_end(&shown_text, PATCH_LIMIT);
        if cut.is_some_and(|end| shown_text[..end] == *seen) {
            bail!("This diff is too long to pick lines from. Stage or discard the whole file.");
        }
        bail!(CHANGED);
    }
    if !same_lines(&shown, &exact) {
        bail!(
            "This diff is not the file's own text: a text converter is set for it, or it is being written right now. Its lines cannot be staged or discarded."
        );
    }
    let change = parse(&exact)?;
    let picked: BTreeSet<usize> = lines.into_iter().collect();
    let rows: BTreeSet<usize> = change.hunks.iter().flat_map(Hunk::changed).collect();
    if let Some(stray) = picked.iter().find(|line| !rows.contains(line)) {
        bail!("line {stray} of the diff is not an added or removed line");
    }
    let everything = picked == rows;
    if change.renamed && action != Action::Unstage {
        bail!("A renamed file can only be staged or discarded as a whole.");
    }

    match action {
        Action::Stage | Action::Unstage => {
            let reverse = action == Action::Unstage;
            let (from, to) = if reverse {
                (&change.new, &change.old)
            } else {
                (&change.old, &change.new)
            };
            let base = match from {
                Some(side) => undo::blob(&root, &side.id).await?,
                None => Vec::new(),
            };
            let result = assemble(&base, &change.hunks, &picked, reverse, Endings::Kept)?;
            let mut mode = to.as_ref().map_or("100644", |side| side.mode.as_str());
            if untracked && !tracks_modes(&root).await? {
                mode = "100644";
            }
            let kind = match (from, to) {
                (None, _) => Kind::Added(mode),
                // All of it picked: the file goes, not only its lines.
                (Some(side), None) if everything => Kind::Deleted(&side.mode),
                _ => Kind::Modified,
            };
            let patch = whole_file_patch(&target, kind, &base, &result);
            write_index(&root, &patch).await?;
            Ok(json!({"ok":true}))
        }
        Action::Discard => {
            let Some(new) = &change.new else {
                bail!("The file was deleted. Discard the whole file to bring it back.");
            };
            let before = State::read(&file)?;
            let State::File { bytes, permissions } = &before else {
                bail!(CHANGED);
            };
            // Also checks that these are the bytes the diff is of.
            let endings = endings(&root, bytes, &new.id).await?;
            let after = if untracked && everything {
                State::Absent
            } else {
                let result = assemble(bytes, &change.hunks, &picked, true, endings)?;
                if endings == Endings::Crlf {
                    // Git must read back exactly the lines meant here.
                    let clean = without_cr(bytes);
                    let clean = assemble(&clean, &change.hunks, &picked, true, Endings::Kept)?;
                    let name = target.replace(std::path::MAIN_SEPARATOR, "/");
                    let as_file = [&*format!("--path={name}"), "--stdin"].map(str::to_owned);
                    let as_file = as_file.each_ref().map(String::as_str);
                    let (read, meant) = tokio::try_join!(
                        undo::hash(&root, &as_file, &result),
                        undo::hash(&root, &["--stdin"], &clean)
                    )?;
                    if read != meant {
                        bail!(CONVERTED);
                    }
                }
                State::File {
                    bytes: result,
                    permissions: permissions.clone(),
                }
            };
            let expected = before.print();
            // Kept before anything is written: no undo, no discard.
            let before = undo::store(&root, before).await?;
            let undo = undo::remember(&root, &target, before, &after);
            if !undo::replace(&file, &expected, &after)? {
                bail!(CHANGED);
            }
            Ok(json!({"ok":true,"undo":undo}))
        }
    }
}

/// Whether two diffs have the same lines, but for how they abbreviate the
/// blobs' names.
fn same_lines(a: &[u8], b: &[u8]) -> bool {
    let index = |line: &[u8]| line.starts_with(b"index ");
    let lines = |diff: &'_ [u8]| {
        diff.split(|b| *b == b'\n')
            .map(<[u8]>::to_vec)
            .collect::<Vec<_>>()
    };
    let (a, b) = (lines(a), lines(b));
    a.len() == b.len() && (a.iter().zip(&b)).all(|(a, b)| a == b || (index(a) && index(b)))
}

/// A filter's output is not the file: a line put into a Git LFS pointer would
/// break it, and a filter may answer something else each time.
async fn refuse_filters(root: &Path, target: &str) -> Result<()> {
    let name = target.replace(std::path::MAIN_SEPARATOR, "/");
    let argv = args(&[
        "check-attr",
        "-z",
        "filter",
        "working-tree-encoding",
        "--",
        &name,
    ]);
    let answer = run_bytes(root, &argv, b"").await?;
    // path, attribute, value, and so on.
    let answer: Vec<_> = answer.split(|b| *b == 0).collect();
    for entry in answer.as_chunks::<3>().0 {
        if !matches!(entry[2], b"unspecified" | b"unset") {
            bail!(
                "Git stores this file in another form than it has here ({}={}), so it can only be staged or discarded as a whole.",
                String::from_utf8_lossy(entry[1]),
                String::from_utf8_lossy(entry[2])
            );
        }
    }
    Ok(())
}

#[derive(PartialEq)]
enum Entry {
    None,
    File,
}

async fn index_entry(root: &Path, target: &str) -> Result<Entry> {
    let argv = args(&["ls-files", "--stage", "-z", "--", &literal(target)]);
    let answer = run_bytes(root, &argv, b"").await?;
    // "mode id stage\tpath"
    let entry = answer.split(|b| *b == 0).next().unwrap_or(b"");
    let entry = String::from_utf8_lossy(entry);
    let Some((facts, name)) = entry.split_once('\t') else {
        return Ok(Entry::None);
    };
    if name != target.replace(std::path::MAIN_SEPARATOR, "/") {
        bail!("Lines are picked in one file, not in a folder.");
    }
    let facts: Vec<_> = facts.split(' ').collect();
    if facts.last() != Some(&"0") {
        bail!("The file has a conflict. Resolve it first, then stage the whole file.");
    }
    Ok(Entry::File)
}

/// `core.fileMode`: off, git takes a new file for a plain one whatever the
/// file system says.
async fn tracks_modes(root: &Path) -> Result<bool> {
    let argv = args(&["config", "--type=bool", "--get", "core.fileMode"]);
    Ok(run(root, &argv).await?.stdout.trim() != "false")
}

struct Side {
    mode: String,
    id: String,
}

/// One file's diff. `old` or `new` is None where the file does not exist.
struct Change {
    old: Option<Side>,
    new: Option<Side>,
    renamed: bool,
    hunks: Vec<Hunk>,
}

struct Hunk {
    /// Lines before it, on each side.
    old: usize,
    new: usize,
    rows: Vec<Row>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Context,
    Removed,
    Added,
}

struct Row {
    /// Its line of the diff's text.
    at: usize,
    mark: Mark,
    /// With its newline, unless the file has none there.
    text: Vec<u8>,
}

impl Hunk {
    fn changed(&self) -> impl Iterator<Item = usize> {
        let changed = |row: &&Row| row.mark != Mark::Context;
        self.rows.iter().filter(changed).map(|row| row.at)
    }
}

fn parse(diff: &[u8]) -> Result<Change> {
    const UNREADABLE: &str = "This diff cannot be read line by line.";
    let lines: Vec<&[u8]> = diff.split(|b| *b == b'\n').collect();
    if lines.iter().any(|line| line.starts_with(b"* Unmerged"))
        || lines[0].starts_with(b"diff --cc ")
    {
        bail!("The file has a conflict. Resolve it first, then stage the whole file.");
    }
    let mut change = Change {
        old: None,
        new: None,
        renamed: false,
        hunks: Vec::new(),
    };
    if !lines[0].starts_with(b"diff --git ") {
        bail!(UNREADABLE);
    }
    let (mut ids, mut both) = (None, None);
    let (mut old, mut new) = (None, None);
    let (mut added, mut deleted) = (false, false);
    let mut at = 1;
    while at < lines.len()
        && !lines[at].starts_with(b"@@ ")
        && !lines[at].starts_with(b"diff --git ")
    {
        let line = String::from_utf8_lossy(lines[at]).into_owned();
        at += 1;
        if let Some(rest) = line.strip_prefix("index ") {
            let (pair, mode) = rest.split_once(' ').unwrap_or((rest, ""));
            ids = pair
                .split_once("..")
                .map(|(a, b)| (a.to_owned(), b.to_owned()));
            both = Some(mode.to_owned()).filter(|mode| !mode.is_empty());
        } else if let Some(mode) = line.strip_prefix("old mode ") {
            old = Some(mode.to_owned());
        } else if let Some(mode) = line.strip_prefix("new mode ") {
            new = Some(mode.to_owned());
        } else if let Some(mode) = line.strip_prefix("new file mode ") {
            (new, added) = (Some(mode.to_owned()), true);
        } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
            (old, deleted) = (Some(mode.to_owned()), true);
        } else if line.starts_with("rename ") || line.starts_with("copy ") {
            change.renamed = true;
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary") {
            bail!("A binary file can only be staged or discarded as a whole.");
        }
    }
    if let Some((from, to)) = ids {
        let side = |mode: Option<String>, id| {
            let mode = mode.or_else(|| both.clone())?;
            Some(Side { mode, id })
        };
        change.old = if added { None } else { side(old, from) };
        change.new = if deleted { None } else { side(new, to) };
        // A side whose mode was not said would pass for a missing file.
        if change.old.is_none() != added || change.new.is_none() != deleted {
            bail!(UNREADABLE);
        }
    }
    for side in [&change.old, &change.new].into_iter().flatten() {
        match side.mode.as_str() {
            "100644" | "100755" => {}
            "120000" => bail!("A link can only be staged or discarded as a whole."),
            "160000" => bail!("A submodule can only be staged or discarded as a whole."),
            _ => bail!(UNREADABLE),
        }
    }
    while at < lines.len() && !(at + 1 == lines.len() && lines[at].is_empty()) {
        if lines[at].starts_with(b"diff --git ") {
            // Git shows a file that became a link as one gone and one new.
            bail!("The file changed its kind, so it can only be staged or discarded as a whole.");
        }
        let Some(([old, mut old_left], [new, mut new_left])) = hunk_header(lines[at]) else {
            bail!(UNREADABLE);
        };
        at += 1;
        let mut rows: Vec<Row> = Vec::new();
        while at < lines.len() {
            let line = lines[at];
            if line.first() == Some(&b'\\') {
                // The line before it ends the file, without a newline.
                let Some(row) = rows.last_mut() else {
                    bail!(UNREADABLE);
                };
                row.text.pop();
                at += 1;
                continue;
            }
            if old_left == 0 && new_left == 0 {
                break;
            }
            let (mark, text) = match line.split_first() {
                Some((b'-', text)) => (Mark::Removed, text),
                Some((b'+', text)) => (Mark::Added, text),
                Some((b' ', text)) => (Mark::Context, text),
                // `diff.suppressBlankEmpty`
                None => (Mark::Context, line),
                _ => bail!(UNREADABLE),
            };
            for (left, other) in [(&mut old_left, Mark::Added), (&mut new_left, Mark::Removed)] {
                if mark != other {
                    *left = left.checked_sub(1).ok_or_else(|| anyhow!(UNREADABLE))?;
                }
            }
            if std::str::from_utf8(text).is_err() {
                bail!(
                    "The file is not UTF-8 text, so it can only be staged or discarded as a whole."
                );
            }
            let text = [text, b"\n"].concat();
            rows.push(Row { at, mark, text });
            at += 1;
        }
        if old_left != 0 || new_left != 0 {
            bail!(UNREADABLE);
        }
        change.hunks.push(Hunk { old, new, rows });
    }
    Ok(change)
}

/// `@@ -3,2 +4 @@…` as (lines before it, lines in it) for each side.
fn hunk_header(line: &[u8]) -> Option<([usize; 2], [usize; 2])> {
    // What follows is a line of the file, cut anywhere.
    let line = String::from_utf8_lossy(line.strip_prefix(b"@@ -")?);
    let (old, new) = line.split_once(" @@")?.0.split_once(" +")?;
    let side = |text: &str| {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        let (start, count): (usize, usize) = (start.parse().ok()?, count.parse().ok()?);
        // With no lines on this side, `start` is the line it comes after.
        let before = if count == 0 {
            start
        } else {
            start.checked_sub(1)?
        };
        Some([before, count])
    };
    Some((side(old)?, side(new)?))
}

/// How the bytes to change end their lines, against the diff's.
#[derive(Clone, Copy, PartialEq)]
enum Endings {
    Kept,
    /// CR LF here, LF in the diff (`core.autocrlf`, `eol=crlf`).
    Crlf,
}

const CONVERTED: &str = "Git stores this file in another form than it has here, so it can only be staged or discarded as a whole.";

/// How the work tree's `bytes` relate to `id`, the new side of the diff.
async fn endings(root: &Path, bytes: &[u8], id: &str) -> Result<Endings> {
    if undo::hash(root, &["--stdin"], bytes).await? == id {
        return Ok(Endings::Kept);
    }
    let bare = |(at, byte): (usize, &u8)| *byte == b'\n' && (at == 0 || bytes[at - 1] != b'\r');
    if undo::hash(root, &["--stdin"], &without_cr(bytes)).await? != id {
        // Written again just now, or `ident` and the like.
        bail!("{CHANGED} If this comes back: {CONVERTED}");
    }
    if bytes.iter().enumerate().any(bare) {
        bail!(
            "The file mixes line endings that git converts, so it can only be staged or discarded as a whole."
        );
    }
    Ok(Endings::Crlf)
}

fn without_cr(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (at, byte) in bytes.iter().enumerate() {
        if *byte != b'\r' || bytes.get(at + 1) != Some(&b'\n') {
            out.push(*byte);
        }
    }
    out
}

/// `base` with the picked lines of its diff done (`reverse`: undone). `base`
/// is the diff's old side (`reverse`: its new one), byte for byte but for
/// `endings`; every line the diff shows of it is checked.
fn assemble(
    base: &[u8],
    hunks: &[Hunk],
    picked: &BTreeSet<usize>,
    reverse: bool,
    endings: Endings,
) -> Result<Vec<u8>> {
    let base: Vec<&[u8]> = base.split_inclusive(|b| *b == b'\n').collect();
    let mut out = Vec::new();
    let mut at = 0;
    // The side `base` has.
    let own = if reverse { Mark::Added } else { Mark::Removed };
    for hunk in hunks {
        let start = if reverse { hunk.new } else { hunk.old };
        if start < at || start > base.len() {
            bail!(CHANGED);
        }
        for line in &base[at..start] {
            push(&mut out, line)?;
        }
        at = start;
        let mut rows = hunk.rows.iter().peekable();
        while let Some(row) = rows.peek() {
            if row.mark == Mark::Context {
                push(&mut out, line_at(&base, at, &row.text, endings)?)?;
                at += 1;
                rows.next();
                continue;
            }
            // A run of removed and added lines. Its picked lines of the other
            // side each take the place of one that goes, so `-a -b +A +B`
            // with only `a` and `A` picked is `A b`, not `b A`.
            let mut stay: Vec<(&[u8], bool)> = Vec::new();
            let mut come = Vec::new();
            while let Some(row) = rows.next_if(|row| row.mark != Mark::Context) {
                let chosen = picked.contains(&row.at);
                if row.mark == own {
                    stay.push((line_at(&base, at, &row.text, endings)?, !chosen));
                    at += 1;
                } else if chosen {
                    come.push(ending(&row.text, endings));
                }
            }
            let mut come = come.into_iter();
            let mut leaving = stay.iter().filter(|(_, stays)| !stays).count();
            // With none going, they stand where the diff shows them: after
            // the removed lines, or before the added ones.
            if leaving == 0 && reverse {
                for line in come.by_ref() {
                    push(&mut out, &line)?;
                }
            }
            for (line, stays) in stay {
                if stays {
                    push(&mut out, line)?;
                    continue;
                }
                leaving -= 1;
                let count = if leaving == 0 { usize::MAX } else { 1 };
                for line in come.by_ref().take(count) {
                    push(&mut out, &line)?;
                }
            }
            for line in come {
                push(&mut out, &line)?;
            }
        }
    }
    for line in &base[at..] {
        push(&mut out, line)?;
    }
    Ok(out)
}

/// Line `at` of `base`, which the diff says is `text`.
fn line_at<'a>(base: &[&'a [u8]], at: usize, text: &[u8], endings: Endings) -> Result<&'a [u8]> {
    match base.get(at) {
        Some(line) if endings == Endings::Kept && *line == text => Ok(line),
        Some(line) if endings == Endings::Crlf && without_cr(line) == without_cr(text) => Ok(line),
        _ => bail!(CHANGED),
    }
}

/// A line of the diff as the file ends its lines.
fn ending(text: &[u8], endings: Endings) -> Vec<u8> {
    match text.strip_suffix(b"\n") {
        Some(line) if endings == Endings::Crlf && !line.ends_with(b"\r") => {
            [line, b"\r\n"].concat()
        }
        _ => text.to_vec(),
    }
}

fn push(out: &mut Vec<u8>, line: &[u8]) -> Result<()> {
    if out.last().is_some_and(|last| *last != b'\n') {
        bail!(
            "The file's last line has no newline, so nothing can follow it. Pick that line's change too."
        );
    }
    out.extend_from_slice(line);
    Ok(())
}

/// Git takes the index's lock and checks the patch under it.
async fn write_index(root: &Path, patch: &[u8]) -> Result<()> {
    let argv = args(&[
        "-c",
        "apply.ignoreWhitespace=no",
        "apply",
        "--cached",
        "--whitespace=nowarn",
        "-",
    ]);
    match run_bytes(root, &argv, patch).await {
        Err(error) => {
            let text = error.to_string();
            let moved = [
                "does not apply",
                "already exists in index",
                "does not exist in index",
            ];
            if moved.iter().any(|said| text.contains(said)) {
                bail!(CHANGED);
            }
            Err(error)
        }
        Ok(_) => Ok(()),
    }
}

enum Kind<'a> {
    Added(&'a str),
    Deleted(&'a str),
    Modified,
}

/// A patch that takes all of `from` away and puts `to` there. With no context
/// it fits a file that is exactly `from` and no other.
fn whole_file_patch(path: &str, kind: Kind, from: &[u8], to: &[u8]) -> Vec<u8> {
    let path = path.replace(std::path::MAIN_SEPARATOR, "/");
    let (a, b) = (quoted("a/", &path), quoted("b/", &path));
    let (mut a_side, mut b_side) = (a.as_str(), b.as_str());
    let mut patch = format!("diff --git {a} {b}\n");
    match kind {
        Kind::Added(mode) => {
            patch += &format!("new file mode {mode}\n");
            a_side = "/dev/null";
        }
        Kind::Deleted(mode) => {
            patch += &format!("deleted file mode {mode}\n");
            b_side = "/dev/null";
        }
        Kind::Modified => {}
    }
    let lines = |bytes: &[u8]| bytes.split_inclusive(|b| *b == b'\n').count();
    let range = |count: usize| format!("{},{count}", count.min(1));
    patch += &format!(
        "--- {a_side}\n+++ {b_side}\n@@ -{} +{} @@\n",
        range(lines(from)),
        range(lines(to))
    );
    let mut patch = patch.into_bytes();
    for (mark, side) in [(b'-', from), (b'+', to)] {
        for line in side.split_inclusive(|b| *b == b'\n') {
            patch.push(mark);
            patch.extend_from_slice(line);
            if !line.ends_with(b"\n") {
                patch.extend_from_slice(b"\n\\ No newline at end of file\n");
            }
        }
    }
    patch
}

/// A name as git reads it whatever is in it.
fn quoted(prefix: &str, path: &str) -> String {
    let mut out = format!("\"{prefix}");
    for byte in path.bytes() {
        match byte {
            b'"' | b'\\' => out.extend(['\\', byte as char]),
            0x20..0x7f => out.push(byte as char),
            _ => out += &format!("\\{byte:03o}"),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What picking the lines that read `picked` makes of the diff's old side
    /// (`reverse`: of its new one).
    fn pick(diff: &str, base: &str, picked: &[&str], reverse: bool) -> Result<String> {
        let text = format!("diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n{diff}");
        let change = parse(text.as_bytes())?;
        let lines: Vec<_> = text.split('\n').collect();
        let rows = change.hunks.iter().flat_map(Hunk::changed);
        let picked = rows.filter(|at| picked.contains(&lines[*at])).collect();
        let bytes = assemble(
            base.as_bytes(),
            &change.hunks,
            &picked,
            reverse,
            Endings::Kept,
        )?;
        Ok(String::from_utf8(bytes)?)
    }

    #[test]
    fn a_picked_line_takes_the_place_of_the_one_picked_with_it() {
        let diff = "@@ -1,4 +1,4 @@\n top\n-a\n-b\n+A\n+B\n end\n";
        let (old, new) = ("top\na\nb\nend\n", "top\nA\nB\nend\n");
        for (picked, forward, back) in [
            (&["-a", "+A"][..], "top\nA\nb\nend\n", "top\na\nB\nend\n"),
            (&["-b", "+B"], "top\na\nB\nend\n", "top\nA\nb\nend\n"),
            (&["-a"], "top\nb\nend\n", "top\na\nA\nB\nend\n"),
            (&["+B"], "top\na\nb\nB\nend\n", "top\nA\nend\n"),
            (&["-a", "-b", "+A", "+B"], new, old),
            (&[], old, new),
        ] {
            assert_eq!(
                pick(diff, old, picked, false).unwrap(),
                forward,
                "{picked:?}"
            );
            assert_eq!(pick(diff, new, picked, true).unwrap(), back, "{picked:?}");
        }
        assert!(pick(diff, "top\na\nx\nend\n", &["-a"], false).is_err());
        assert!(pick(diff, "new\ntop\na\nb\nend\n", &["-a"], false).is_err());
    }

    #[test]
    fn hunks_without_context_know_their_place() {
        let diff = "@@ -0,0 +1 @@\n+first\n@@ -2 +2,0 @@ fn x\n-two\n@@ -3,0 +4,1 @@\n+last\n";
        let (old, new) = ("one\ntwo\nthree\n", "first\none\nthree\nlast\n");
        let all = ["+first", "-two", "+last"];
        assert_eq!(pick(diff, old, &all, false).unwrap(), new);
        assert_eq!(pick(diff, new, &all, true).unwrap(), old);
        assert_eq!(
            pick(diff, old, &["+last"], false).unwrap(),
            "one\ntwo\nthree\nlast\n"
        );
        assert_eq!(
            pick(diff, new, &["-two"], true).unwrap(),
            "first\none\ntwo\nthree\nlast\n"
        );
    }

    #[test]
    fn a_line_without_a_newline_is_never_run_into_the_next() {
        let diff = "@@ -1 +1,2 @@\n-end\n\\ No newline at end of file\n+end\n+more\n";
        assert_eq!(
            pick(diff, "end", &["-end", "+end"], false).unwrap(),
            "end\n"
        );
        assert_eq!(
            pick(diff, "end\nmore\n", &["+more"], true).unwrap(),
            "end\n"
        );
        let error = pick(diff, "end", &["+more"], false).unwrap_err();
        assert!(error.to_string().contains("no newline"), "{error}");
    }

    #[test]
    fn diffs_that_are_not_one_files_text_are_refused() {
        for (diff, why) in [
            ("", "cannot be read"),
            ("* Unmerged path x\n", "conflict"),
            ("diff --cc x\nindex 1,2..0\n", "conflict"),
            (
                "diff --git a/x b/x\nindex 1..2 160000\n@@ -1 +1 @@\n-a\n+b\n",
                "submodule",
            ),
            (
                "diff --git a/x b/x\ndeleted file mode 100644\nindex 1..0\n@@ -1 +0,0 @@\n-a\ndiff --git a/x b/x\n",
                "changed its kind",
            ),
            (
                "diff --git a/x b/x\nindex 1..2 100644\n@@ -1,2 +1 @@\n-a\n+b\n",
                "cannot be read",
            ),
        ] {
            let error = parse(diff.as_bytes()).err().expect(diff).to_string();
            assert!(error.contains(why), "{diff}: {error}");
        }
    }

    /// The index changed after it was read: only the exact file is replaced.
    #[tokio::test]
    async fn the_index_is_written_only_over_what_was_read() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let git = async |argv: &[&str]| run_bytes(root, &args(argv), b"").await.unwrap();
        git(&["init", "--quiet"]).await;
        std::fs::write(root.join("x"), "a\nb\n").unwrap();
        git(&["add", "x"]).await;
        for (kind, from, to) in [
            (Kind::Modified, "a\n", "A\n"),
            (Kind::Modified, "b\n", "B\n"),
            (Kind::Modified, "a\nb", "A\nb"),
            (Kind::Added("100644"), "", "new\n"),
            (Kind::Deleted("100644"), "a\n", ""),
        ] {
            let patch = whole_file_patch("x", kind, from.as_bytes(), to.as_bytes());
            let error = write_index(root, &patch).await.unwrap_err().to_string();
            assert_eq!(error, CHANGED, "{from:?}");
            assert_eq!(git(&["cat-file", "blob", ":x"]).await, b"a\nb\n");
        }
        let patch = whole_file_patch("x", Kind::Modified, b"a\nb\n", b"A\nb\n");
        write_index(root, &patch).await.unwrap();
        assert_eq!(git(&["cat-file", "blob", ":x"]).await, b"A\nb\n");
    }

    #[test]
    fn names_are_quoted_for_a_patch() {
        assert_eq!(quoted("a/", "x \"é\n"), r#""a/x \"\303\251\012""#);
    }
}
