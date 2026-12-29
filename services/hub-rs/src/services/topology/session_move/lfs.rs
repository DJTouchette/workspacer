//! Git LFS keeps a file's content beside the commits, which hold a pointer to
//! it. A pointer is sent like any file; the content only if it is on disk.
use super::{
    FileKind, Result,
    git::{Git, batches},
    pack::Sending,
    scan::{Found, Repo, Scan},
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The most files small enough to be a pointer that are looked at.
const LOOKED_AT: usize = 100_000;
/// Git LFS takes nothing larger for a pointer.
const POINTER_MAX: u64 = 1024;

pub(super) struct Lfs {
    /// See [`super::NotSent`] for all three.
    pub files: u64,
    pub contents: Vec<String>,
    pub unchecked: bool,
}

pub(super) async fn lfs(repo: &Repo, scan: &Scan, sending: &Sending) -> Result<Lfs> {
    lfs_within(repo, scan, sending, LOOKED_AT).await
}

pub(super) async fn lfs_within(
    repo: &Repo,
    scan: &Scan,
    sending: &Sending,
    limit: usize,
) -> Result<Lfs> {
    let filters = filters(&scan.git, scan.working.keys()).await?;
    let mut files: BTreeSet<_> = filters
        .into_iter()
        .filter(|(_, filter)| filter == "lfs")
        .map(|(path, _)| path)
        .collect();

    // What is staged or in the last commit first, in case there is too much.
    let mut seen = HashSet::new();
    let mut stored: Vec<(String, String)> = scan
        .staged
        .iter()
        .chain(&scan.committed)
        .filter(|(_, item)| matches!(item.kind, FileKind::File | FileKind::Executable))
        .map(|(path, item)| (item.id.clone(), path.clone()))
        .filter(|(id, _)| seen.insert(id.clone()))
        .collect();
    if !sending.commits.is_empty() {
        let mut input = format!("{}\n", scan.head);
        for base in &sending.bases {
            input += &format!("^{base}\n");
        }
        let args = ["rev-list", "--objects", "--stdin"];
        let listed = repo.git.bytes(&args, Some(input.as_bytes())).await?;
        // `<id> <path>`, and no path for a commit. An old name need not be
        // text: it is only told to a person.
        let listed = String::from_utf8_lossy(&listed);
        let listed = listed.lines().filter_map(|line| line.split_once(' '));
        stored.extend(
            listed
                .filter(|(_, path)| !path.is_empty())
                .filter(|(id, _)| seen.insert((*id).to_owned()))
                .map(|(id, path)| (id.to_owned(), path.to_owned())),
        );
    }
    let mut small = Vec::new();
    if !stored.is_empty() {
        let input: String = stored.iter().map(|(id, _)| format!("{id}\n")).collect();
        let args = ["cat-file", "--batch-check=%(objecttype) %(objectsize)"];
        let sizes = repo.git.text(&args, Some(input.as_bytes())).await?;
        for ((id, path), line) in stored.iter().zip(sizes.lines()) {
            let size = line.strip_prefix("blob ").and_then(|s| s.parse().ok());
            if let Some(size) = size.filter(|size| *size <= POINTER_MAX) {
                small.push((id.as_str(), path, size));
            }
        }
    }
    let unchecked = small.len() > limit;
    small.truncate(limit);

    let here: HashSet<_> = scan.working.values().map(|f| f.sha256.as_str()).collect();
    let mut contents = BTreeMap::new();
    for batch in batches(small, |(_, _, size)| *size) {
        let ids: Vec<_> = batch.iter().map(|(id, _, _)| *id).collect();
        let read = repo.git.contents(&ids).await?;
        for ((_, path, _), content) in batch.into_iter().zip(read) {
            let Some(content) = pointed_to(&content) else {
                continue;
            };
            files.insert(path.clone());
            if !here.contains(content.as_str()) {
                contents.entry(content).or_insert_with(|| path.clone());
            }
        }
    }
    let mut contents: Vec<_> = contents.into_values().collect();
    contents.sort();
    Ok(Lfs {
        files: files.len() as u64,
        contents,
        unchecked,
    })
}

/// The SHA-256 of the content that `text` stands for, if it is a pointer.
fn pointed_to(text: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(text).ok()?;
    let known = [
        "version https://git-lfs.github.com/spec/",
        "version https://hawser.github.com/spec/",
    ];
    if !known.iter().any(|version| text.starts_with(version)) {
        return None;
    }
    let mut lines = text.lines();
    let id = lines.find_map(|line| line.strip_prefix("oid sha256:"))?;
    Some(id.trim_end().to_owned())
}

/// The pointer Git LFS stores for this file.
pub(super) fn pointer(found: &Found) -> String {
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n",
        found.sha256, found.size
    )
}

/// The filter that `.gitattributes` names for each of `paths` that has one.
pub(super) async fn filters(
    git: &Git,
    paths: impl Iterator<Item = &String>,
) -> Result<HashMap<String, String>> {
    let input: String = paths.map(|path| format!("{path}\0")).collect();
    // `<path> NUL <attribute> NUL <value> NUL`, for each path.
    let args = ["check-attr", "-z", "--stdin", "filter"];
    let answer = git.bytes(&args, Some(input.as_bytes())).await?;
    let answer = String::from_utf8_lossy(&answer);
    let answer: Vec<_> = answer.split('\0').collect();
    Ok(answer
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|of| !matches!(of[2], "" | "unspecified" | "unset" | "set"))
        .map(|of| (of[0].to_owned(), of[2].to_owned()))
        .collect())
}
