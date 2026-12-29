//! Code that arrived from a remote after a checkpoint was taken, told apart
//! from what was done here, so a restore can leave it alone.
//!
//! A snapshot is of the whole work tree, so after a pull or a rebase the
//! difference to an earlier one holds everybody's work. [`carry`] takes the
//! earlier snapshot and brings upstream's part forward onto it: the tree the
//! folder would have had with the same pull and none of the local work since.
//!
//! **Which commits are upstream's.** Of those HEAD gained: the ones a
//! remote-tracking branch (or the last `git fetch`) reaches, less the ones
//! made in this work tree since the checkpoint. Being on the remote is not
//! enough, because an agent pushes its own commits; HEAD's reflog tells which
//! those are ([`made_here`]). Without a reflog, a commit dated after the
//! checkpoint counts as made here. A commit on no remote is local work, so
//! merging a local branch is still something a restore takes back.
//!
//! **What they changed** is merged file by file, three ways: from where the
//! checkpoint's HEAD and upstream parted, the checkpoint's files on one side
//! and upstream's on the other. Upstream can hold the agent's own work (its
//! pull request merged, or squashed, and pulled again), so the changes of the
//! commits made here are first taken back out of upstream's side. A file both
//! sides changed in the same place cannot be split: it is an `overlap`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use tokio::time::Instant;

use super::git::{self, is_hash, lossy, run, Repo, Skip, TempIndex, SMALL};

/// Text merges one [`carry`] does (three processes each); a file past them
/// counts as an overlap.
const MAX_TEXT_MERGES: usize = 100;
/// Reflog entries looked through for the commits made here.
const MAX_REFLOG: &str = "--max-count=5000";

/// A file in a tree: its mode and object. `None` where there is none.
type Entry = Option<(String, String)>;
type Entries = BTreeMap<Vec<u8>, Entry>;

/// The checkpoint upstream's changes are carried onto.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Since<'a> {
    pub tree: &'a str,
    /// HEAD then; `None` on an unborn branch.
    pub head: Option<&'a str>,
    /// When it was taken (epoch ms).
    pub at: i64,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Carried {
    /// The checkpoint's tree with upstream's changes on it.
    pub tree: String,
    /// The files in which it differs from the checkpoint's.
    pub pulled: BTreeSet<Vec<u8>>,
    /// Files upstream and local work changed in the same place. The tree has
    /// `overlaps_from`'s version of each.
    pub overlaps: BTreeSet<Vec<u8>>,
}

/// Bring what upstream changed between `since` and `head` onto `since`'s
/// tree. A file that cannot be split keeps the version in the tree
/// `overlaps_from`.
pub(crate) async fn carry(
    repo: &Repo,
    since: Since<'_>,
    head: Option<&str>,
    overlaps_from: &str,
    deadline: Instant,
) -> Result<Carried, Skip> {
    let mut out = Carried {
        tree: since.tree.to_owned(),
        ..Carried::default()
    };
    let Some(head) = head.filter(|head| Some(*head) != since.head) else {
        return Ok(out);
    };
    // A checkpoint outlives the commit it was taken on when that one is
    // amended away and collected. Nothing can be told apart then.
    if let Some(from) = since.head {
        let mut cmd = repo.git();
        cmd.args(["cat-file", "-e", &format!("{from}^{{commit}}")]);
        if !run(cmd, None, deadline, SMALL).await?.ok {
            return Ok(out);
        }
    }
    let gained = gained(repo, since.head, head, deadline).await?;
    if gained.iter().all(|commit| commit.local) {
        return Ok(out);
    }
    let made = made_here(repo, since, &gained, deadline).await?;
    let (tips, within) = tips(&gained, &made);
    if tips.is_empty() {
        return Ok(out);
    }
    let mut merges = Merges {
        repo,
        left: MAX_TEXT_MERGES,
        deadline,
    };
    let own = own_changes(repo, &made, deadline).await?;
    let mut changed = Entries::new();
    for tip in tips {
        let base = match since.head {
            Some(from) => merge_base(repo, from, &tip, deadline).await?,
            None => None,
        };
        // No common history: everything upstream has is new here.
        let base = match base {
            Some(base) => base,
            None => empty_tree(repo, deadline).await?,
        };
        let (theirs, ours) = tokio::try_join!(
            entries(repo, &base, &tip, deadline),
            entries(repo, &base, since.tree, deadline),
        )?;
        for (path, (was, theirs)) in theirs {
            let mut theirs = theirs;
            let mut split = true;
            for (commit, before, after) in own.get(&path).into_iter().flatten() {
                match merges.three(after, &theirs, before).await? {
                    Some(without) => theirs = without,
                    // Work that never reached upstream need not come out.
                    None => split &= !within.contains(commit),
                }
            }
            let ours = match (changed.get(&path), ours.get(&path)) {
                (Some(carried), _) => carried.clone(),
                (None, Some((_, ours))) => ours.clone(),
                (None, None) => was.clone(),
            };
            let merged = match split {
                true => merges.three(&was, &ours, &theirs).await?,
                false => None,
            };
            match merged {
                Some(merged) if merged != ours => drop(changed.insert(path, merged)),
                Some(_) => {}
                None => drop(out.overlaps.insert(path)),
            }
        }
    }
    changed.retain(|path, _| !out.overlaps.contains(path));
    out.pulled = changed.keys().cloned().collect();
    if !out.overlaps.is_empty() && overlaps_from != since.tree {
        let differ = entries(repo, since.tree, overlaps_from, deadline).await?;
        // One that is the same in both needs no choice.
        out.overlaps.retain(|path| differ.contains_key(path));
        for path in &out.overlaps {
            changed.insert(path.clone(), differ[path].1.clone());
        }
    }
    if !changed.is_empty() {
        out.tree = with_entries(repo, since.tree, &changed, deadline).await?;
    }
    Ok(out)
}

/// A commit HEAD gained.
struct Gained {
    id: String,
    parents: Vec<String>,
    /// Its committer date (epoch seconds).
    at: i64,
    /// On no remote.
    local: bool,
}

/// The commits `head` has and `from` lacks, children before parents.
async fn gained(
    repo: &Repo,
    from: Option<&str>,
    head: &str,
    deadline: Instant,
) -> Result<Vec<Gained>, Skip> {
    // A pull from an address without a remote leaves its commits only here.
    let fetched = std::fs::read_to_string(repo.git_dir.join("FETCH_HEAD")).unwrap_or_default();
    let fetched = fetched
        .lines()
        .filter_map(|line| line.split('\t').next())
        .filter(|id| is_hash(id))
        .take(200)
        .map(|id| format!("^{id}"));
    let range = |remotes: bool| {
        let mut cmd = repo.git();
        cmd.args(["rev-list", "--topo-order", "--timestamp", "--parents"])
            .arg(head);
        if let Some(from) = from {
            cmd.arg(format!("^{from}"));
        }
        if remotes {
            cmd.arg("--ignore-missing")
                .args(fetched.clone())
                .args(["--not", "--remotes"]);
        }
        cmd.arg("--");
        run(cmd, None, deadline, 8 * SMALL)
    };
    let (all, local) = tokio::try_join!(range(false), range(true))?;
    let (all, local) = (all.checked("rev-list")?, local.checked("rev-list")?);
    if all.truncated || local.truncated {
        return Err(Skip::new("too many commits arrived since the checkpoint"));
    }
    // `<timestamp> <commit> <parent>…`
    let local = lossy(&local.stdout);
    let local: HashSet<&str> = local
        .lines()
        .filter_map(|line| line.split(' ').nth(1))
        .collect();
    Ok(lossy(&all.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let at = fields.next()?.parse().ok()?;
            let id = fields.next()?.to_owned();
            Some(Gained {
                local: local.contains(id.as_str()),
                parents: fields.map(str::to_owned).collect(),
                at,
                id,
            })
        })
        .collect())
}

/// The commits made in this work tree since the checkpoint, newest first:
/// those HEAD's reflog says a commit, a pick or a merge made, amended and
/// abandoned ones included.
async fn made_here(
    repo: &Repo,
    since: Since<'_>,
    gained: &[Gained],
    deadline: Instant,
) -> Result<Vec<String>, Skip> {
    let from = since.at.div_euclid(1000);
    let mut cmd = repo.git();
    cmd.args([
        "log",
        "-g",
        MAX_REFLOG,
        "--date=unix",
        "--format=%H%x00%gd%x00%gs",
        "HEAD",
        "--",
    ]);
    let log = run(cmd, None, deadline, SMALL).await?;
    let log = lossy(&log.stdout);
    let entries: Vec<(&str, i64, &str)> = log
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\0');
            let (id, name) = (fields.next()?, fields.next()?);
            // `HEAD@{1700000000}`
            let at = name.split_once("@{")?.1.trim_end_matches('}');
            Some((id, at.parse().ok()?, fields.next()?))
        })
        .collect();
    if entries.is_empty() {
        return Ok(gained
            .iter()
            .filter(|commit| commit.at >= from)
            .map(|commit| commit.id.clone())
            .collect());
    }
    // By the clock, and by place: a commit made with a date of its own
    // (`GIT_COMMITTER_DATE`) dates its reflog entry too.
    let after_head = entries
        .iter()
        .position(|(id, ..)| Some(*id) == since.head)
        .unwrap_or(0);
    let mut seen = HashSet::new();
    let made: Vec<&str> = entries
        .iter()
        .enumerate()
        .filter(|(nth, (_, at, _))| *at >= from || *nth < after_head)
        .filter(|(_, (id, _, message))| makes_a_commit(message) && seen.insert(*id))
        .map(|(_, (id, ..))| *id)
        .collect();
    let Some(head) = since.head.filter(|_| !made.is_empty()) else {
        return Ok(made.into_iter().map(str::to_owned).collect());
    };
    // Dates are whole seconds, so some of these may be from just before.
    let mut cmd = repo.git();
    cmd.args(["rev-list", "--ignore-missing", "--stdin"]);
    let input = format!("^{head}\n{}\n", made.join("\n")).into_bytes();
    let new = run(cmd, Some(input), deadline, 8 * SMALL)
        .await?
        .checked("rev-list")?;
    let new = lossy(&new.stdout);
    let new: HashSet<&str> = new.lines().collect();
    Ok(made
        .into_iter()
        .filter(|id| new.contains(id))
        .map(str::to_owned)
        .collect())
}

/// Whether a reflog message is of an action that made the commit HEAD moved
/// to, rather than one that went to a commit that was already there (a
/// checkout, a reset, a fast-forward).
fn makes_a_commit(message: &str) -> bool {
    // `pull --rebase origin main (pick): Subject`, `commit (amend): Subject`,
    // `merge topic: Merge made by the 'ort' strategy.`
    let (action, rest) = message.split_once(": ").unwrap_or((message, ""));
    if action.starts_with("commit") {
        return true;
    }
    if rest.starts_with("Fast-forward") || rest == "fast-forward" {
        return false;
    }
    let step = action
        .rsplit_once('(')
        .and_then(|(_, step)| step.strip_suffix(')'));
    match step {
        Some(step) => matches!(
            step,
            "pick" | "reword" | "edit" | "squash" | "fixup" | "merge" | "continue"
        ),
        None => {
            rest.starts_with("Merge made by")
                || ["cherry-pick", "revert", "am"].contains(&action)
                // Before git 2.26: `rebase: Subject`, `rebase finished: …`.
                || (action == "rebase" && !rest.starts_with("checkout "))
        }
    }
}

/// The newest upstream commits (none reached through another), and every
/// gained commit they hold.
fn tips(gained: &[Gained], made: &[String]) -> (Vec<String>, HashSet<String>) {
    let made: HashSet<&str> = made.iter().map(String::as_str).collect();
    let mut within: HashSet<String> = HashSet::new();
    let mut tips = Vec::new();
    for commit in gained {
        let reached = within.contains(&commit.id);
        if !reached {
            if commit.local || made.contains(commit.id.as_str()) {
                continue;
            }
            within.insert(commit.id.clone());
            tips.push(commit.id.clone());
        }
        within.extend(commit.parents.iter().cloned());
    }
    // Oldest first, as they were merged.
    tips.reverse();
    (tips, within)
}

/// Per file, what each of `commits` (newest first) changed: the commit, and
/// the file before and after it. Merges say nothing of their own.
type Own = HashMap<Vec<u8>, Vec<(String, Entry, Entry)>>;

async fn own_changes(repo: &Repo, commits: &[String], deadline: Instant) -> Result<Own, Skip> {
    let mut own = Own::new();
    if commits.is_empty() {
        return Ok(own);
    }
    let mut cmd = repo.git();
    cmd.args([
        "diff-tree",
        "--stdin",
        "--root",
        "-r",
        "-z",
        "--raw",
        "--no-renames",
    ]);
    let out = run(
        cmd,
        Some(format!("{}\n", commits.join("\n")).into_bytes()),
        deadline,
        8 * SMALL,
    )
    .await?
    .checked("diff-tree")?;
    if out.truncated {
        return Err(Skip::new("too many files changed since the checkpoint"));
    }
    let mut commit = String::new();
    let mut fields = out.stdout.split(|b| *b == 0);
    while let Some(field) = fields.next() {
        match (field.first(), record(field)) {
            (Some(b':'), Some((before, after))) => {
                let Some(path) = fields.next() else { break };
                own.entry(path.to_vec())
                    .or_default()
                    .push((commit.clone(), before, after));
            }
            _ => commit = lossy(field),
        }
    }
    Ok(own)
}

/// `:<mode> <mode> <object> <object> <status>`: the entry before and after.
fn record(field: &[u8]) -> Option<(Entry, Entry)> {
    let text = lossy(field);
    let mut parts = text.strip_prefix(':')?.split(' ');
    let (from, to) = (parts.next()?, parts.next()?);
    let (old, new) = (parts.next()?, parts.next()?);
    let entry = |mode: &str, id: &str| (mode != "000000").then(|| (mode.to_owned(), id.to_owned()));
    Some((entry(from, old), entry(to, new)))
}

/// The files that differ between two trees (or commits), before and after.
async fn entries(
    repo: &Repo,
    from: &str,
    to: &str,
    deadline: Instant,
) -> Result<BTreeMap<Vec<u8>, (Entry, Entry)>, Skip> {
    let mut cmd = repo.git();
    cmd.args(["diff-tree", "-r", "-z", "--raw", "--no-renames", from, to]);
    let out = run(cmd, None, deadline, 8 * SMALL)
        .await?
        .checked("diff-tree")?;
    if out.truncated {
        return Err(Skip::new("too many files changed since the checkpoint"));
    }
    let mut all = BTreeMap::new();
    let mut fields = out.stdout.split(|b| *b == 0);
    while let (Some(head), Some(path)) = (fields.next(), fields.next()) {
        if let Some(record) = record(head) {
            all.insert(path.to_vec(), record);
        }
    }
    Ok(all)
}

async fn merge_base(
    repo: &Repo,
    a: &str,
    b: &str,
    deadline: Instant,
) -> Result<Option<String>, Skip> {
    let mut cmd = repo.git();
    cmd.args(["merge-base", a, b]);
    let out = run(cmd, None, deadline, SMALL).await?;
    let text = lossy(&out.stdout);
    match text.lines().next() {
        Some(id) if out.ok && is_hash(id) => Ok(Some(id.to_owned())),
        _ if out.code == Some(1) => Ok(None),
        _ => Err(Skip::new("git merge-base failed")),
    }
}

async fn empty_tree(repo: &Repo, deadline: Instant) -> Result<String, Skip> {
    let mut cmd = repo.git();
    cmd.args(["hash-object", "-t", "tree", "-w", "--stdin"]);
    let id = run(cmd, Some(Vec::new()), deadline, SMALL)
        .await?
        .checked("hash-object")?;
    Ok(lossy(&id.stdout).trim().to_owned())
}

/// `tree` with `changed` in it.
async fn with_entries(
    repo: &Repo,
    tree: &str,
    changed: &Entries,
    deadline: Instant,
) -> Result<String, Skip> {
    let index = TempIndex::new(&repo.git_dir);
    let mut read = repo.git();
    read.env("GIT_INDEX_FILE", &index.path)
        .args(["read-tree", tree]);
    run(read, None, deadline, SMALL)
        .await?
        .checked("read-tree")?;
    let zero = "0".repeat(tree.len());
    let mut input = Vec::new();
    // What goes makes way for what comes (a folder where a file was).
    let (gone, new): (Vec<_>, Vec<_>) = changed.iter().partition(|(_, entry)| entry.is_none());
    for (path, entry) in gone.into_iter().chain(new) {
        let (mode, id) = entry
            .as_ref()
            .map_or(("0", zero.as_str()), |(mode, id)| (mode, id));
        input.extend_from_slice(format!("{mode} {id}\t").as_bytes());
        input.extend_from_slice(path);
        input.push(0);
    }
    let mut update = repo.git();
    update.env("GIT_INDEX_FILE", &index.path).args([
        "update-index",
        "--add",
        "--replace",
        "-z",
        "--index-info",
    ]);
    run(update, Some(input), deadline, SMALL)
        .await?
        .checked("update-index")?;
    repo.write_tree(&index, deadline).await
}

struct Merges<'a> {
    repo: &'a Repo,
    /// Text merges still allowed.
    left: usize,
    deadline: Instant,
}

impl Merges<'_> {
    /// What `ours` and `theirs` made of `base` together; `None` when both
    /// changed the same place.
    async fn three(
        &mut self,
        base: &Entry,
        ours: &Entry,
        theirs: &Entry,
    ) -> Result<Option<Entry>, Skip> {
        if ours == theirs || theirs == base {
            return Ok(Some(ours.clone()));
        }
        if ours == base {
            return Ok(Some(theirs.clone()));
        }
        let (Some(base), Some(ours), Some(theirs)) = (base, ours, theirs) else {
            return Ok(None);
        };
        let file = |entry: &(String, String)| entry.0.starts_with("100");
        if !(file(base) && file(ours) && file(theirs)) {
            return Ok(None);
        }
        // Two values only (executable or not): whoever changed it wins.
        let mode = if ours.0 == base.0 { &theirs.0 } else { &ours.0 };
        let id = if ours.1 == theirs.1 || theirs.1 == base.1 {
            Some(ours.1.clone())
        } else if ours.1 == base.1 {
            Some(theirs.1.clone())
        } else {
            self.text(&base.1, &ours.1, &theirs.1).await?
        };
        Ok(id.map(|id| Some((mode.clone(), id))))
    }

    async fn text(&mut self, base: &str, ours: &str, theirs: &str) -> Result<Option<String>, Skip> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        let ids = [ours, base, theirs];
        let mut cmd = self.repo.git();
        cmd.args(["cat-file", "--batch", "--buffer"]);
        let input = format!("{}\n", ids.join("\n")).into_bytes();
        let out = run(cmd, Some(input), self.deadline, SMALL)
            .await?
            .checked("cat-file")?;
        // Too big to merge, or not a text file.
        let Some(blobs) = (!out.truncated)
            .then(|| git::batch_blobs(&out.stdout, ids.len()))
            .flatten()
            .filter(|blobs| !blobs.iter().any(|blob| blob.contains(&0)))
        else {
            return Ok(None);
        };
        let dir = MergeDir::with(&blobs).map_err(|e| Skip::new(format!("cannot merge: {e}")))?;
        let mut cmd = self.repo.git();
        cmd.args(["merge-file", "-p", "-q"])
            .args((0..ids.len()).map(|n| dir.0.join(n.to_string())));
        let merged = run(cmd, None, self.deadline, 4 * SMALL).await?;
        if !merged.ok || merged.truncated {
            return Ok(None);
        }
        let mut cmd = self.repo.git();
        cmd.args(["hash-object", "-w", "--stdin"]);
        let id = run(cmd, Some(merged.stdout), self.deadline, SMALL)
            .await?
            .checked("hash-object")?;
        let id = lossy(&id.stdout).trim().to_owned();
        Ok(is_hash(&id).then_some(id))
    }
}

/// The three versions a text merge reads, as files `0`, `1` and `2` in a
/// folder only this user can open; removed when dropped.
struct MergeDir(PathBuf);

impl MergeDir {
    fn with(blobs: &[Vec<u8>]) -> std::io::Result<Self> {
        let name = format!("workspacer-merge-{}", uuid::Uuid::new_v4().simple());
        let dir = Self(std::env::temp_dir().join(name));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir.0)?;
        for (n, blob) in blobs.iter().enumerate() {
            std::fs::write(dir.0.join(n.to_string()), blob)?;
        }
        Ok(dir)
    }
}

impl Drop for MergeDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::makes_a_commit;

    #[test]
    fn the_reflog_tells_commits_made_here_from_ones_gone_to() {
        for made in [
            "commit: Fast-forward the queue",
            "commit (initial): first",
            "commit (amend): fix: typo",
            "commit (merge): Merge branch 'x'",
            "cherry-pick: fix",
            "revert: Revert \"x\"",
            "am: a patch",
            "rebase (pick): work",
            "rebase -i (squash): work",
            "rebase (continue): work",
            "pull --rebase origin main (pick): work: more",
            "merge topic: Merge made by the 'ort' strategy.",
            "pull origin main: Merge made by the 'recursive' strategy.",
            "rebase: work",
        ] {
            assert!(makes_a_commit(made), "{made}");
        }
        for went in [
            "pull: Fast-forward",
            "merge origin/main: Fast-forward",
            "cherry-pick: fast-forward",
            "checkout: moving from main to commit",
            "reset: moving to origin/main",
            "rebase (start): checkout origin/main",
            "rebase (finish): returning to refs/heads/main",
            "rebase (abort): returning to refs/heads/main",
            "pull --rebase (start): checkout 1234",
            "rebase finished: returning to refs/heads/main",
            "clone: from https://example.invalid/x",
            "",
        ] {
            assert!(!makes_a_commit(went), "{went}");
        }
    }
}
