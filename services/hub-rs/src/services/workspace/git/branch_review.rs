//! `git.branchChanges` and `git.branchDiff`: everything a branch changes
//! compared with its base, committed or not (docs/branch-review.md).
//!
//! What is compared is the merge base of the two against the *work tree*, so
//! an agent that committed only part of its work is still shown whole. Reads
//! only, and never the network: the base is chosen from refs already here.
use super::*;
use crate::services::workspace::pull_requests::create::check_name;
use std::collections::{BTreeMap, HashMap};
use workspacer_kernel::ProjectPath;

/// The config key, under `branch.<name>.`, that holds the commit a branch
/// Workspacer made started from. Git moves it when the branch is renamed and
/// removes it when `git branch -D` deletes the branch.
pub(crate) const START_KEY: &str = "workspacerBase";

/// The most changed files reported; Review keeps as many of `git.status`.
const FILES_MAX: usize = 5000;
/// The most bases offered. Each costs git a walk of the branch.
const BASES_MAX: usize = 12;

/// `git.branchChanges { cwd, base? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct BranchChanges {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    base: Option<String>,
}
/// `git.branchDiff { cwd, commit, path, oldPath?, untracked? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct BranchDiff {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    commit: Option<String>,
    #[serde(deserialize_with = "lenient")]
    path: Option<String>,
    #[serde(deserialize_with = "lenient")]
    old_path: Option<String>,
    #[serde(deserialize_with = "lenient")]
    untracked: Option<bool>,
}

/// Something a branch can be compared with.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Base {
    /// The full ref; None for a commit (the recorded start).
    reference: Option<String>,
    /// The commit it names.
    tip: String,
}
/// A [`Base`] measured against HEAD.
#[derive(Clone, Debug)]
struct Measured {
    base: Base,
    merge_base: String,
    /// Commits on HEAD the base lacks.
    ahead: u64,
}

impl Base {
    /// `main`, `origin/main`; None for a commit.
    fn name(&self) -> Option<&str> {
        let reference = self.reference.as_deref()?;
        reference
            .strip_prefix("refs/heads/")
            .or_else(|| reference.strip_prefix("refs/remotes/"))
    }
    /// Which of two equally close bases is meant: a remote's branch (what a
    /// pull request compares with), `origin` first, then a local one, then
    /// the recorded start.
    fn rank(&self) -> u8 {
        match self.reference.as_deref() {
            Some(r) if r.starts_with("refs/remotes/origin/") => 0,
            Some(r) if r.starts_with("refs/remotes/") => 1,
            Some(_) => 2,
            None => 3,
        }
    }
}

/// A whole object name (SHA-1 or SHA-256): never an option, an abbreviation
/// or a revision expression.
fn full_hash(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The commit `reference` (built here, or a [`full_hash`]) names.
async fn commit_of(root: &Path, reference: &str) -> Result<Option<String>> {
    Ok(read(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{reference}^{{commit}}"),
        ],
    )
    .await?
    .filter(|hash| full_hash(hash)))
}

/// The refs matching `patterns`: name, what it points to, and the ref it
/// stands for (`refs/remotes/origin/HEAD`).
async fn refs(root: &Path, patterns: &[String]) -> Result<Vec<(String, String, String)>> {
    let mut argv = args(&[
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(symref)",
    ]);
    argv.extend_from_slice(patterns);
    let listed = run(root, &argv).await?;
    if !listed.ok {
        return Err(read_error(&listed, "git for-each-ref failed"));
    }
    Ok(listed
        .stdout
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\0').map(str::to_owned);
            Some((fields.next()?, fields.next()?, fields.next()?))
        })
        .collect())
}

/// What the branch may have started from: each remote's default branch, the
/// local copies of those, and the start recorded for the branch. Never the
/// branch itself.
async fn candidates(root: &Path, branch: Option<&str>) -> Result<Vec<Base>> {
    let patterns = ["HEAD", "main", "master"].map(|name| format!("refs/remotes/*/{name}"));
    let remote = refs(root, &patterns).await?;
    // `<remote>/HEAD` says which branch is the default. Git only writes it on
    // clone, so without one a remote's `main`, then `master`, stands in.
    let mut defaults: BTreeMap<&str, (u8, &str, &str)> = BTreeMap::new();
    for (name, tip, target) in &remote {
        let Some((remote, leaf)) = name
            .strip_prefix("refs/remotes/")
            .and_then(|r| r.split_once('/'))
        else {
            continue;
        };
        let (rank, reference) = match leaf {
            "HEAD" if !target.is_empty() => (0, target.as_str()),
            "main" => (1, name.as_str()),
            "master" => (2, name.as_str()),
            _ => continue,
        };
        let found = defaults.entry(remote).or_insert((u8::MAX, "", ""));
        if rank < found.0 {
            *found = (rank, reference, tip);
        }
    }
    let mut bases: Vec<Base> = Vec::new();
    let mut local: Vec<String> = Vec::new();
    for (remote, (_, reference, tip)) in &defaults {
        bases.push(Base {
            reference: Some((*reference).to_owned()),
            tip: (*tip).to_owned(),
        });
        if let Some(name) = reference.strip_prefix(&format!("refs/remotes/{remote}/")) {
            local.push(format!("refs/heads/{name}"));
        }
    }
    local.extend(["refs/heads/main".to_owned(), "refs/heads/master".to_owned()]);
    let own = branch.map(|b| format!("refs/heads/{b}"));
    for (name, tip, _) in refs(root, &local).await? {
        // A pattern also matches everything below it (`main/x`).
        if local.contains(&name) && own.as_ref() != Some(&name) {
            bases.push(Base {
                reference: Some(name),
                tip,
            });
        }
    }
    bases.sort_by_key(Base::rank);
    bases.truncate(BASES_MAX);
    if let Some(branch) = branch
        && let Some(start) = config_value(root, &format!("branch.{branch}.{START_KEY}")).await?
        // The repository's own config: only ever used as a commit.
        && full_hash(&start)
        && let Some(tip) = commit_of(root, &start).await?
    {
        bases.push(Base {
            reference: None,
            tip,
        });
    }
    Ok(bases)
}

/// The bases a caller's `base` can mean: a full ref, a whole commit hash, or
/// a branch name, looked for on every remote and then here. Empty when there
/// is no such thing.
async fn chosen(root: &Path, base: &str) -> Result<Vec<Base>> {
    if full_hash(base) {
        return Ok(commit_of(root, base)
            .await?
            .map(|tip| Base {
                reference: None,
                tip,
            })
            .into_iter()
            .collect());
    }
    let named = base
        .strip_prefix("refs/heads/")
        .or_else(|| base.strip_prefix("refs/remotes/"));
    // Refuses options and revisions, and the wildcards `for-each-ref` reads.
    check_name(named.unwrap_or(base), "base")?;
    let steps = if named.is_some() {
        vec![base.to_owned()]
    } else {
        vec![
            format!("refs/remotes/*/{base}"),
            format!("refs/heads/{base}"),
            format!("refs/remotes/{base}"),
        ]
    };
    for pattern in steps {
        let found: Vec<Base> = refs(root, std::slice::from_ref(&pattern))
            .await?
            .into_iter()
            .filter(|(name, ..)| match pattern.strip_prefix("refs/remotes/*/") {
                Some(leaf) => name
                    .strip_prefix("refs/remotes/")
                    .and_then(|r| r.split_once('/'))
                    .is_some_and(|(_, rest)| rest == leaf),
                None => *name == pattern,
            })
            .map(|(name, tip, _)| Base {
                reference: Some(name),
                tip,
            })
            .take(BASES_MAX)
            .collect();
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// How far HEAD is from each commit, None for one it shares no history with.
/// Several bases are often the same commit, which is measured once.
async fn measure(
    root: &Path,
    head: &str,
    bases: &[Base],
) -> Result<HashMap<String, Option<(String, u64)>>> {
    let mut tips: Vec<&str> = bases.iter().map(|b| b.tip.as_str()).collect();
    tips.sort_unstable();
    tips.dedup();
    let measured = tips.into_iter().map(|tip| async move {
        let range = format!("{tip}..{head}");
        let ancestor = args(&["merge-base", tip, head]);
        let ahead = args(&["rev-list", "--count", &range]);
        let (merge_base, count) = tokio::try_join!(run(root, &ancestor), run(root, &ahead))?;
        if !merge_base.ok {
            // Exit 1 with nothing to say is git's "no common ancestor".
            if merge_base.stderr.trim().is_empty() {
                return Ok((tip.to_owned(), None));
            }
            return Err(read_error(&merge_base, "git merge-base failed"));
        }
        if !count.ok {
            return Err(read_error(&count, "git rev-list failed"));
        }
        let ahead = count.stdout.trim().parse()?;
        Ok((
            tip.to_owned(),
            Some((merge_base.stdout.trim().to_owned(), ahead)),
        ))
    });
    futures_util::future::try_join_all(measured)
        .await
        .map(|all| all.into_iter().collect())
}

fn measured(bases: &[Base], distances: &HashMap<String, Option<(String, u64)>>) -> Vec<Measured> {
    bases
        .iter()
        .filter_map(|base| {
            let (merge_base, ahead) = distances.get(&base.tip)?.clone()?;
            Some(Measured {
                base: base.clone(),
                merge_base,
                ahead,
            })
        })
        .collect()
}

/// The one HEAD left most recently: the fewest commits since.
fn closest(bases: &[Measured]) -> Option<&Measured> {
    bases.iter().min_by_key(|b| (b.ahead, b.base.rank()))
}

/// `git.branchChanges`: the base, the others on offer, and every file that
/// differs between their merge base and the work tree. `problem` says why
/// there is no base to compare with.
pub(super) async fn changes(params: BranchChanges) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let asked = params.base.as_deref().filter(|b| !b.is_empty());
    let (branch, head) = tokio::try_join!(
        read(&root, &["symbolic-ref", "--quiet", "HEAD"]),
        commit_of(&root, "HEAD")
    )?;
    let branch = branch
        .as_deref()
        .and_then(|b| b.strip_prefix("refs/heads/"))
        .filter(|b| !b.is_empty());
    let reply = |base: Value, bases: Value, problem: Option<String>| {
        json!({"root":root,"branch":branch,"head":head,"base":base,"bases":bases,
            "files":[],"truncated":false,"problem":problem})
    };
    let Some(head) = &head else {
        // A bad `base` is refused all the same.
        if let Some(asked) = asked {
            chosen(&root, asked).await?;
        }
        return Ok(reply(
            Value::Null,
            json!([]),
            Some("This repository has no commits yet".into()),
        ));
    };
    let wanted = match asked {
        Some(asked) => Some(chosen(&root, asked).await?),
        None => None,
    };
    let offered = candidates(&root, branch).await?;
    let all: Vec<Base> = wanted.iter().flatten().chain(&offered).cloned().collect();
    let distances = measure(&root, head, &all).await?;
    let choices = measured(&offered, &distances);
    let bases: Vec<Value> = choices
        .iter()
        .map(|c| {
            json!({"name":c.base.name(),"ref":c.base.reference,"commit":c.base.tip,"ahead":c.ahead})
        })
        .collect();
    let refuse = |problem: String| Ok(reply(Value::Null, json!(bases), Some(problem)));
    let (picked, source) = match (&wanted, asked) {
        (Some(wanted), Some(asked)) => {
            if wanted.is_empty() {
                return refuse(format!("Base {asked} is neither on a remote nor local"));
            }
            let own = branch.map(|b| format!("refs/heads/{b}"));
            if own.is_some() && wanted.iter().all(|b| b.reference == own) {
                return refuse(format!("{asked} cannot be its own base"));
            }
            let Some(picked) = closest(&measured(wanted, &distances)).cloned() else {
                return refuse(format!("This branch and {asked} have no commit in common"));
            };
            (picked, "chosen")
        }
        _ => {
            let Some(picked) = closest(&choices).cloned() else {
                return refuse(if offered.is_empty() {
                    "No base branch was found: choose one".into()
                } else {
                    "This branch has no commit in common with a default branch: choose a base"
                        .into()
                });
            };
            let source = if picked.base.reference.is_none() {
                "start"
            } else {
                "closest"
            };
            (picked, source)
        }
    };
    let mut files = changed_files(&root, &picked.merge_base).await?;
    let truncated = files.len() > FILES_MAX;
    files.truncate(FILES_MAX);
    let base = json!({"name":picked.base.name(),"ref":picked.base.reference,"source":source,
        "commit":picked.merge_base,"ahead":picked.ahead});
    let mut reply = reply(base, json!(bases), None);
    reply["files"] = json!(files);
    reply["truncated"] = json!(truncated);
    Ok(reply)
}

/// Every file that differs between `commit` and the work tree, by path.
async fn changed_files(root: &Path, commit: &str) -> Result<Vec<Value>> {
    let diff = args(&["diff", "--raw", "--numstat", "-z", "-M", commit, "--"]);
    let status = args(&["status", "--porcelain", "-z", "--untracked-files=all"]);
    let (diff, status) = tokio::try_join!(run(root, &diff), run(root, &status))?;
    if !diff.ok {
        return Err(read_error(&diff, "git diff failed"));
    }
    if !status.ok {
        return Err(read_error(&status, "git status failed"));
    }
    Ok(join_status(
        raw_numstat(&diff.stdout),
        &porcelain(&status.stdout),
    ))
}

/// The files of `git diff --raw --numstat -z`: the raw records, each
/// followed by its path (two for a rename), then the line counts.
fn raw_numstat(text: &str) -> BTreeMap<String, Value> {
    let mut files: BTreeMap<String, Value> = BTreeMap::new();
    let mut tokens = text.split('\0');
    while let Some(token) = tokens.next() {
        if let Some(raw) = token.strip_prefix(':') {
            let letter = raw
                .rsplit(' ')
                .next()
                .and_then(|s| s.get(..1))
                .unwrap_or("M");
            let first = tokens.next().unwrap_or("");
            let (old, path) = if matches!(letter, "R" | "C") {
                (Some(first), tokens.next().unwrap_or(""))
            } else {
                (None, first)
            };
            let row = json!({"path":path,"oldPath":old,"status":letter,
                "added":null,"deleted":null,"uncommitted":false,"untracked":false});
            // An unmerged path has a record of its own beside the usual one.
            if !path.is_empty() && (letter == "U" || !files.contains_key(path)) {
                files.insert(path.to_owned(), row);
            }
            continue;
        }
        let mut fields = token.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            tokens.next();
            tokens.next().unwrap_or("")
        } else {
            path
        };
        if let Some(row) = files.get_mut(path) {
            // "-" for a binary file.
            row["added"] = json!(added.parse::<u64>().ok());
            row["deleted"] = json!(deleted.parse::<u64>().ok());
        }
    }
    files
}

/// Mark what is not committed yet, and add the untracked files a diff
/// against a commit leaves out.
fn join_status(mut files: BTreeMap<String, Value>, status: &[Value]) -> Vec<Value> {
    for entry in status {
        let text = |key: &str| entry[key].as_str().unwrap_or("");
        let path = text("path");
        let (staged, unstaged) = (text("staged"), text("unstaged"));
        if staged == "?" {
            let row = files.entry(path.to_owned()).or_insert_with(|| {
                json!({"path":path,"oldPath":null,"status":"?",
                    "added":null,"deleted":null,"uncommitted":true,"untracked":true})
            });
            // Deleted in a commit (or from the index), then written again.
            if row["status"] == "D" {
                row["status"] = json!("M");
                row["added"] = Value::Null;
                row["deleted"] = Value::Null;
                row["untracked"] = json!(true);
            }
            row["uncommitted"] = json!(true);
        } else if let Some(row) = files.get_mut(path) {
            row["uncommitted"] = json!(true);
            // As git decides: a U on either side, or both added or deleted.
            if staged == "U"
                || unstaged == "U"
                || matches!((staged, unstaged), ("A", "A") | ("D", "D"))
            {
                row["status"] = json!("U");
            }
        }
    }
    files.into_values().collect()
}

/// A path as `git.branchChanges` reports it: relative to the root, with `/`.
/// It is given to git as a literal pathspec or inside `<commit>:<path>`.
fn relative(path: &str) -> Result<&str> {
    use std::path::Component;
    let path_ref = Path::new(path);
    if path.is_empty()
        || path.ends_with(['/', '\\'])
        || path.contains('\0')
        || !path_ref
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        bail!("path must name a file inside the repository");
    }
    Ok(path)
}

/// `git.branchDiff`: one file's diff between `commit` (the merge base
/// `git.branchChanges` reported) and the work tree.
pub(super) async fn diff(params: BranchDiff) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let commit = params.commit.as_deref().unwrap_or("");
    if !full_hash(commit) {
        bail!("commit must be a full commit hash");
    }
    let path = relative(params.path.as_deref().unwrap_or(""))?;
    let old = params
        .old_path
        .as_deref()
        .filter(|old| !old.is_empty())
        .map(relative)
        .transpose()?;
    let mut argv = args(&["-c", "core.quotepath=false", "diff"]);
    let untracked = params.untracked.unwrap_or(false);
    let mut whole = false;
    if untracked {
        // Git reads this one from disk by name, so it is contained first.
        let file = operand(&root, path)?;
        let blob = format!("{commit}:{path}");
        if read(&root, &["cat-file", "-t", &blob]).await?.as_deref() == Some("blob") {
            argv.extend([blob, "--".into(), file]);
        } else {
            whole = true;
            argv.extend(args(&["--no-index", "--", "/dev/null"]));
            argv.push(file);
        }
    } else {
        argv.extend(args(&["-M", commit, "--"]));
        // Both names of a rename: with the new one alone git reports the
        // whole file as added.
        argv.extend(
            old.into_iter()
                .chain([path])
                .map(|p| format!(":(top,literal){p}")),
        );
    }
    let result = run(&root, &argv).await?;
    // `--no-index` exits 1 when the files differ.
    if !result.ok && !(whole && !result.stdout.is_empty()) {
        return Err(read_error(&result, "git diff failed"));
    }
    Ok(json!({"diff":result.stdout}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(path: &str, status: &str, counts: (Option<u64>, Option<u64>)) -> Value {
        json!({"path":path,"oldPath":null,"status":status,"added":counts.0,
            "deleted":counts.1,"uncommitted":false,"untracked":false})
    }

    #[test]
    fn raw_records_and_counts_join_by_path() {
        let files = raw_numstat(
            ":100644 100644 111 222 M\0a b.txt\0:100644 100644 1 2 R090\0old.rs\0new.rs\0\
             :000000 100644 0 3 A\0x.png\x001\t2\ta b.txt\x003\t0\t\0old.rs\0new.rs\0-\t-\tx.png\0",
        );
        assert_eq!(files["a b.txt"], row("a b.txt", "M", (Some(1), Some(2))));
        assert_eq!(files["new.rs"]["oldPath"], "old.rs");
        assert_eq!(files["new.rs"]["status"], "R");
        assert_eq!(files["new.rs"]["added"], 3);
        assert_eq!(files["x.png"], row("x.png", "A", (None, None)));
        assert_eq!(files.len(), 3);
        assert!(raw_numstat("").is_empty());
    }

    #[test]
    fn a_file_deleted_then_written_again_is_one_modified_row() {
        let files = raw_numstat(":100644 000000 1 0 D\0a\x000\t1\ta\0");
        let joined = join_status(files, &porcelain("?? a\0?? new\0"));
        assert_eq!(joined.len(), 2);
        assert_eq!(
            (
                &joined[0]["status"],
                &joined[0]["untracked"],
                &joined[0]["deleted"]
            ),
            (&json!("M"), &json!(true), &Value::Null)
        );
        assert_eq!(joined[1]["status"], "?");
    }

    #[test]
    fn paths_and_hashes_from_a_caller_are_plain() {
        for bad in ["", "/etc/passwd", "../x", "a/../b", "dir/", "a\0b"] {
            assert!(relative(bad).is_err(), "{bad:?}");
        }
        for good in ["a", "src/a b.rs", ":(top)x", "-x", "[a].ts"] {
            assert_eq!(relative(good).unwrap(), good);
        }
        assert!(full_hash(&"a".repeat(40)) && full_hash(&"0".repeat(64)));
        for bad in ["", "abc123", "HEAD", &"g".repeat(40), &"a".repeat(41)] {
            assert!(!full_hash(bad), "{bad:?}");
        }
    }
}
