//! What a pull request changes (`pr.diff`), file by file: the diff its own
//! page shows, from where it left its target to its last commit.
//!
//! GitHub and GitLab list the files with their patches. Gitea has the whole
//! diff as one text. Azure DevOps lists the files and serves their contents,
//! so the patches are made here.
use super::{
    Service, azure::Azure, gitea::Gitea, github::GitHub, gitlab, gitlab::Gitlab, remote::Kind,
    remote::PrRef,
};
use crate::services::workspace::git;
use anyhow::{Result, anyhow, bail};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::Serialize;
use serde_json::{Value, json};

/// Files listed. GitHub lists no more itself.
const MAX_FILES: usize = 3000;
/// The most patch text in one answer, as JSON (see `git::PATCH_LIMIT`).
const MAX_PATCHES: usize = 4 * 1024 * 1024;
/// The most of one file's patch: more is not read on a page.
const MAX_PATCH: usize = 1024 * 1024;
/// The most of a whole diff read before it is taken apart.
const MAX_TEXT: usize = 32 * 1024 * 1024;
/// Azure DevOps: files whose two contents are read, and how large each may be.
const MAX_CONTENTS: usize = 100;
const MAX_CONTENT: usize = 1024 * 1024;

/// Why a file comes without its patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Missing {
    /// Too large for the provider or for one answer.
    Large,
    /// No lines changed: a binary or empty file, a new name or mode.
    NoText,
    /// The provider would not say, or there were too many files to ask about.
    Unread,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileDiff {
    pub path: String,
    /// Where it was before, when that differs.
    pub old_path: Option<String>,
    /// `A`, `M`, `D`, `R` or `C`, as git writes them.
    pub status: char,
    /// Null when unknown.
    pub added: Option<u64>,
    pub deleted: Option<u64>,
    /// The hunks alone, from the first `@@`.
    pub patch: Option<String>,
    pub missing: Option<Missing>,
}

/// The pull request as one provider answers, and the commit it is at.
struct At {
    head: String,
    node: Value,
}

struct Files {
    files: Vec<FileDiff>,
    truncated: bool,
}

/// `pr.diff {url, provider?}`.
pub(super) async fn diff(service: &Service, pr: &PrRef) -> Result<Value> {
    let mut at = commit(service, pr).await?;
    // The files are of whatever was pushed last, so the commit is read again
    // after them.
    for _ in 0..2 {
        let read = match pr.repo.kind {
            Kind::Github => github(&service.github, pr, &at).await?,
            Kind::Gitlab => gitlab(&service.gitlab, pr, &at).await?,
            Kind::Gitea => gitea(&service.gitea, pr).await?,
            Kind::AzureDevops => azure(&service.azure, pr, &at).await?,
        };
        let now = commit(service, pr).await?;
        if now.head == at.head {
            let Files {
                mut files,
                mut truncated,
            } = read;
            truncated |= files.len() > MAX_FILES;
            files.truncate(MAX_FILES);
            bound(&mut files);
            return Ok(
                json!({"head": at.head, "files": files, "truncated": truncated,
                "lineComments": true}),
            );
        }
        at = now;
    }
    bail!("the pull request was pushed to while its diff was read; try again")
}

async fn commit(service: &Service, pr: &PrRef) -> Result<At> {
    let (node, head) = match pr.repo.kind {
        Kind::Github => {
            let node = service.github.rest(&pr.repo.host, &pull(pr), &[]).await?;
            let head = node["head"]["sha"].as_str().map(str::to_owned);
            (node, head)
        }
        Kind::Gitlab => {
            let node = service.gitlab.node(pr).await?;
            let head = node["diff_refs"]["head_sha"]
                .as_str()
                .or_else(|| node["sha"].as_str())
                .map(str::to_owned);
            (node, head)
        }
        Kind::Gitea => {
            let node = service.gitea.node(pr).await?;
            let head = node["head"]["sha"].as_str().map(str::to_owned);
            (node, head)
        }
        Kind::AzureDevops => {
            let (last, head) = head_of_iteration(&service.azure, pr).await?;
            (last, head)
        }
    };
    let head = head
        .filter(|head| !head.is_empty())
        .ok_or_else(|| anyhow!("{} did not say which commit it is at", pr.repo.kind.label()))?;
    Ok(At { head, node })
}

/// The newest iteration of an Azure DevOps pull request, and its commit.
pub(super) async fn head_of_iteration(
    azure: &Azure,
    pr: &PrRef,
) -> Result<(Value, Option<String>)> {
    let mut iterations = azure.below(pr, "/iterations", &[]).await?;
    let last = iterations["value"]
        .as_array_mut()
        .and_then(Vec::pop)
        .unwrap_or_default();
    let head = last["sourceRefCommit"]["commitId"]
        .as_str()
        .map(str::to_owned);
    Ok((last, head))
}

/// Leaves out patches past what one answer may carry.
pub(super) fn bound(files: &mut [FileDiff]) {
    let mut left = MAX_PATCHES;
    for file in files {
        let size = file
            .patch
            .as_ref()
            .map_or(0, |patch| json!(patch).to_string().len());
        if size > MAX_PATCH || size > left {
            file.patch = None;
            file.missing = Some(Missing::Large);
        } else {
            left -= size;
        }
    }
}

fn text(node: &Value, key: &str) -> Option<String> {
    node[key]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

fn renamed(old: Option<String>, path: &str) -> Option<String> {
    old.filter(|old| old != path)
}

fn pull(pr: &PrRef) -> String {
    use super::remote::encode;
    format!(
        "/repos/{}/{}/pulls/{}",
        encode(&pr.repo.owner),
        encode(&pr.repo.name),
        pr.number
    )
}

async fn github(github: &GitHub, pr: &PrRef, at: &At) -> Result<Files> {
    const PAGE: usize = 100;
    let total = at.node["changed_files"].as_u64().unwrap_or(0) as usize;
    let pages = total.min(MAX_FILES).div_ceil(PAGE).max(1);
    let path = format!("{}/files", pull(pr));
    let read: Vec<Value> = stream::iter(1..=pages)
        .map(|page| {
            let path = &path;
            async move {
                let (size, page) = (PAGE.to_string(), page.to_string());
                let query = [("per_page", size.as_str()), ("page", page.as_str())];
                github.rest(&pr.repo.host, path, &query).await
            }
        })
        .buffered(4)
        .try_collect()
        .await?;
    let mut files = Vec::new();
    for page in &read {
        let Some(rows) = page.as_array() else {
            bail!("GitHub did not return a list");
        };
        files.extend(rows.iter().filter_map(github_file));
    }
    Ok(Files {
        truncated: total > files.len(),
        files,
    })
}

fn github_file(node: &Value) -> Option<FileDiff> {
    let path = text(node, "filename")?;
    let (added, deleted) = (node["additions"].as_u64(), node["deletions"].as_u64());
    let patch = text(node, "patch");
    // GitHub leaves out a patch without saying why, but it counts the lines.
    let missing = patch.is_none().then(|| {
        if added.unwrap_or(0) + deleted.unwrap_or(0) > 0 {
            Missing::Large
        } else {
            Missing::NoText
        }
    });
    Some(FileDiff {
        old_path: renamed(text(node, "previous_filename"), &path),
        path,
        status: match node["status"].as_str() {
            Some("added") => 'A',
            Some("removed") => 'D',
            Some("renamed") => 'R',
            Some("copied") => 'C',
            _ => 'M',
        },
        added,
        deleted,
        patch,
        missing,
    })
}

async fn gitlab(gitlab: &Gitlab, pr: &PrRef, at: &At) -> Result<Files> {
    let host = &pr.repo.host;
    let listed = gitlab
        .list(
            host,
            &gitlab::merge_request(pr, "/diffs"),
            &[],
            MAX_FILES / 100,
        )
        .await;
    let (rows, more) = match listed {
        Ok(listed) => listed,
        // Before GitLab 15.7 they were all in one answer.
        Err(error) => {
            let changes = gitlab
                .get(host, &gitlab::merge_request(pr, "/changes"), &[])
                .await;
            match changes {
                Ok(mut all) if all["changes"].is_array() => {
                    let Value::Array(rows) = all["changes"].take() else {
                        unreachable!("checked above");
                    };
                    (rows, all["overflow"] == true)
                }
                _ => return Err(error),
            }
        }
    };
    Ok(Files {
        files: rows.iter().filter_map(gitlab_file).collect(),
        // "1000+" when GitLab itself stopped counting.
        truncated: more
            || at.node["changes_count"]
                .as_str()
                .is_some_and(|count| count.ends_with('+')),
    })
}

fn gitlab_file(node: &Value) -> Option<FileDiff> {
    let old = text(node, "old_path");
    let path = text(node, "new_path").or_else(|| old.clone())?;
    let diff = node["diff"].as_str().unwrap_or_default();
    let patch = hunks(diff);
    let missing = patch.is_none().then(|| {
        if node["too_large"] == true || node["collapsed"] == true {
            Missing::Large
        } else if diff.is_empty() && !node["too_large"].is_boolean() {
            // An older GitLab leaves a diff out without a word.
            Missing::Unread
        } else {
            Missing::NoText
        }
    });
    let lines = match missing {
        None => patch.as_deref().map(count),
        Some(Missing::NoText) => Some((0, 0)),
        Some(_) => None,
    };
    let is = |key: &str| node[key] == true;
    Some(FileDiff {
        status: match () {
            () if is("new_file") => 'A',
            () if is("deleted_file") => 'D',
            () if is("renamed_file") => 'R',
            () => 'M',
        },
        old_path: renamed(old, &path),
        path,
        added: lines.map(|(added, _)| added),
        deleted: lines.map(|(_, deleted)| deleted),
        patch,
        missing,
    })
}

async fn gitea(gitea: &Gitea, pr: &PrRef) -> Result<Files> {
    let Some(diff) = gitea.diff(pr, MAX_TEXT).await? else {
        bail!("the diff of this pull request is too large to show here");
    };
    Ok(Files {
        files: parse(&String::from_utf8_lossy(&diff)),
        truncated: false,
    })
}

/// What an iteration changes, and whether there is more.
pub(super) async fn azure_changes(
    azure: &Azure,
    pr: &PrRef,
    iteration: u64,
) -> Result<(Vec<Value>, bool)> {
    let path = format!("/iterations/{iteration}/changes");
    let (mut rows, mut skip) = (Vec::new(), 0);
    let mut truncated = false;
    loop {
        let from = skip.to_string();
        let query = [("$top", "2000"), ("$skip", from.as_str())];
        let mut page = azure.below(pr, &path, &query).await?;
        let Value::Array(found) = page["changeEntries"].take() else {
            bail!("Azure DevOps did not return a list");
        };
        rows.extend(found);
        let next = page["nextSkip"].as_u64().unwrap_or(0);
        if next <= skip {
            break;
        }
        if rows.len() >= MAX_FILES {
            truncated = true;
            break;
        }
        skip = next;
    }
    Ok((rows, truncated))
}

async fn azure(azure: &Azure, pr: &PrRef, at: &At) -> Result<Files> {
    let iteration = at.node["id"]
        .as_u64()
        .ok_or_else(|| anyhow!("Azure DevOps did not say what was pushed"))?;
    let (rows, truncated) = azure_changes(azure, pr, iteration).await?;
    let changes: Vec<Change> = rows.iter().filter_map(change).collect();
    // Owned, or the future is not known to be `Send`.
    let ids: Vec<_> = changes
        .iter()
        .take(MAX_CONTENTS)
        .map(|change| (change.old.clone(), change.new.clone(), change.status))
        .collect();
    let contents: Vec<(Side, Side)> = stream::iter(ids)
        .map(|(old, new, status)| async move {
            tokio::join!(
                side(azure, pr, old, status != 'A'),
                side(azure, pr, new, status != 'D')
            )
        })
        .buffered(8)
        .collect()
        .await;
    let (contents, mut patches) = compare(contents).await?;
    let files = changes
        .into_iter()
        .enumerate()
        .map(|(index, change)| {
            let missing = match contents.get(index) {
                None | Some((Side::Unread, _) | (_, Side::Unread)) => Some(Missing::Unread),
                Some((Side::Large, _) | (_, Side::Large)) => Some(Missing::Large),
                Some(_) => None,
            };
            let patch = patches
                .iter()
                .position(|(name, _)| *name == index)
                .map(|at| patches.swap_remove(at).1);
            let patch = patch.filter(|_| missing.is_none());
            let lines = match (&patch, missing) {
                (Some(patch), _) => Some(count(patch)),
                (None, None) => Some((0, 0)),
                (None, Some(_)) => None,
            };
            FileDiff {
                path: change.path,
                old_path: change.old_path,
                status: change.status,
                added: lines.map(|(added, _)| added),
                deleted: lines.map(|(_, deleted)| deleted),
                missing: missing.or(patch.is_none().then_some(Missing::NoText)),
                patch,
            }
        })
        .collect();
    Ok(Files { files, truncated })
}

/// One entry of an iteration's changes; `old` and `new` are object ids.
struct Change {
    path: String,
    old_path: Option<String>,
    status: char,
    old: Option<String>,
    new: Option<String>,
}

fn change(node: &Value) -> Option<Change> {
    let item = &node["item"];
    let kinds: Vec<&str> = node["changeType"]
        .as_str()?
        .split(',')
        .map(str::trim)
        .collect();
    let is = |kind: &str| kinds.iter().any(|k| k.eq_ignore_ascii_case(kind));
    // `sourceRename` is the old name of a file listed under its new one.
    if item["isFolder"] == true || item["gitObjectType"] == "tree" || is("sourceRename") {
        return None;
    }
    let clean = |path: Option<String>| path.map(|p| p.trim_start_matches('/').to_owned());
    let old = clean(text(node, "originalPath").or_else(|| text(node, "sourceServerItem")));
    let path = clean(text(item, "path")).or_else(|| old.clone())?;
    let status = match () {
        () if is("add") || is("undelete") => 'A',
        () if is("delete") => 'D',
        () if is("rename") => 'R',
        () => 'M',
    };
    Some(Change {
        old_path: renamed(old, &path),
        path,
        status,
        old: text(item, "originalObjectId").filter(|_| status != 'A'),
        new: text(item, "objectId").filter(|_| status != 'D'),
    })
}

enum Side {
    /// Empty for the side a file is not on.
    Content(Vec<u8>),
    Large,
    Unread,
}

/// `there`: the file is on this side, so it has an id.
async fn side(azure: &Azure, pr: &PrRef, id: Option<String>, there: bool) -> Side {
    let Some(id) = id else {
        return match there {
            true => Side::Unread,
            false => Side::Content(Vec::new()),
        };
    };
    match azure.blob(&pr.repo, &id, MAX_CONTENT).await {
        Ok(Some(content)) => Side::Content(content),
        Ok(None) => Side::Large,
        Err(error) => {
            tracing::debug!(%error, "a file of a pull request was not read");
            Side::Unread
        }
    }
}

/// The patch of each pair of contents that differ, with its index.
async fn compare(contents: Vec<(Side, Side)>) -> Result<(Vec<(Side, Side)>, Vec<(usize, String)>)> {
    // Up to 200 MB: not on a thread that serves other calls.
    let (dir, contents) = tokio::task::spawn_blocking(move || {
        let dir = tempfile::tempdir()?;
        for name in ["a", "b"] {
            std::fs::create_dir(dir.path().join(name))?;
        }
        // Named by index: a path out of a pull request never becomes one here.
        for (index, pair) in contents.iter().enumerate() {
            if let (Side::Content(old), Side::Content(new)) = pair {
                let name = index.to_string();
                std::fs::write(dir.path().join("a").join(&name), old)?;
                std::fs::write(dir.path().join("b").join(&name), new)?;
            }
        }
        anyhow::Ok((dir, contents))
    })
    .await??;
    let patches = parse(&git::compare(dir.path()).await?)
        .into_iter()
        .filter_map(|file| Some((file.path.parse().ok()?, file.patch?)))
        .collect();
    Ok((contents, patches))
}

/// How many old and new lines the hunk `line` opens holds.
fn hunk(line: &str) -> Option<(u64, u64)> {
    let mut parts = line.strip_prefix("@@ -")?.split(' ');
    let size = |range: &str| match range.split_once(',') {
        Some((_, size)) => size.parse().ok(),
        None => Some(1),
    };
    let old = size(parts.next()?)?;
    let new = size(parts.next()?.strip_prefix('+')?)?;
    Some((old, new))
}

/// The part of a file's diff from its first hunk on.
fn hunks(diff: &str) -> Option<String> {
    let mut at = 0;
    for line in diff.split_inclusive('\n') {
        if hunk(line).is_some() {
            return Some(diff[at..].to_owned());
        }
        at += line.len();
    }
    None
}

/// Lines added and deleted. A patch holds nothing but hunks, so the first
/// character says what a line is.
fn count(patch: &str) -> (u64, u64) {
    let starting = |with: char| patch.lines().filter(|l| l.starts_with(with)).count() as u64;
    (starting('+'), starting('-'))
}

/// Takes a git diff of several files apart. Lines are counted against each
/// hunk's header, so a changed line that reads like a header is not one.
pub(super) fn parse(diff: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let (mut old, mut new) = (0u64, 0u64);
    for line in diff.split_inclusive('\n') {
        if old > 0 || new > 0 {
            let used = match line.as_bytes()[0] {
                b'-' => (1, 0),
                b'+' => (0, 1),
                b'\\' => (0, 0),
                _ => (1, 1),
            };
            old = old.saturating_sub(used.0);
            new = new.saturating_sub(used.1);
            push(&mut files, line);
            continue;
        }
        let bare = line.trim_end_matches(['\n', '\r']);
        if let Some(names) = bare.strip_prefix("diff --git ") {
            files.push(FileDiff {
                path: same_name(names).unwrap_or_default(),
                old_path: None,
                status: 'M',
                added: Some(0),
                deleted: Some(0),
                patch: None,
                missing: Some(Missing::NoText),
            });
            continue;
        }
        if let Some(sizes) = hunk(line) {
            (old, new) = sizes;
            push(&mut files, line);
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if file.patch.is_some() {
            // `\ No newline at end of file` after the last line of a hunk.
            if line.starts_with('\\') {
                push(&mut files, line);
            }
        } else if bare.starts_with("new file mode ") {
            file.status = 'A';
        } else if bare.starts_with("deleted file mode ") {
            file.status = 'D';
        } else if let Some(name) = bare.strip_prefix("rename from ") {
            (file.old_path, file.status) = (Some(unquote(name)), 'R');
        } else if let Some(name) = bare.strip_prefix("copy from ") {
            (file.old_path, file.status) = (Some(unquote(name)), 'C');
        } else if let Some(name) = bare
            .strip_prefix("rename to ")
            .or_else(|| bare.strip_prefix("copy to "))
        {
            file.path = unquote(name);
        } else if let Some(name) = bare
            .strip_prefix("--- ")
            .or_else(|| bare.strip_prefix("+++ "))
            // Git ends a name that has a space in it with a tab.
            .map(|name| unquote(name.trim_end_matches('\t')))
            // Not `/dev/null`. The new name comes last and stays.
            && let Some(name) = name.strip_prefix("a/").or_else(|| name.strip_prefix("b/"))
        {
            file.path = name.to_owned();
        }
    }
    files.retain(|file| !file.path.is_empty());
    for file in &mut files {
        if let Some(patch) = &file.patch {
            let (added, deleted) = count(patch);
            (file.added, file.deleted) = (Some(added), Some(deleted));
        }
    }
    files
}

fn push(files: &mut [FileDiff], line: &str) {
    if let Some(file) = files.last_mut() {
        file.missing = None;
        file.patch.get_or_insert_default().push_str(line);
    }
}

/// The name in `a/name b/name`: all there is for a file without a hunk that
/// was not renamed.
fn same_name(names: &str) -> Option<String> {
    let half = names.len().checked_sub(1)? / 2;
    let (first, second) = (names.get(..half)?, names.get(half + 1..)?);
    let (first, second) = (unquote(first), unquote(second));
    let name = first.strip_prefix("a/")?;
    (second.strip_prefix("b/")? == name).then(|| name.to_owned())
}

/// A name as git quotes it when it holds anything unusual: C escapes, bytes
/// in octal.
fn unquote(name: &str) -> String {
    let Some(inner) = name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) else {
        return name.to_owned();
    };
    let mut bytes = Vec::new();
    let mut rest = inner.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let octal = rest
            .get(..3)
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        if let Some(octal) = octal {
            bytes.push(octal);
            rest = &rest[3..];
        } else if let Some((&escaped, after)) = rest.split_first() {
            bytes.push(match escaped {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                b'a' => 7,
                b'b' => 8,
                b'v' => 11,
                b'f' => 12,
                other => other,
            });
            rest = after;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
