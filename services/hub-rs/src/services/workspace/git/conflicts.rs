//! What a merge, a rebase or a stash left for somebody to decide.
//!
//! Git takes staging a file for its resolution, and commits whatever it then
//! holds. So a conflict is told apart by what is in the file:
//!
//! - `markers`: it still has git's conflict markers;
//! - `undecided`: one side deleted it, or it is binary. Git left one of the
//!   versions there and nothing in the file says that it was chosen;
//! - `resolved`: text without a marker. Only staging it is left.
use super::*;

/// The largest file read for markers; a bigger one counts as having them.
const READ_MAX: u64 = 16 * 1024 * 1024;

/// The state of the unmerged file at `path`, whose status columns are given.
fn left(root: &Path, path: &str, staged: &str, unstaged: &str) -> &'static str {
    if !matches!((staged, unstaged), ("U", "U") | ("A", "A")) {
        return "undecided";
    }
    let file = root.join(path);
    if is_link(&file) {
        return "undecided";
    }
    match std::fs::metadata(&file) {
        Ok(meta) if meta.is_file() && meta.len() <= READ_MAX => {}
        Ok(meta) if meta.is_file() => return "markers",
        _ => return "undecided",
    }
    match std::fs::read(&file) {
        Ok(bytes) if bytes.iter().take(8000).any(|b| *b == 0) => "undecided",
        Ok(bytes) if has_markers(&bytes) => "markers",
        Ok(_) => "resolved",
        Err(_) => "undecided",
    }
}

/// Lines that open and close a conflict. A line of equals signs alone is also
/// how Markdown underlines a heading.
fn has_markers(text: &[u8]) -> bool {
    let line = |marker: &[u8]| {
        text.split(|b| *b == b'\n').any(|line| {
            line.strip_prefix(marker)
                .is_some_and(|rest| matches!(rest.first(), None | Some(b' ' | b'\r')))
        })
    };
    line(b"<<<<<<<") || line(b">>>>>>>")
}

fn unmerged(staged: &str, unstaged: &str) -> bool {
    staged == "U" || unstaged == "U" || matches!((staged, unstaged), ("A", "A") | ("D", "D"))
}

/// Say on each unmerged row of [`porcelain`] what is left of its conflict.
pub(super) fn mark(root: &Path, files: &mut [Value]) {
    for row in files {
        let text = |key: &str| row[key].as_str().unwrap_or("").to_owned();
        let (path, staged, unstaged) = (text("path"), text("staged"), text("unstaged"));
        if unmerged(&staged, &unstaged) {
            row["conflict"] = json!(left(root, &path, &staged, &unstaged));
        }
    }
}

async fn unmerged_files(root: &Path) -> Result<Vec<Value>> {
    let status = run(
        root,
        &args(&["status", "--porcelain", "-z", "--untracked-files=no"]),
    )
    .await?;
    if !status.ok {
        return Err(read_error(&status, "git status failed"));
    }
    let mut files = porcelain(&status.stdout);
    mark(root, &mut files);
    files.retain(|row| row["conflict"].is_string());
    Ok(files)
}

/// The files whose conflict nobody has resolved yet.
pub(super) async fn open(root: &Path) -> Result<Vec<String>> {
    Ok(unmerged_files(root)
        .await?
        .iter()
        .filter(|row| row["conflict"] != "resolved")
        .filter_map(|row| row["path"].as_str().map(str::to_owned))
        .collect())
}

/// `a.rs`, `a.rs and b.rs`, `a.rs, b.rs and 3 more`.
fn list(paths: &[String]) -> String {
    match paths {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, two, rest @ ..] => format!("{one}, {two} and {} more", rest.len()),
    }
}

/// An error when what a commit would take has a conflict in it.
pub(super) async fn refuse_staged(root: &Path) -> Result<()> {
    let unmerged: Vec<String> = unmerged_files(root)
        .await?
        .iter()
        .filter_map(|row| row["path"].as_str().map(str::to_owned))
        .collect();
    if !unmerged.is_empty() {
        bail!(
            "Merge conflicts need resolution before this git action can continue. Resolve and stage {}, then commit.",
            list(&unmerged)
        );
    }
    // Git's own check names the lines this commit adds that look like a
    // marker; its exit code also counts plain whitespace mistakes.
    let checked = run(
        root,
        &args(&["-c", "core.quotepath=false", "diff", "--cached", "--check"]),
    )
    .await?;
    let mut suspects: Vec<&str> = checked
        .stdout
        .lines()
        .filter_map(|line| line.strip_suffix(": leftover conflict marker"))
        .filter_map(|place| place.rsplit_once(':').map(|(path, _)| path))
        .collect();
    suspects.dedup();
    let mut marked = Vec::new();
    for path in suspects {
        let staged = run(root, &args(&["cat-file", "blob", &format!(":0:{path}")])).await?;
        if staged.ok && has_markers(staged.stdout.as_bytes()) {
            marked.push(path.to_owned());
        }
    }
    if marked.is_empty() {
        return Ok(());
    }
    bail!(
        "Conflict markers are still in {}. Resolve and stage {} again, then commit.",
        list(&marked),
        if marked.len() == 1 { "it" } else { "them" }
    )
}
