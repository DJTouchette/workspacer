//! Code that arrived from a remote after a checkpoint was taken, told apart
//! from what was done here, so a restore can leave it alone.
//!
//! A snapshot is of the whole work tree, so after a pull or a rebase the
//! difference to an earlier one holds everybody's work. [`carry`] takes the
//! earlier snapshot and brings upstream's part forward onto it: the tree the
//! folder would have had with the same pull and none of the local work since.
//!
//! **Which commits are upstream's.** Of those HEAD gained: the ones a
//! remote-tracking branch or the last `git fetch` reaches, or HEAD's reflog
//! says a pull brought, less the ones made in this work tree since the
//! checkpoint. Being on the remote is not enough, because an agent pushes its
//! own commits; the reflog tells which those are too ([`Log`]). A copy a rebase
//! or a cherry-pick made of an upstream commit is upstream's. Without a
//! reflog, a commit dated after the checkpoint counts as made here. A commit on
//! no remote is local work, so merging a local branch is still something a
//! restore takes back.
//!
//! **What they changed** is merged file by file, three ways: from where the
//! checkpoint's HEAD and upstream parted, the checkpoint's files on one side
//! and upstream's on the other, under its new name when either side renamed it.
//! Upstream can hold the agent's own work (its pull request merged, or
//! squashed, and pulled again), so the changes of the commits made here are
//! first taken back out of upstream's side. A file both sides changed in the
//! same place cannot be split, nor one there is no time left for: it is an
//! `overlap`.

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
    /// The branches HEAD was on then and is on now, when it was switched to one
    /// that lacks commits the checkpoint had: what only the first one has is
    /// not upstream's, so it still counts as changed here.
    pub switched: Option<(String, String)>,
}

/// `carried` less the files that are in the tree `now` as they were in
/// `since`: what upstream did to those never reached the work tree. HEAD
/// can move without it (`git reset --soft`), a submodule's checkout is not
/// moved by a pull, and what was ignored at the start is in neither snapshot.
pub(crate) async fn landed(
    repo: &Repo,
    since: &str,
    mut carried: Carried,
    now: &str,
    deadline: Instant,
) -> Result<Carried, Skip> {
    if carried.tree == since {
        return Ok(carried);
    }
    let (upstream, here) = tokio::try_join!(
        entries(repo, since, &carried.tree, deadline),
        entries(repo, since, now, deadline),
    )?;
    let back: Entries = upstream
        .into_iter()
        .filter(|(path, _)| !here.contains_key(path))
        .map(|(path, (before, _))| (path, before))
        .collect();
    if !back.is_empty() {
        carried.tree = with_entries(repo, &carried.tree, &back, deadline).await?;
        carried.pulled.retain(|path| !back.contains_key(path));
    }
    Ok(carried)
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
    let log = Log::read(repo, since, deadline).await?;
    let mut gained = gained(repo, since.head, head, &log.pulled, deadline).await?;
    if let (Some(from), Some(switched)) = (since.head, &log.switched) {
        let base = merge_base(repo, from, head, deadline).await?;
        out.switched = (base.as_deref() != Some(from)).then(|| switched.clone());
    }
    let made = made_here(repo, since, &log, &mut gained, deadline).await?;
    if gained.iter().all(|commit| commit.local) {
        return Ok(out);
    }
    let (tips, within) = tips(&gained, &made);
    if tips.is_empty() {
        return Ok(out);
    }
    let now = Instant::now();
    let mut merges = Merges {
        repo,
        left: MAX_TEXT_MERGES,
        // The rest of the work needs time of its own.
        until: now + deadline.saturating_duration_since(now) / 2,
        deadline,
    };
    let own = own_changes(repo, &made, deadline).await?;
    let resolved = resolved_here(&mut merges, &gained, &made, &within, deadline).await?;
    let mut changed = Entries::new();
    for tip in tips {
        let base = match since.head {
            Some(from) => match merge_base(repo, from, &tip, deadline).await? {
                Some(base) => base,
                None => oldest(repo, from, head, deadline).await?,
            },
            None => empty_tree(repo, deadline).await?,
        };
        let (theirs, ours) = tokio::try_join!(
            entries(repo, &base, &tip, deadline),
            entries(repo, &base, since.tree, deadline),
        )?;
        let ours_at = |changed: &Entries, path: &[u8], was: &Entry| match changed.get(path) {
            Some(carried) => carried.clone(),
            None => ours.get(path).map_or(was, |(_, ours)| ours).clone(),
        };
        // Files changed here under a name upstream no longer has.
        let moved = theirs.iter().any(|(path, (was, theirs))| {
            theirs.is_none() && (own.contains_key(path) || ours_at(&changed, path, was) != *was)
        });
        let mut renames = match moved {
            true => renames(repo, &base, &tip, deadline).await?,
            false => HashMap::new(),
        };
        // Only a rename that is upstream's: not one the checkpoint had, nor
        // one made here since. Those are a file less and a file more.
        renames.retain(|path, to| {
            let had = |path| {
                theirs
                    .get(path)
                    .map(|(was, _)| ours_at(&changed, path, was))
            };
            let ours = |path| own.get(path).into_iter().flatten();
            had(path).is_some_and(|file| file.is_some())
                && had(to).is_some_and(|file| file.is_none())
                && ours(path).all(|(_, _, after)| after.is_some())
                && ours(to).all(|(_, before, _)| before.is_some())
        });
        // And ones the checkpoint has under a name upstream does not know.
        let moved = theirs.iter().any(|(path, (was, theirs))| {
            was.is_some() && theirs.is_some() && ours_at(&changed, path, was).is_none()
        });
        let local = match moved {
            true => self::renames(repo, &base, since.tree, deadline).await?,
            false => HashMap::new(),
        };
        let renamed: HashSet<&Vec<u8>> = renames.values().collect();
        for (path, (was, upstream)) in &theirs {
            if renamed.contains(path) {
                continue;
            }
            let to = renames.get(path);
            let mut upstream = match to {
                Some(to) => theirs.get(to).and_then(|(_, entry)| entry.clone()),
                None => upstream.clone(),
            };
            let names: Vec<&Vec<u8>> = to.into_iter().chain([path]).collect();
            let mut split = true;
            for name in &names {
                split &= !resolved.contains(*name);
                for (commit, before, after) in own.get(*name).map_or(&[][..], Vec::as_slice) {
                    match merges.three(after, &upstream, before).await? {
                        Merged::Clean(without) => upstream = without,
                        // Work that never reached upstream need not come out.
                        Merged::Conflict => {
                            split &= !within.contains(commit)
                                && !merges.holds(&upstream, before, after).await?;
                        }
                        Merged::Undecided => split = false,
                    }
                }
            }
            let ours = ours_at(&changed, path, was);
            if let (None, Some(to)) = (&ours, local.get(path)) {
                // git carries upstream's edits into the new name.
                let ours = ours_at(&changed, to, &None);
                let merged = match split && !theirs.contains_key(to) {
                    true => merges.three(was, &ours, &upstream).await?,
                    false => Merged::Undecided,
                };
                match merged {
                    Merged::Clean(merged) if merged == ours => {}
                    Merged::Clean(merged) => drop(changed.insert(to.clone(), merged)),
                    _ => out.overlaps.extend([path.clone(), to.clone()]),
                }
                continue;
            }
            let merged = match split {
                true => merges.three(was, &ours, &upstream).await?,
                false => Merged::Undecided,
            };
            match (merged, to) {
                (Merged::Clean(merged), Some(to)) => {
                    changed.insert(path.clone(), None);
                    changed.insert(to.clone(), merged);
                }
                (Merged::Clean(merged), None) if merged != ours => {
                    changed.insert(path.clone(), merged);
                }
                (Merged::Clean(_), None) => {}
                (Merged::Conflict | Merged::Undecided, _) => {
                    out.overlaps.extend(names.into_iter().cloned());
                }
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

/// What HEAD's reflog says happened in this work tree since a checkpoint.
#[derive(Default)]
struct Log {
    /// There is one to read.
    kept: bool,
    /// Commits a commit, a pick or a merge made, newest first, amended and
    /// abandoned ones included, and whether each copies another.
    made: Vec<(String, bool)>,
    /// Revisions a pull or a merge of a remote's branch brought. Kept here
    /// because `FETCH_HEAD` and remote-tracking branches move on.
    pulled: Vec<String>,
    /// The first branch left and the last one gone to, when they differ.
    switched: Option<(String, String)>,
}

impl Log {
    async fn read(repo: &Repo, since: Since<'_>, deadline: Instant) -> Result<Self, Skip> {
        let mut cmd = repo.git();
        cmd.args([
            "log",
            "-g",
            MAX_REFLOG,
            // Each check starts a program.
            "--no-show-signature",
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
        // By the clock, and by place: a commit made with a date of its own
        // (`GIT_COMMITTER_DATE`) dates its reflog entry too.
        let from = since.at.div_euclid(1000);
        let after_head = entries
            .iter()
            .position(|(id, ..)| Some(*id) == since.head)
            .unwrap_or(0);
        let mut out = Self {
            kept: !entries.is_empty(),
            ..Self::default()
        };
        let mut seen = HashSet::new();
        for (nth, (id, at, message)) in entries.iter().enumerate() {
            if *at < from && nth >= after_head {
                continue;
            }
            if let Some(from_to) = message.strip_prefix("checkout: moving from ") {
                if let Some((from, to)) = from_to.split_once(" to ") {
                    let to = out.switched.take().map_or(to.to_owned(), |(_, last)| last);
                    out.switched = Some((from.to_owned(), to));
                }
            }
            let made = makes_a_commit(message);
            if brings_upstream(message) {
                // A merge it made is ours; what it merged is not.
                out.pulled.push(match made {
                    true => format!("{id}^2"),
                    false => (*id).to_owned(),
                });
            }
            if made && seen.insert(*id) {
                let copy = !message.starts_with("commit") && !message.contains("Merge made by");
                out.made.push(((*id).to_owned(), copy));
            }
        }
        out.switched = out.switched.filter(|(from, to)| from != to);
        out.pulled.truncate(200);
        Ok(out)
    }
}

/// Whether a reflog message is of a pull, or of a merge or fast-forward to a
/// remote's branch.
fn brings_upstream(message: &str) -> bool {
    let (action, rest) = message.split_once(": ").unwrap_or((message, ""));
    if let Some(name) = action.strip_prefix("merge ") {
        // `git merge FETCH_HEAD` is recorded with the commit's full name.
        return is_hash(name) || name.starts_with("origin/") || name.starts_with("upstream/");
    }
    let arrives = rest.starts_with("Fast-forward") || rest.starts_with("Merge made by");
    action.starts_with("pull") && (arrives || action.ends_with("(start)"))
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
    pulled: &[String],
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
                .args(pulled.iter().map(|id| format!("^{id}")))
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

/// The commits made in this work tree since the checkpoint, newest first.
/// One that only copies an upstream commit is none of them, and is marked in
/// `gained` as no local work.
async fn made_here(
    repo: &Repo,
    since: Since<'_>,
    log: &Log,
    gained: &mut [Gained],
    deadline: Instant,
) -> Result<Vec<String>, Skip> {
    if !log.kept {
        let from = since.at.div_euclid(1000);
        return Ok(gained
            .iter()
            .filter(|commit| commit.at >= from)
            .map(|commit| commit.id.clone())
            .collect());
    }
    let mut made = log.made.clone();
    if made.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(head) = since.head {
        // Dates are whole seconds, so some of these may be from just before.
        let mut cmd = repo.git();
        cmd.args(["rev-list", "--ignore-missing", "--stdin"]);
        let mut input = format!("^{head}\n");
        for (id, _) in &made {
            input.push_str(id);
            input.push('\n');
        }
        let new = run(cmd, Some(input.into_bytes()), deadline, 8 * SMALL)
            .await?
            .checked("rev-list")?;
        let new = lossy(&new.stdout);
        let new: HashSet<&str> = new.lines().collect();
        made.retain(|(id, _)| new.contains(id.as_str()));
    }
    if made.iter().any(|(_, copy)| *copy) {
        // A copy keeps its original's author, date and subject.
        let ours: HashSet<&str> = made.iter().map(|(id, _)| id.as_str()).collect();
        let arrived = gained.iter().filter(|commit| !commit.local);
        let mut revs: Vec<String> = arrived.map(|commit| commit.id.clone()).collect();
        revs.extend(log.pulled.iter().cloned());
        let theirs: HashSet<String> = authored(repo, &revs, since.head, deadline)
            .await?
            .into_iter()
            .filter(|(id, _)| !ours.contains(id.as_str()))
            .map(|(_, by)| by)
            .collect();
        let copies = made.iter().filter(|(_, copy)| *copy);
        let copies: Vec<String> = copies.map(|(id, _)| id.clone()).collect();
        let copies: HashSet<String> = authored(repo, &copies, since.head, deadline)
            .await?
            .into_iter()
            .filter(|(id, by)| copies.contains(id) && theirs.contains(by))
            .map(|(id, _)| id)
            .collect();
        made.retain(|(id, _)| !copies.contains(id));
        for commit in gained.iter_mut() {
            commit.local &= !copies.contains(&commit.id);
        }
    }
    Ok(made.into_iter().map(|(id, _)| id).collect())
}

/// The commits `revs` reach and `from` does not, each with who wrote it, when
/// and its subject.
async fn authored(
    repo: &Repo,
    revs: &[String],
    from: Option<&str>,
    deadline: Instant,
) -> Result<Vec<(String, String)>, Skip> {
    if revs.is_empty() {
        return Ok(Vec::new());
    }
    let mut cmd = repo.git();
    cmd.args([
        "log",
        "--no-show-signature",
        "--no-merges",
        "--ignore-missing",
        "--format=%H %ae%x00%at%x00%s",
        "--stdin",
    ]);
    let mut input: String = from.map(|from| format!("^{from}\n")).unwrap_or_default();
    for rev in revs {
        input.push_str(rev);
        input.push('\n');
    }
    let out = run(cmd, Some(input.into_bytes()), deadline, 8 * SMALL)
        .await?
        .checked("log")?;
    Ok(lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(id, by)| (id.to_owned(), by.to_owned()))
        .collect())
}

/// Files a merge made here holds that merging its two sides does not give:
/// edits made while resolving it. Only asked of merges upstream has built on.
async fn resolved_here(
    merges: &mut Merges<'_>,
    gained: &[Gained],
    made: &[String],
    within: &HashSet<String>,
    deadline: Instant,
) -> Result<HashSet<Vec<u8>>, Skip> {
    let repo = merges.repo;
    let mut out = HashSet::new();
    for merge in gained {
        let [one, two] = merge.parents.as_slice() else {
            continue;
        };
        if !within.contains(&merge.id) || !made.contains(&merge.id) {
            continue;
        }
        let base = match merge_base(repo, one, two, deadline).await? {
            Some(base) => base,
            None => empty_tree(repo, deadline).await?,
        };
        let (from_one, from_two, from_base) = tokio::try_join!(
            entries(repo, one, &merge.id, deadline),
            entries(repo, two, &merge.id, deadline),
            entries(repo, &base, &merge.id, deadline),
        )?;
        for (path, (ours, result)) in from_one {
            // The same as one side: that side's own commits say so.
            let Some((theirs, _)) = from_two.get(&path) else {
                continue;
            };
            let was = from_base.get(&path).map_or(&result, |(was, _)| was);
            let merged = merges.three(was, &ours, theirs).await?;
            if merged != Merged::Clean(result) {
                out.insert(path);
            }
        }
    }
    Ok(out)
}

/// The files `to` has under another name than `from`: old name to new.
async fn renames(
    repo: &Repo,
    from: &str,
    to: &str,
    deadline: Instant,
) -> Result<HashMap<Vec<u8>, Vec<u8>>, Skip> {
    let mut cmd = repo.git();
    cmd.args([
        "diff-tree",
        "-r",
        "-z",
        "--name-status",
        "-M",
        "--diff-filter=R",
        from,
        to,
    ]);
    let out = run(cmd, None, deadline, 8 * SMALL)
        .await?
        .checked("diff-tree")?;
    // `R<score>`, the old name, the new one.
    let fields: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
    Ok(fields
        .as_chunks::<3>()
        .0
        .iter()
        .map(|[_, from, to]| (from.to_vec(), to.to_vec()))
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
                || ((action == "rebase"
                    || (action.starts_with("pull") && action.contains("--rebase")))
                    && !rest.starts_with("checkout "))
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

/// What to compare with when `from` shares no history with upstream. In a
/// shallow clone whose next fetch replaced it: the commit it began with, the
/// local ones being on top of that. When `head` holds both histories, one was
/// merged into the other, and all of upstream's is new.
async fn oldest(repo: &Repo, from: &str, head: &str, deadline: Instant) -> Result<String, Skip> {
    if merge_base(repo, from, head, deadline).await?.is_some() {
        return empty_tree(repo, deadline).await;
    }
    let mut cmd = repo.git();
    cmd.args(["rev-list", "--max-parents=0", from, "--"]);
    let out = run(cmd, None, deadline, SMALL).await?.checked("rev-list")?;
    let roots = lossy(&out.stdout);
    match roots.lines().collect::<Vec<_>>()[..] {
        [root] => Ok(root.to_owned()),
        // Nothing to go by: every file that differs is an overlap.
        _ => empty_tree(repo, deadline).await,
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

/// What a three-way merge of one file came to.
#[derive(Debug, PartialEq)]
enum Merged {
    Clean(Entry),
    /// Both sides changed the same place.
    Conflict,
    /// Too big, or no time or merges left.
    Undecided,
}

struct Merges<'a> {
    repo: &'a Repo,
    /// Text merges still allowed, and until when.
    left: usize,
    until: Instant,
    deadline: Instant,
}

impl Merges<'_> {
    /// What `ours` and `theirs` made of `base` together.
    async fn three(&mut self, base: &Entry, ours: &Entry, theirs: &Entry) -> Result<Merged, Skip> {
        if ours == theirs || theirs == base {
            return Ok(Merged::Clean(ours.clone()));
        }
        if ours == base {
            return Ok(Merged::Clean(theirs.clone()));
        }
        let (Some(base), Some(ours), Some(theirs)) = (base, ours, theirs) else {
            return Ok(Merged::Conflict);
        };
        let file = |entry: &(String, String)| entry.0.starts_with("100");
        if !(file(base) && file(ours) && file(theirs)) {
            return Ok(Merged::Conflict);
        }
        // Two values only (executable or not): whoever changed it wins.
        let mode = if ours.0 == base.0 { &theirs.0 } else { &ours.0 };
        let id = if ours.1 == theirs.1 || theirs.1 == base.1 {
            ours.1.clone()
        } else if ours.1 == base.1 {
            theirs.1.clone()
        } else {
            match self.text(&base.1, &ours.1, &theirs.1).await? {
                Ok(id) => id,
                Err(why) => return Ok(why),
            }
        };
        Ok(Merged::Clean(Some((mode.clone(), id))))
    }

    /// Whether the change from `before` to `after` shows in `file`, so it (or a
    /// copy of it) is in its history: a line it added is there or, when it only
    /// took lines out, one of those is not.
    async fn holds(&self, file: &Entry, before: &Entry, after: &Entry) -> Result<bool, Skip> {
        let (Some(file), Some(after)) = (file, after) else {
            return Ok(false);
        };
        let Some(before) = before else {
            return Ok(true);
        };
        let ids = [&file.1, &before.1, &after.1].map(String::as_str);
        let Some(blobs) = self.texts(&ids).await? else {
            return Ok(true);
        };
        let lines = |n: usize| -> HashSet<&[u8]> {
            let lines = blobs[n].split(|b| *b == b'\n').map(<[u8]>::trim_ascii);
            // A lone brace says nothing.
            lines.filter(|line| line.len() > 2).collect()
        };
        let (file, before, after) = (lines(0), lines(1), lines(2));
        let mut added = after.difference(&before).peekable();
        Ok(if added.peek().is_some() {
            added.any(|line| file.contains(line))
        } else {
            before.difference(&after).any(|line| !file.contains(line))
        })
    }

    /// The text of each blob; `None` when one is too big or not text.
    async fn texts(&self, ids: &[&str]) -> Result<Option<Vec<Vec<u8>>>, Skip> {
        let mut cmd = self.repo.git();
        cmd.args(["cat-file", "--batch", "--buffer"]);
        let input = format!("{}\n", ids.join("\n")).into_bytes();
        let out = run(cmd, Some(input), self.deadline, SMALL)
            .await?
            .checked("cat-file")?;
        Ok((!out.truncated)
            .then(|| git::batch_blobs(&out.stdout, ids.len()))
            .flatten()
            .filter(|blobs| !blobs.iter().any(|blob| blob.contains(&0))))
    }

    async fn text(
        &mut self,
        base: &str,
        ours: &str,
        theirs: &str,
    ) -> Result<Result<String, Merged>, Skip> {
        if self.left == 0 || Instant::now() >= self.until {
            return Ok(Err(Merged::Undecided));
        }
        self.left -= 1;
        let Some(blobs) = self.texts(&[ours, base, theirs]).await? else {
            return Ok(Err(Merged::Undecided));
        };
        let dir = MergeDir::with(&blobs).map_err(|e| Skip::new(format!("cannot merge: {e}")))?;
        let mut cmd = self.repo.git();
        cmd.args(["merge-file", "-p", "-q"])
            .args((0..blobs.len()).map(|n| dir.0.join(n.to_string())));
        let merged = run(cmd, None, self.deadline, 4 * SMALL).await?;
        if merged.truncated {
            return Ok(Err(Merged::Undecided));
        }
        if !merged.ok {
            return Ok(Err(Merged::Conflict));
        }
        let mut cmd = self.repo.git();
        cmd.args(["hash-object", "-w", "--stdin"]);
        let id = run(cmd, Some(merged.stdout), self.deadline, SMALL)
            .await?
            .checked("hash-object")?;
        let id = lossy(&id.stdout).trim().to_owned();
        Ok(is_hash(&id).then_some(id).ok_or(Merged::Undecided))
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
    use super::{brings_upstream, makes_a_commit};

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
            "pull --rebase origin main: work",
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
            "pull --rebase origin main: checkout 1234",
            "clone: from https://example.invalid/x",
            "",
        ] {
            assert!(!makes_a_commit(went), "{went}");
        }
    }

    #[test]
    fn the_reflog_tells_what_a_pull_brought() {
        for pulled in [
            "pull: Fast-forward",
            "pull origin main: Merge made by the 'ort' strategy.",
            "pull --rebase (start): checkout 1234",
            "merge 0123456789abcdef0123456789abcdef01234567: Fast-forward",
            "merge origin/x: Merge made by the 'ort' strategy.",
        ] {
            assert!(brings_upstream(pulled), "{pulled}");
        }
        for other in [
            "pull --rebase (pick): pull: Fast-forward",
            "merge topic: Fast-forward",
            "commit: merge origin/x: Fast-forward",
            "rebase (start): checkout main",
        ] {
            assert!(!brings_upstream(other), "{other}");
        }
    }
}
