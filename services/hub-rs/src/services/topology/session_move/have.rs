//! What the target already has, so that the source sends only the rest.
use super::{Result, git::Git, names::is_object_id, scan::Repo};
use std::{collections::BTreeSet, path::Path};

/// The most commit ids [`have`] answers.
pub const HAVE_MAX: usize = 2000;
const TIPS_MAX: usize = 600;
const RECENT_MAX: usize = 1200;

/// Commits `folder`'s repository has. The tips of its branches alone would
/// not do: where this copy is ahead, the other knows none of them. So these
/// go further back the older they get, down to the first commit.
pub async fn have(folder: &Path) -> Result<Vec<String>> {
    let repo = Repo::open(folder).await?;
    let git = &repo.git;
    let mut ids = BTreeSet::new();
    let format = "--format=%(objectname) %(objecttype) %(*objectname) %(*objecttype)";
    let count = format!("--count={TIPS_MAX}");
    let args = ["for-each-ref", "--sort=-creatordate", &count, format];
    for line in git.text(&args, None).await?.lines() {
        let words: Vec<_> = line.split(' ').collect();
        ids.extend(
            words
                .chunks(2)
                .filter(|pair| pair.get(1) == Some(&"commit"))
                .map(|pair| pair[0].to_owned()),
        );
    }
    if repo.head().await?.is_none() {
        return Ok(ids.into_iter().collect());
    }
    let count = format!("--max-count={RECENT_MAX}");
    let recent = git
        .text(&["rev-list", &count, "HEAD", "--all"], None)
        .await?;
    ids.extend(recent.lines().map(str::to_owned));
    let line = git
        .text(&["rev-list", "--first-parent", "HEAD"], None)
        .await?;
    let line: Vec<_> = line.lines().collect();
    let mut at = 0;
    while at < line.len() {
        ids.insert(line[at].to_owned());
        at += 1 + at / 8;
    }
    ids.extend(line.last().map(|first| (*first).to_owned()));
    Ok(ids.into_iter().take(HAVE_MAX).collect())
}

/// Those of `ids` that are commits in `folder`'s repository. The ids come from
/// another machine: what is not one is dropped, and what is more than
/// what [`have`] would answer.
pub async fn known(folder: &Path, ids: &[String]) -> Result<Vec<String>> {
    let repo = Repo::open(folder).await?;
    commits(&repo.git, &repo.format, bounded(ids)).await
}

pub(super) fn bounded(ids: &[String]) -> &[String] {
    &ids[..ids.len().min(HAVE_MAX)]
}

pub(super) async fn commits(git: &Git, format: &str, ids: &[String]) -> Result<Vec<String>> {
    let asked: Vec<_> = ids
        .iter()
        .filter(|id| is_object_id(id, format))
        .map(String::as_str)
        .collect();
    if asked.is_empty() {
        return Ok(Vec::new());
    }
    let input = asked.join("\n") + "\n";
    let answer = git
        .text(&["cat-file", "--batch-check"], Some(input.as_bytes()))
        .await?;
    Ok(answer
        .lines()
        .filter_map(|line| line.split_once(" commit "))
        .map(|(id, _)| id.to_owned())
        .collect())
}
